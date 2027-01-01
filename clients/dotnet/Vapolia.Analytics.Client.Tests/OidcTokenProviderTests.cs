using System.Net;
using System.Text;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Logging.Abstractions;

namespace Vapolia.Analytics.Client.Tests;

[TestClass]
public class OidcTokenProviderTests
{
    static readonly DateTimeOffset Start = new(2027, 1, 1, 12, 0, 0, TimeSpan.Zero);

    sealed class Clock : TimeProvider
    {
        public DateTimeOffset Now = Start;
        public override DateTimeOffset GetUtcNow() => Now;
    }

    /// <summary>Answers each exchange with t1, t2… valid 24 hours, or with <see cref="Status"/>.</summary>
    sealed class Exchange(Clock clock) : HttpMessageHandler
    {
        public readonly List<(string? Bearer, string Body)> Requests = [];
        public HttpStatusCode Status = HttpStatusCode.OK;
        public Task Hold = Task.CompletedTask;

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            int count;
            lock (Requests)
            {
                Requests.Add((request.Headers.Authorization?.Parameter, request.Content!.ReadAsStringAsync(cancellationToken).Result));
                count = Requests.Count;
            }
            await Hold.WaitAsync(cancellationToken);
            return new HttpResponseMessage(Status)
            {
                Content = new StringContent($$"""{"token":"t{{count}}","jti":"x","expiresAt":"{{clock.Now.AddHours(24):O}}"}""", Encoding.UTF8, "application/json"),
            };
        }
    }

    sealed class Messages : ILogger<OidcTokenProvider>
    {
        public readonly List<string> Lines = [];
        public IDisposable? BeginScope<TState>(TState state) where TState : notnull => null;
        public bool IsEnabled(LogLevel logLevel) => true;
        public void Log<TState>(LogLevel level, EventId id, TState state, Exception? e, Func<TState, Exception?, string> format) => Lines.Add($"{level} {format(state, e)} {e}");
    }

    readonly Clock clock = new();
    readonly string path = Path.Combine(Path.GetTempPath(), $"oidc-{Guid.NewGuid():N}");
    Exchange exchange = null!;

    [TestInitialize]
    public void Initialize()
    {
        exchange = new Exchange(clock);
        File.WriteAllText(path, "oidc-1\n");
    }

    [TestCleanup]
    public void Cleanup() => File.Delete(path);

    OidcTokenProvider Provider(OidcTokenType type = OidcTokenType.Read, string? fallback = null, ILogger<OidcTokenProvider>? logger = null)
        => new(new HttpClient(exchange), new OidcTokenProviderOptions
        {
            TokenUrl = new Uri("https://localhost/tokens/testsource"), OidcTokenPath = path, Type = type, Os = "web", Build = "2.4.1", FallbackToken = fallback,
        }, logger, clock);

    async Task WaitForRequests(int count)
    {
        for (var i = 0; i < 200; i++)
        {
            lock (exchange.Requests)
                if (exchange.Requests.Count >= count)
                    return;
            await Task.Delay(10);
        }
        Assert.Fail($"expected {count} exchanges, got {exchange.Requests.Count}");
    }

    static async Task WaitForToken(OidcTokenProvider provider, string token)
    {
        for (var i = 0; i < 200 && await provider.GetTokenAsync() != token; i++)
            await Task.Delay(10);
        Assert.AreEqual(token, await provider.GetTokenAsync());
    }

    [TestMethod]
    public async Task ExchangesOnTheFirstCallAndKeepsTheToken()
    {
        var provider = Provider();
        await Task.Delay(50);
        Assert.IsEmpty(exchange.Requests, "nothing before the first call");

        Assert.AreEqual("t1", await provider.GetTokenAsync());
        clock.Now += TimeSpan.FromHours(11);
        Assert.AreEqual("t1", await provider.GetTokenAsync());

        Assert.AreEqual(("oidc-1", """{"type":"read"}"""), exchange.Requests.Single());
    }

    [TestMethod]
    public async Task AServerTokenNamesItsOsAndBuild()
    {
        await Provider(OidcTokenType.Server).GetTokenAsync();

        Assert.AreEqual("""{"type":"server","os":"web","build":"2.4.1"}""", exchange.Requests.Single().Body);
    }

    [TestMethod]
    public async Task ConcurrentCallersShareOneExchange()
    {
        var release = new TaskCompletionSource();
        exchange.Hold = release.Task;
        var provider = Provider();

        var calls = Enumerable.Range(0, 20).Select(_ => provider.GetTokenAsync().AsTask()).ToArray();
        await WaitForRequests(1);
        release.SetResult();

        Assert.IsTrue((await Task.WhenAll(calls)).All(t => t == "t1"));
        Assert.HasCount(1, exchange.Requests);
    }

    [TestMethod]
    public async Task RenewsInTheBackgroundAtHalfLifeWithTheFileReadAgain()
    {
        var provider = Provider();
        await provider.GetTokenAsync();
        File.WriteAllText(path, "oidc-2");
        var release = new TaskCompletionSource();
        exchange.Hold = release.Task;

        clock.Now += TimeSpan.FromHours(12);
        Assert.AreEqual("t1", await provider.GetTokenAsync(), "the current token, without waiting");
        await WaitForRequests(2);
        release.SetResult();

        await WaitForToken(provider, "t2");
        Assert.AreEqual("oidc-2", exchange.Requests[1].Bearer);
    }

    [TestMethod]
    public async Task AFailedRenewalKeepsTheTokenUntilItExpiresThenFallsBack()
    {
        var provider = Provider(fallback: "fixed");
        await provider.GetTokenAsync();
        exchange.Status = HttpStatusCode.ServiceUnavailable;

        clock.Now += TimeSpan.FromHours(23);
        Assert.AreEqual("t1", await provider.GetTokenAsync());
        await WaitForRequests(2);

        clock.Now += TimeSpan.FromHours(1);
        Assert.AreEqual("fixed", await provider.GetTokenAsync());
    }

    [TestMethod]
    public async Task AnInvalidatedTokenIsReplacedOncePerMinuteAtMost()
    {
        var provider = Provider();
        await provider.GetTokenAsync();
        clock.Now += TimeSpan.FromMinutes(2);

        provider.Invalidate("another");
        Assert.AreEqual("t1", await provider.GetTokenAsync());

        provider.Invalidate("t1");
        Assert.AreEqual("t2", await provider.GetTokenAsync());

        provider.Invalidate("t2");
        Assert.IsNull(await provider.GetTokenAsync(), "the last exchange is less than a minute old");
        clock.Now += TimeSpan.FromMinutes(1);
        Assert.AreEqual("t3", await provider.GetTokenAsync());
    }

    [TestMethod]
    public async Task AFailureGivesTheFallbackOrNullAndLogsNoToken()
    {
        var logger = new Messages();
        exchange.Status = HttpStatusCode.Forbidden;
        Assert.AreEqual("fixed-secret", await Provider(fallback: "fixed-secret", logger: logger).GetTokenAsync());
        Assert.IsNull(await Provider(logger: logger).GetTokenAsync());
        File.Delete(path);
        Assert.IsNull(await Provider(logger: logger).GetTokenAsync(), "no file");

        Assert.HasCount(3, logger.Lines);
        Assert.IsTrue(logger.Lines.All(l => l.StartsWith("Warning") && !l.Contains("oidc-1") && !l.Contains("fixed-secret")));
    }

    [TestMethod]
    public void RefusesOptionsThatCannotWork()
    {
        OidcTokenProviderOptions Options(string url = "https://a.example/tokens/s", string file = "f", OidcTokenType type = OidcTokenType.Read)
            => new() { TokenUrl = new Uri(url, UriKind.RelativeOrAbsolute), OidcTokenPath = file, Type = type };

        using var http = new HttpClient(exchange);
        _ = new OidcTokenProvider(http, Options());
        Assert.ThrowsExactly<ArgumentException>(() => new OidcTokenProvider(http, Options("http://a.example/tokens/s")));
        Assert.ThrowsExactly<ArgumentException>(() => new OidcTokenProvider(http, Options("/tokens/s")));
        Assert.ThrowsExactly<ArgumentException>(() => new OidcTokenProvider(http, Options(file: "")));
        Assert.ThrowsExactly<ArgumentException>(() => new OidcTokenProvider(http, Options(type: OidcTokenType.Server)));
    }

    // ---- the collection ----------------------------------------------------------------------------------------------------------

    sealed class Tokens(params string?[] tokens) : IAnalyticsTokenProvider
    {
        int index;
        public readonly List<string> Invalidated = [];
        public ValueTask<string?> GetTokenAsync(CancellationToken cancellationToken = default) => new(tokens[Math.Min(index, tokens.Length - 1)]);
        public void Invalidate(string token) { Invalidated.Add(token); index++; }
    }

    sealed class Collector(string accepted) : HttpMessageHandler
    {
        public readonly List<string?> Bearers = [];
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            Bearers.Add(request.Headers.Authorization?.Parameter);
            return Task.FromResult(new HttpResponseMessage(Bearers[^1] == accepted ? HttpStatusCode.NoContent : HttpStatusCode.Unauthorized));
        }
    }

    static Task<SendResult> Post(Collector collector, IAnalyticsTokenProvider? provider, string? token = null)
        => new HttpPublishHelper(new HttpClient(collector), new Uri("https://localhost/testsource"), token, provider).PostAsync("{}", null, CancellationToken.None);

    [TestMethod]
    public async Task ABatchRefusedWith401LeavesOnceMoreWithANewToken()
    {
        var (collector, tokens) = (new Collector("new"), new Tokens("old", "new"));

        Assert.AreEqual(SendOutcome.Ok, (await Post(collector, tokens, token: "ignored")).Outcome);
        CollectionAssert.AreEqual(new[] { "old", "new" }, collector.Bearers);
        CollectionAssert.AreEqual(new[] { "old" }, tokens.Invalidated);
    }

    [TestMethod]
    public async Task ABatchIsKeptWhenNoTokenWorks()
    {
        var refusing = new Collector("none");
        Assert.AreEqual(SendOutcome.Retry, (await Post(refusing, new Tokens("old", "new"))).Outcome);
        Assert.HasCount(2, refusing.Bearers);

        var silent = new Collector("none");
        Assert.AreEqual(SendOutcome.Retry, (await Post(silent, new Tokens([null]))).Outcome);
        Assert.IsEmpty(silent.Bearers, "no anonymous request");
    }

    [TestMethod]
    public async Task AFixedTokenRefusedWith401IsStillFinal()
        => Assert.AreEqual(SendOutcome.Permanent, (await Post(new Collector("none"), null, "fixed")).Outcome);
}
