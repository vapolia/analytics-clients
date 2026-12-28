sealed class SendResult {
  const SendResult();
}

final class Sent extends SendResult {
  const Sent();
}

/// Worth sending again: a network error, a 5xx, or a 429 with its `Retry-After`.
final class RetryLater extends SendResult {
  const RetryLater(this.reason, {this.after = Duration.zero, this.error});

  final String reason;
  final Duration after;
  final Object? error;
}

/// A retry cannot fix it: unknown source, refused token, malformed payload.
final class Refused extends SendResult {
  const Refused(this.reason);

  final String reason;
}

/// What the sender needs from the network. [post] never throws.
abstract interface class Transport {
  Future<SendResult> post(String body);
  void close();
}

SendResult resultOf(int status, String? retryAfter) {
  if (status >= 200 && status < 300) return const Sent();
  if (status == 429) {
    final seconds = int.tryParse(retryAfter?.trim() ?? '') ?? 0;
    return RetryLater(
      'rate limited (429)',
      after: Duration(seconds: seconds > 0 ? seconds : 0),
    );
  }
  if (status == 404) return const Refused('unknown source (404)');
  if (status < 500) return Refused('refused with $status');
  return RetryLater('collector answered $status');
}
