<?php

declare(strict_types=1);

namespace Vapolia\Analytics;

/**
 * Exchanges the OIDC token of this workload for a read or server token, and renews it at half its life
 * or after a 401. Pass it as the `tokenProvider` option of `Analytics`.
 *
 * The token is shared by every PHP process of the machine through a file only its user can read. Nothing
 * is requested before the first `getToken()`. One process exchanges at a time, and two exchanges start at
 * least a minute apart.
 */
class OidcTokenProvider
{
    private const MIN_INTERVAL = 60;
    private const EXCHANGE_TIMEOUT = 10;
    // A token about to expire would be refused on arrival.
    private const EXPIRY_MARGIN = 30;

    /** @var array<string, mixed> */
    private array $options;
    private string $requestBody;
    private ?string $cacheFile = null;

    /**
     * ```php
     * $provider = new OidcTokenProvider([
     *     'tokenUrl' => 'https://analytics.example.com/tokens/mysite',
     *     'oidcTokenPath' => '/var/run/secrets/analytics/token',
     *     'type' => 'server', 'os' => 'web', 'build' => '2.4.1',
     * ]);
     * ```
     *
     * @param array<string, mixed> $options See README.md for the full list.
     * @throws \InvalidArgumentException when an option is missing or unusable.
     */
    public function __construct(array $options)
    {
        $this->options = [
            'tokenUrl' => (string)($options['tokenUrl'] ?? ''),
            'oidcTokenPath' => (string)($options['oidcTokenPath'] ?? ''),
            'type' => (string)($options['type'] ?? ''),
            'os' => (string)($options['os'] ?? ''),
            'build' => (string)($options['build'] ?? ''),
            'fallbackToken' => (string)($options['fallbackToken'] ?? ''),
            'cacheDirectory' => (string)($options['cacheDirectory'] ?? ''),
            'logger' => $options['logger'] ?? null,
        ];

        if (!self::isSecure($this->options['tokenUrl']))
            throw new \InvalidArgumentException('analytics: tokenUrl must be an absolute https URL');
        if ($this->options['oidcTokenPath'] === '')
            throw new \InvalidArgumentException('analytics: oidcTokenPath is required');
        if ($this->options['type'] !== 'server' && $this->options['type'] !== 'read')
            throw new \InvalidArgumentException('analytics: type must be "server" or "read"');
        if ($this->options['type'] === 'server' && ($this->options['os'] === '' || $this->options['build'] === ''))
            throw new \InvalidArgumentException('analytics: os and build are required for a server token');

        $request = ['type' => $this->options['type']];
        if ($this->options['type'] === 'server')
            $request += ['os' => $this->options['os'], 'build' => $this->options['build']];
        $this->requestBody = (string)json_encode($request, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE);
    }

    /** The current token, the fallback token when the exchange gives none, or null. Never throws. */
    public function getToken(): ?string
    {
        $fallback = $this->options['fallbackToken'] === '' ? null : $this->options['fallbackToken'];
        try {
            $state = $this->readState();
            $token = $this->usable($state);
            if ($token !== null && $this->now() < $state['renewAt'])
                return $token;

            // A process that has a token does not wait for the one renewing it.
            $lock = $this->lock($token === null);
            if ($lock === null)
                return $token ?? $fallback;
            try {
                return $this->renew() ?? $fallback;
            } finally {
                flock($lock, LOCK_UN);
                fclose($lock);
            }
        } catch (\Throwable $e) {
            $this->log($e->getMessage());
            return $token ?? $fallback;
        }
    }

    /** Forgets a token the server refused, so that the next `getToken()` asks for another one. */
    public function invalidate(string $token): void
    {
        try {
            $lock = $this->lock(true);
            if ($lock === null)
                return;
            try {
                $state = $this->readState();
                if ($state['token'] === $token)
                    $this->writeState(['token' => ''] + $state);
            } finally {
                flock($lock, LOCK_UN);
                fclose($lock);
            }
        } catch (\Throwable $e) {
            $this->log($e->getMessage());
        }
    }

    /** Under the lock: the usable token, after an exchange when one is due. */
    private function renew(): ?string
    {
        $state = $this->readState(); // another process may have renewed it meanwhile
        $now = $this->now();
        $token = $this->usable($state);
        if (($token !== null && $now < $state['renewAt']) || $now < $state['nextExchange'])
            return $token;

        // Written first: without a cache, every request of the site would ask for a token.
        $state['nextExchange'] = $now + self::MIN_INTERVAL;
        $this->writeState($state);

        try {
            [$newToken, $expiresAt] = $this->request();
        } catch (\Throwable $e) {
            $this->log($e->getMessage());
            return $token;
        }

        $now = $this->now();
        $state['token'] = $newToken;
        $state['usableUntil'] = $expiresAt - self::EXPIRY_MARGIN;
        $state['renewAt'] = $now + intdiv($expiresAt - $now, 2);
        $this->writeState($state);
        return $this->usable($state);
    }

    /** @return array{0: string, 1: int} the token and when it expires */
    private function request(): array
    {
        $path = $this->options['oidcTokenPath'];
        $oidcToken = trim((string)@file_get_contents($path));
        if ($oidcToken === '')
            throw new \RuntimeException("$path is missing or empty");

        [$status, $body] = $this->post($this->options['tokenUrl'], $this->requestBody, $oidcToken);
        if ($status === 0)
            throw new \RuntimeException('the exchange got no answer');
        if ($status < 200 || $status >= 300)
            throw new \RuntimeException("the exchange was refused with $status");

        $answer = json_decode($body, true);
        $token = is_array($answer) ? ($answer['token'] ?? null) : null;
        $expiresAt = is_array($answer) && is_string($answer['expiresAt'] ?? null) ? strtotime($answer['expiresAt']) : false;
        if (!is_string($token) || $token === '' || $expiresAt === false)
            throw new \RuntimeException('the exchange answered without a token');
        return [$token, $expiresAt];
    }

    /**
     * One POST, without following redirects: one would hand the OIDC token to another URL. Returns the
     * HTTP status, 0 on a network error, and the body.
     *
     * @return array{0: int, 1: string}
     */
    protected function post(string $url, string $body, string $bearer): array
    {
        $curl = curl_init($url);
        curl_setopt_array($curl, [
            CURLOPT_POST => true,
            CURLOPT_POSTFIELDS => $body,
            CURLOPT_HTTPHEADER => ['Content-Type: application/json', 'Authorization: Bearer ' . $bearer],
            CURLOPT_RETURNTRANSFER => true,
            CURLOPT_FOLLOWLOCATION => false,
            CURLOPT_TIMEOUT => self::EXCHANGE_TIMEOUT,
            CURLOPT_CONNECTTIMEOUT => 3,
        ]);
        $answer = curl_exec($curl);
        $status = $answer === false ? 0 : (int)curl_getinfo($curl, CURLINFO_RESPONSE_CODE);
        return [$status, is_string($answer) ? $answer : ''];
    }

    protected function now(): int
    {
        return time();
    }

    // ---- The state shared by the processes.

    private function usable(array $state): ?string
    {
        return $state['token'] !== '' && $this->now() < $state['usableUntil'] ? $state['token'] : null;
    }

    /** @return array{token: string, renewAt: int, usableUntil: int, nextExchange: int} */
    private function readState(): array
    {
        $file = $this->cacheFile();
        $state = is_file($file) ? json_decode((string)@file_get_contents($file), true) : null;
        if (!is_array($state))
            $state = [];
        return [
            'token' => (string)($state['token'] ?? ''),
            'renewAt' => (int)($state['renewAt'] ?? 0),
            'usableUntil' => (int)($state['usableUntil'] ?? 0),
            'nextExchange' => (int)($state['nextExchange'] ?? 0),
        ];
    }

    /** Replaces the file in one step: a reader never sees half of it. */
    private function writeState(array $state): void
    {
        $file = $this->cacheFile();
        // Created with the mode 0600. It falls back to the system's directory when this one refuses it.
        $temporary = @tempnam(dirname($file), 'tmp');
        if ($temporary === false || realpath(dirname($temporary)) !== realpath(dirname($file))) {
            if ($temporary !== false)
                @unlink($temporary);
            throw new \RuntimeException('cannot write in ' . dirname($file));
        }
        if (@file_put_contents($temporary, json_encode($state)) === false || !@rename($temporary, $file)) {
            @unlink($temporary);
            throw new \RuntimeException('cannot write ' . $file);
        }
    }

    /**
     * The lock of the exchange, or null when another process holds it. `$wait` waits for the time of an
     * exchange at most.
     *
     * @return resource|null
     */
    private function lock(bool $wait)
    {
        $path = $this->cacheFile() . '.lock';
        $lock = @fopen($path, 'c');
        if ($lock === false)
            throw new \RuntimeException('cannot write ' . $path);

        $deadline = microtime(true) + self::EXCHANGE_TIMEOUT;
        while (!flock($lock, LOCK_EX | LOCK_NB)) {
            if (!$wait || microtime(true) >= $deadline) {
                fclose($lock);
                return null;
            }
            usleep(20000);
        }
        return $lock;
    }

    private function cacheFile(): string
    {
        if ($this->cacheFile !== null)
            return $this->cacheFile;

        $directory = $this->options['cacheDirectory'] !== '' ? rtrim($this->options['cacheDirectory'], '/') : self::privateDirectory();
        $key = [$this->options['tokenUrl'], $this->options['oidcTokenPath'], $this->requestBody];
        return $this->cacheFile = $directory . '/' . hash('sha256', (string)json_encode($key)) . '.json';
    }

    /** A directory of the system's temporary one, refused when another user made it or can open it. */
    private static function privateDirectory(): string
    {
        $user = function_exists('posix_geteuid') ? posix_geteuid() : null;
        $directory = rtrim(sys_get_temp_dir(), '/\\') . '/vapolia-analytics' . ($user === null ? '' : "-$user");
        if (!is_dir($directory))
            @mkdir($directory, 0700);
        clearstatcache(true, $directory);

        $isPrivate = is_dir($directory) && !is_link($directory);
        if ($isPrivate && DIRECTORY_SEPARATOR === '/')
            $isPrivate = (fileperms($directory) & 0077) === 0 && ($user === null || fileowner($directory) === $user);
        if (!$isPrivate)
            throw new \RuntimeException("$directory is not a private directory: set cacheDirectory");
        return $directory;
    }

    private static function isSecure(string $url): bool
    {
        $parts = parse_url($url);
        $host = is_array($parts) ? strtolower((string)($parts['host'] ?? '')) : '';
        $scheme = is_array($parts) ? strtolower((string)($parts['scheme'] ?? '')) : '';
        $isLocal = in_array($host, ['localhost', '127.0.0.1', '[::1]'], true);
        return $host !== '' && ($scheme === 'https' || ($scheme === 'http' && $isLocal));
    }

    private function log(string $reason): void
    {
        $message = "no {$this->options['type']} token from {$this->options['tokenUrl']}: $reason";
        if (is_callable($this->options['logger']))
            ($this->options['logger'])('warning', $message);
        else
            error_log("[analytics] warning: $message");
    }
}
