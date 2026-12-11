using System.Net;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.HttpOverrides;
using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.Options;

namespace Vapolia.Analytics.Client.Tests;

[TestClass]
public class ForwardedHeadersCheckTests
{
    static async Task<HttpContext> Through(bool withMiddleware, string? forwardedFor)
    {
        var context = new DefaultHttpContext();
        context.Connection.RemoteIpAddress = IPAddress.Parse("2001:db8::1");
        if (forwardedFor is not null)
            context.Request.Headers["X-Forwarded-For"] = forwardedFor;

        if (withMiddleware)
        {
            var options = new ForwardedHeadersOptions { ForwardedHeaders = ForwardedHeaders.XForwardedFor, ForwardLimit = 1 };
            options.KnownIPNetworks.Clear();
            options.KnownProxies.Clear();
            await new ForwardedHeadersMiddleware(_ => Task.CompletedTask, Microsoft.Extensions.Logging.Abstractions.NullLoggerFactory.Instance, Options.Create(options))
                .Invoke(context);
        }

        return context;
    }

    [TestMethod]
    public async Task A_proxied_request_without_the_middleware_is_flagged()
        => Assert.IsTrue(ForwardedHeadersCheck.Unapplied(await Through(withMiddleware: false, "203.0.113.7")));

    [TestMethod]
    public async Task A_proxied_request_through_the_middleware_is_not_flagged()
        => Assert.IsFalse(ForwardedHeadersCheck.Unapplied(await Through(withMiddleware: true, "203.0.113.7")));

    [TestMethod]
    public async Task A_visitor_forging_an_entry_is_not_flagged()
        => Assert.IsFalse(ForwardedHeadersCheck.Unapplied(await Through(withMiddleware: true, "198.51.100.1, 203.0.113.7")));

    [TestMethod]
    public async Task A_direct_request_is_not_flagged()
        => Assert.IsFalse(ForwardedHeadersCheck.Unapplied(await Through(withMiddleware: false, null)));
}
