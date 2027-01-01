using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using Microsoft.Extensions.Logging;

namespace Vapolia.Analytics.Client;

/// <summary>The token <see cref="OidcTokenProvider"/> asks for.</summary>
public enum OidcTokenType
{
    /// <summary>Reads the source's views on the read server.</summary>
    Read,

    /// <summary>Posts events to the collector from a server.</summary>
    Server,
}

/// <summary>Configures <see cref="OidcTokenProvider"/>.</summary>
public sealed class OidcTokenProviderOptions
{
    /// <summary>The exchange endpoint: <c>https://baseUrl/tokens/sourceName</c>. Https, except on the local machine.</summary>
    public required Uri TokenUrl { get; set; }

    /// <summary>
    /// The file holding the OIDC token the platform gives this process, such as a Kubernetes projected <c>serviceAccountToken</c>
    /// whose audience is the collector's host. Read again at each exchange, since the platform renews it.
    /// </summary>
    public required string OidcTokenPath { get; set; }

    /// <summary>The token to ask for. The source needs an <c>issuance.oidc</c> rule of this type for this workload.</summary>
    public required OidcTokenType Type { get; set; }

    /// <summary>Stored as the platform of every event. Required for <see cref="OidcTokenType.Server"/>, unused otherwise.</summary>
    public string? Os { get; set; }

    /// <summary>Stored as the build of every event. Required for <see cref="OidcTokenType.Server"/>, unused otherwise.</summary>
    public string? Build { get; set; }

    /// <summary>A fixed token, returned while the exchange gives none.</summary>
    public string? FallbackToken { get; set; }
}

/// <summary>
/// Exchanges the process's OIDC token for a read or server token, keeps it in memory, and renews it at half its life or after a 401.
/// </summary>
/// <remarks>
/// Create one instance per source and type, and share it: it is thread-safe and runs one exchange at a time, started by a
/// <see cref="GetTokenAsync"/>. Exchanges start at least a minute apart. A renewal at half-life runs in the background while the current
/// token is returned. A failed exchange is logged as a Warning, never with a token.
/// </remarks>
public sealed class OidcTokenProvider : IAnalyticsTokenProvider
{
    static readonly TimeSpan MinInterval = TimeSpan.FromMinutes(1);
    static readonly TimeSpan ExchangeTimeout = TimeSpan.FromSeconds(10);

    // A token about to expire would be refused on arrival.
    static readonly TimeSpan ExpiryMargin = TimeSpan.FromSeconds(30);

    readonly HttpClient http;
    readonly OidcTokenProviderOptions options;
    readonly ILogger<OidcTokenProvider>? logger;
    readonly TimeProvider time;
    readonly string requestBody;

    readonly Lock gate = new();
    string? current;
    DateTimeOffset renewAt, usableUntil, nextExchange;
    Task? exchange;

    /// <param name="http">Sends the exchange requests. It can be shared.</param>
    /// <param name="options">Where and what to ask.</param>
    /// <param name="logger">Where failed exchanges go.</param>
    /// <param name="time">The clock. The system's when null.</param>
    public OidcTokenProvider(HttpClient http, OidcTokenProviderOptions options, ILogger<OidcTokenProvider>? logger = null, TimeProvider? time = null)
    {
        if (options.TokenUrl is not { IsAbsoluteUri: true } url || (url.Scheme != Uri.UriSchemeHttps && !url.IsLoopback))
            throw new ArgumentException($"{nameof(OidcTokenProviderOptions.TokenUrl)} must be an absolute https URL.", nameof(options));
        if (string.IsNullOrWhiteSpace(options.OidcTokenPath))
            throw new ArgumentException($"{nameof(OidcTokenProviderOptions.OidcTokenPath)} is required.", nameof(options));
        if (options.Type == OidcTokenType.Server && (string.IsNullOrEmpty(options.Os) || string.IsNullOrEmpty(options.Build)))
            throw new ArgumentException($"{nameof(OidcTokenProviderOptions.Os)} and {nameof(OidcTokenProviderOptions.Build)} are required for a server token.", nameof(options));

        this.http = http;
        this.options = options;
        this.logger = logger;
        this.time = time ?? TimeProvider.System;
        requestBody = options.Type == OidcTokenType.Server
            ? $$"""{"type":"server","os":"{{JsonEncodedText.Encode(options.Os!)}}","build":"{{JsonEncodedText.Encode(options.Build!)}}"}"""
            : """{"type":"read"}""";
    }

    /// <inheritdoc />
    public async ValueTask<string?> GetTokenAsync(CancellationToken cancellationToken = default)
    {
        Task? running;
        lock (gate)
        {
            var now = time.GetUtcNow();
            if (Usable(now) is { } token)
            {
                if (now >= renewAt)
                    StartExchange(now);
                return token;
            }

            running = StartExchange(now);
        }

        if (running is not null)
            await running.WaitAsync(cancellationToken).ConfigureAwait(false);

        lock (gate)
            return Usable(time.GetUtcNow()) ?? (string.IsNullOrEmpty(options.FallbackToken) ? null : options.FallbackToken);
    }

    /// <inheritdoc />
    public void Invalidate(string token)
    {
        lock (gate)
            if (current == token)
                current = null;
    }

    string? Usable(DateTimeOffset now) => current is not null && now < usableUntil ? current : null;

    /// <summary>Under the lock: the exchange to wait for, or null when the last one started less than a minute ago.</summary>
    Task? StartExchange(DateTimeOffset now)
    {
        if (exchange is not null)
            return exchange;
        if (now < nextExchange)
            return null;

        nextExchange = now + MinInterval;
        // Not tied to the caller's cancellation: other callers wait for the same exchange.
        return exchange = Task.Run(ExchangeAsync);
    }

    async Task ExchangeAsync()
    {
        string? token = null;
        DateTimeOffset expiresAt = default;
        try
        {
            using var timeout = new CancellationTokenSource(ExchangeTimeout);
            (token, expiresAt) = await RequestAsync(timeout.Token).ConfigureAwait(false);
        }
        catch (Exception e)
        {
            logger?.LogWarning(e, "analytics: no {Type} token from {Url}", options.Type, options.TokenUrl);
        }

        lock (gate)
        {
            exchange = null;
            if (token is null)
                return;

            var now = time.GetUtcNow();
            current = token;
            usableUntil = expiresAt - ExpiryMargin;
            renewAt = now + (expiresAt - now) / 2;
        }
    }

    async Task<(string Token, DateTimeOffset ExpiresAt)> RequestAsync(CancellationToken cancellationToken)
    {
        var oidcToken = (await File.ReadAllTextAsync(options.OidcTokenPath, cancellationToken).ConfigureAwait(false)).Trim();
        if (oidcToken.Length == 0)
            throw new InvalidOperationException($"{options.OidcTokenPath} is empty.");

        using var request = new HttpRequestMessage(HttpMethod.Post, options.TokenUrl);
        request.Content = new StringContent(requestBody, Encoding.UTF8, "application/json");
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", oidcToken);

        using var response = await http.SendAsync(request, cancellationToken).ConfigureAwait(false);
        if (!response.IsSuccessStatusCode)
            throw new HttpRequestException($"The exchange was refused with {(int)response.StatusCode}.", null, response.StatusCode);

        await using var body = await response.Content.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
        using var document = await JsonDocument.ParseAsync(body, cancellationToken: cancellationToken).ConfigureAwait(false);
        return document.RootElement.GetProperty("token").GetString() is { Length: > 0 } token
            ? (token, document.RootElement.GetProperty("expiresAt").GetDateTimeOffset())
            : throw new InvalidOperationException("The exchange answered without a token.");
    }
}
