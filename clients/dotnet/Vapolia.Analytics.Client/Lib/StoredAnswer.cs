namespace Vapolia.Analytics.Client;

/// <summary>
/// Reads and writes the person's answer to the consent question in an app's preferences.
/// </summary>
/// <remarks>
/// A refusal is refreshed while the app is in use, at most once a day, and forgotten once the app has not been used for
/// <see cref="AnalyticsAdvancedOptions.OptOutLifetime"/>. The question is then unanswered again.
/// A refusal stored without a date, by a version that did not write one, starts its lifetime at the first read.
/// </remarks>
sealed class StoredAnswer(Func<string, string?> get, Action<string, string> set, Action<string> remove, TimeSpan refusalLifetime, TimeProvider? time = null)
{
    internal const string KeyOptedOut = "vapolia.analytics.optedOut";
    internal const string KeyOptedOutAt = "vapolia.analytics.optedOutAt";

    readonly TimeProvider time = time ?? TimeProvider.System;
    readonly Lock gate = new();

    /// <summary>True refused, false accepted, null not answered.</summary>
    public bool? IsOptedOut
    {
        get
        {
            lock (gate)
            {
                if (get(KeyOptedOut) is not { } answer)
                    return null;
                if (answer != "true")
                    return false;

                var now = time.GetUtcNow();
                TimeSpan? age = long.TryParse(get(KeyOptedOutAt), System.Globalization.CultureInfo.InvariantCulture, out var ms)
                    ? now - DateTimeOffset.FromUnixTimeMilliseconds(ms)
                    : null;

                if (age >= refusalLifetime)
                {
                    remove(KeyOptedOut);
                    remove(KeyOptedOutAt);
                    return null;
                }

                if (age is null || age < TimeSpan.Zero || age >= TimeSpan.FromDays(1) || age >= refusalLifetime / 10)
                    WriteDate(now);
                return true;
            }
        }
        set
        {
            lock (gate)
            {
                // The date first: a process that ends in between leaves no refusal that looks old.
                if (value == true)
                    WriteDate(time.GetUtcNow());
                else
                    remove(KeyOptedOutAt);

                if (value is { } answer)
                    set(KeyOptedOut, answer ? "true" : "false");
                else
                    remove(KeyOptedOut);
            }
        }
    }

    void WriteDate(DateTimeOffset at)
        => set(KeyOptedOutAt, at.ToUnixTimeMilliseconds().ToString(System.Globalization.CultureInfo.InvariantCulture));
}
