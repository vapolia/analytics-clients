using System.Net;
using System.Text;

namespace Vapolia.Analytics.Client;

/// <summary>One request to POST {endpoint}/{source}.</summary>
sealed class HttpPublishHelper(HttpClient httpClient, Uri url, string? token = null, IAnalyticsTokenProvider? tokenProvider = null) : IPublishHelper
{
    public async Task<SendResult> PostAsync(string body, string? clientAddress, CancellationToken cancellationToken)
    {
        if (tokenProvider is null)
            return await PostAsync(body, clientAddress, token, cancellationToken).ConfigureAwait(false);

        try
        {
            for (var attempt = 1; ; attempt++)
            {
                // Without its token a server's request would count as an anonymous client's.
                if (await tokenProvider.GetTokenAsync(cancellationToken).ConfigureAwait(false) is not { Length: > 0 } provided)
                    return SendResult.Retry(TimeSpan.Zero, "no token available");

                var result = await PostAsync(body, clientAddress, provided, cancellationToken).ConfigureAwait(false);
                if (!result.IsUnauthorized)
                    return result;

                tokenProvider.Invalidate(provided);
                if (attempt == 2)
                    return SendResult.Retry(TimeSpan.Zero, result.Reason);
            }
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
        {
            throw;
        }
        catch (Exception e)
        {
            return SendResult.Retry(TimeSpan.Zero, $"token provider error: {e.Message}", e);
        }
    }

    async Task<SendResult> PostAsync(string body, string? clientAddress, string? token, CancellationToken cancellationToken)
    {
        try
        {
            using var request = new HttpRequestMessage(HttpMethod.Post, url);
            request.Content = new StringContent(body, Encoding.UTF8, "application/json");

            // The collector tells a server token from a build token by its own claims, not the caller.
            if (!string.IsNullOrEmpty(token))
            {
                request.Headers.TryAddWithoutValidation("Authorization", $"Bearer {token}");
                // The collector reads the address under a server token only.
                if (clientAddress is not null)
                    request.Headers.TryAddWithoutValidation("X-Analytics-Client-Address", clientAddress);
            }

            using var response = await httpClient.SendAsync(request, cancellationToken).ConfigureAwait(false);

            if (response.IsSuccessStatusCode)
                return SendResult.Ok;

            if (response.StatusCode == HttpStatusCode.TooManyRequests)
            {
                var after = response.Headers.RetryAfter?.Delta ?? TimeSpan.Zero;
                return SendResult.Retry(after, "rate limited (429)");
            }

            // 404 means this source is not configured there, 400 that the payload is not accepted.
            if (response.StatusCode == HttpStatusCode.NotFound)
                return SendResult.Permanent("unknown source (404)");

            if ((int)response.StatusCode < 500)
                return SendResult.Permanent($"refused with {(int)response.StatusCode}") with { IsUnauthorized = response.StatusCode == HttpStatusCode.Unauthorized };

            return SendResult.Retry(TimeSpan.Zero, $"collector answered {(int)response.StatusCode}");
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
        {
            throw;
        }
        catch (Exception e)
        {
            return SendResult.Retry(TimeSpan.Zero, $"network error: {e.Message}", e);
        }
    }
}