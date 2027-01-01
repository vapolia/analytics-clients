import { readFile } from 'node:fs/promises';
import type { Logger, TokenProvider } from './types.js';

const MIN_INTERVAL_MS = 60_000;
const EXCHANGE_TIMEOUT_MS = 10_000;
/** A token about to expire would be refused on arrival. */
const EXPIRY_MARGIN_MS = 30_000;

export interface OidcTokenProviderOptions {
  /** The exchange endpoint, `https://baseUrl/tokens/sourceName`. Https, except on the local machine. */
  tokenUrl: string;

  /**
   * The file holding the OIDC token the platform gives this process, such as a Kubernetes projected
   * `serviceAccountToken` whose audience is the collector's host. Read again at each exchange, since
   * the platform renews it.
   */
  oidcTokenPath: string;

  /**
   * The token to ask for: `server` posts events to the collector, `read` reads the source's views.
   * The source needs an `issuance.oidc` rule of this type for this workload.
   */
  type: 'server' | 'read';

  /** Stored as the platform of every event. Required for `server`, unused otherwise. */
  os?: string;

  /** Stored as the build of every event. Required for `server`, unused otherwise. */
  build?: string;

  /** A fixed token, returned while the exchange gives none. */
  fallbackToken?: string;

  /** Receives the failed exchanges, never a token. */
  logger?: Logger;

  /** Defaults to `Date.now`. Tests set it. */
  now?: () => number;

  /** Defaults to the global `fetch`. Tests set it. */
  fetch?: typeof fetch;
}

/**
 * Exchanges the process's OIDC token for a read or server token, keeps it in memory, and renews it at
 * half its life or after a 401.
 *
 * Create one instance per source and type, and share it. Nothing is requested before the first
 * `getToken`. One exchange runs at a time, and two exchanges start at least a minute apart. A renewal at
 * half-life runs in the background while the current token is returned.
 */
export class OidcTokenProvider implements TokenProvider {
  private readonly options: OidcTokenProviderOptions;
  private readonly requestBody: string;
  private readonly now: () => number;
  private current: string | undefined;
  private renewAt = 0;
  private usableUntil = 0;
  private nextExchange = Number.NEGATIVE_INFINITY;
  private exchange: Promise<void> | undefined;

  /** Throws a `TypeError` when an option is missing or unusable. */
  constructor(options: OidcTokenProviderOptions) {
    if (!isSecure(options.tokenUrl)) throw new TypeError('analytics: tokenUrl must be an absolute https URL');
    if (!options.oidcTokenPath) throw new TypeError('analytics: oidcTokenPath is required');
    if (options.type !== 'server' && options.type !== 'read') throw new TypeError('analytics: type must be "server" or "read"');
    if (options.type === 'server' && (!options.os || !options.build)) {
      throw new TypeError('analytics: os and build are required for a server token');
    }

    this.options = options;
    this.now = options.now ?? (() => Date.now());
    this.requestBody = JSON.stringify(
      options.type === 'server' ? { type: 'server', os: options.os, build: options.build } : { type: 'read' }
    );
  }

  /** The current token, the fallback token when the exchange gives none, or undefined. Never rejects. */
  async getToken(): Promise<string | undefined> {
    const now = this.now();
    const token = this.usable(now);
    if (token !== undefined) {
      if (now >= this.renewAt) void this.startExchange(now);
      return token;
    }

    await this.startExchange(now);
    return this.usable(this.now()) ?? (this.options.fallbackToken || undefined);
  }

  /** Forgets a token the server refused, so that the next `getToken` asks for another one. */
  invalidate(token: string): void {
    if (this.current === token) this.current = undefined;
  }

  private usable(now: number): string | undefined {
    return now < this.usableUntil ? this.current : undefined;
  }

  /** The exchange to wait for, or undefined when the last one started less than a minute ago. */
  private startExchange(now: number): Promise<void> | undefined {
    if (this.exchange || now < this.nextExchange) return this.exchange;

    this.nextExchange = now + MIN_INTERVAL_MS;
    this.exchange = this.request()
      .then(({ token, expiresAt }) => {
        const received = this.now();
        this.current = token;
        this.usableUntil = expiresAt - EXPIRY_MARGIN_MS;
        this.renewAt = received + (expiresAt - received) / 2;
      })
      .catch((error: unknown) => {
        try {
          this.options.logger?.warn(`analytics: no ${this.options.type} token from ${this.options.tokenUrl}: ${String(error)}`);
        } catch {
          // A failing logger must not reach the caller.
        }
      })
      .finally(() => {
        this.exchange = undefined;
      });
    return this.exchange;
  }

  private async request(): Promise<{ token: string; expiresAt: number }> {
    const oidcToken = (await readFile(this.options.oidcTokenPath, 'utf8')).trim();
    if (oidcToken === '') throw new Error(`${this.options.oidcTokenPath} is empty`);

    const response = await (this.options.fetch ?? fetch)(this.options.tokenUrl, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${oidcToken}` },
      body: this.requestBody,
      // A redirect would hand the OIDC token to another URL.
      redirect: 'manual',
      signal: AbortSignal.timeout(EXCHANGE_TIMEOUT_MS),
    });
    if (!response.ok) {
      await response.arrayBuffer().catch(() => undefined);
      throw new Error(`the exchange was refused with ${response.status}`);
    }

    // The body holds the token: a parse error would quote it.
    const answer = (await response.json().catch(() => undefined)) as { token?: unknown; expiresAt?: unknown } | undefined;
    const expiresAt = typeof answer?.expiresAt === 'string' ? Date.parse(answer.expiresAt) : Number.NaN;
    if (typeof answer?.token !== 'string' || answer.token === '' || Number.isNaN(expiresAt)) {
      throw new Error('the exchange answered without a token');
    }
    return { token: answer.token, expiresAt };
  }
}

function isSecure(value: string): boolean {
  try {
    const url = new URL(value);
    return url.protocol === 'https:' || (url.protocol === 'http:' && /^(localhost|127(\.\d+){3}|\[::1\])$/.test(url.hostname));
  } catch {
    return false;
  }
}
