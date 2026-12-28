namespace Vapolia.Analytics.Client.Tests;

[TestClass]
public class StoredAnswerTests
{
    readonly Dictionary<string, string> preferences = [];
    readonly MovableClock clock = new(DateTimeOffset.UtcNow);

    StoredAnswer Answer() => new(k => preferences.GetValueOrDefault(k), (k, v) => preferences[k] = v, k => preferences.Remove(k), TimeSpan.FromDays(390), clock);

    [TestMethod]
    public void NothingIsWrittenBeforeAnAnswer()
    {
        Assert.IsNull(Answer().IsOptedOut);
        Assert.IsEmpty(preferences);
    }

    [TestMethod]
    public void AnUnusedRefusalLapsesIntoAnUnansweredQuestion()
    {
        Answer().IsOptedOut = true;

        clock.Advance(TimeSpan.FromDays(389));
        Assert.IsTrue(Answer().IsOptedOut);

        clock.Advance(TimeSpan.FromDays(389));
        Assert.IsTrue(Answer().IsOptedOut, "the previous read refreshed it");

        clock.Advance(TimeSpan.FromDays(390));
        Assert.IsNull(Answer().IsOptedOut);
        Assert.IsEmpty(preferences);
    }

    [TestMethod]
    public void ARefusalWithoutADateStartsItsLifetimeAtTheFirstRead()
    {
        preferences[StoredAnswer.KeyOptedOut] = "true";

        Assert.IsTrue(Answer().IsOptedOut);
        clock.Advance(TimeSpan.FromDays(390));
        Assert.IsNull(Answer().IsOptedOut);
    }

    [TestMethod]
    public void AnAcceptanceDoesNotLapse()
    {
        Answer().IsOptedOut = false;

        clock.Advance(TimeSpan.FromDays(1000));
        Assert.IsFalse(Answer().IsOptedOut);
    }
}
