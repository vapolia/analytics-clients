using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Vapolia.Analytics.Client;

/// <summary>
/// Warns once per process when a request carries <c>X-Forwarded-For</c> and no <c>X-Original-For</c>: the site runs behind a proxy and the
/// <c>ForwardedHeaders</c> middleware did not run, so <c>RemoteIpAddress</c> is the proxy's address.
/// </summary>
/// <remarks>
/// The middleware sets <c>X-Original-For</c> when it applies the header, and leaves in it only the entries beyond its limit. With the proxy's address, the collector finds it on a datacenter blocklist and drops
/// every event, and the relay limits all visitors as one address. The address is not logged: a site exposed directly would log a
/// visitor's.
/// </remarks>
static class ForwardedHeadersCheck
{
    static int warned;

    internal static bool Unapplied(HttpContext context)
        => context.Request.Headers.ContainsKey("X-Forwarded-For") && !context.Request.Headers.ContainsKey("X-Original-For");

    internal static void Inspect(HttpContext context)
    {
        if (Volatile.Read(ref warned) != 0 || !Unapplied(context) || Interlocked.Exchange(ref warned, 1) != 0)
            return;

        context.RequestServices?.GetService<ILoggerFactory>()?.CreateLogger("Vapolia.Analytics.Client").LogWarning(
            "The request carries X-Forwarded-For but the ForwardedHeaders middleware did not apply it: RemoteIpAddress is the proxy's "
            + "address. The collector drops every event of a blocklisted proxy address, and the relay limits all visitors as one. "
            + "Behind one proxy, set ASPNETCORE_FORWARDEDHEADERS_ENABLED=true in the deployment's environment");
    }
}
