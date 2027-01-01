namespace Vapolia.Analytics.Client;

/// <summary>
/// Provides the token of each request, for a token that changes while the process runs.
/// </summary>
public interface IAnalyticsTokenProvider
{
    /// <summary>Returns the token to send now, or null when none is available. Send no request without it.</summary>
    ValueTask<string?> GetTokenAsync(CancellationToken cancellationToken = default);

    /// <summary>Reports a token answered with a 401, so that the next <see cref="GetTokenAsync"/> looks for another one.</summary>
    /// <param name="token">The refused token. One already replaced is ignored.</param>
    void Invalidate(string token);
}
