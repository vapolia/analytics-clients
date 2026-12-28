import 'dart:async';
import 'dart:math';

import 'batch.dart';
import 'clean.dart';
import 'options.dart';
import 'spool.dart';
import 'transport.dart';

typedef Report = void Function(
  Object? error,
  String reason, {
  required bool permanent,
});

/// Buffers events, groups them per [BatchKey], and sends one request at a time.
///
/// An event stays in its group while its request is in flight, so the spool still holds it if the process is killed meanwhile.
final class Sender {
  Sender(
    this._options, {
    required Transport transport,
    required Spool? spool,
    required Report report,
    required DateTime Function() now,
  })  : _transport = transport,
        _spool = spool,
        _report = report,
        _now = now;

  static const _maxRetryDelay = Duration(seconds: 5);

  final AnalyticsAdvancedOptions _options;
  final Transport _transport;
  final Spool? _spool;
  final Report _report;
  final DateTime Function() _now;

  final _groups = <BatchKey, List<Event>>{};
  int _held = 0;

  int _accepted = 0, _rejected = 0, _dropped = 0, _sent = 0, _requests = 0;

  DateTime? _windowStart;
  int _windowCount = 0;

  /// Bumped by [clear]: a send that started before must not touch the events queued after.
  int _epoch = 0;

  // The send jobs run one after the other.
  Future<void> _jobs = Future.value();
  int _jobCount = 0;
  final _fullGroups = <BatchKey>{};

  Timer? _flushTimer;
  Timer? _spoolTimer;
  Completer<void>? _retryDelay;
  bool _stopping = false;

  AnalyticsStats get stats => AnalyticsStats(
        accepted: _accepted,
        rejected: _rejected,
        dropped: _dropped,
        sent: _sent,
        requests: _requests,
      );

  /// Queues what the last run could not send, then starts the periodic flush.
  void start(Iterable<Pending> spooled) {
    for (final (:key, :event) in spooled) {
      (_groups[key] ??= []).add(event);
      _held++;
    }
    _flushTimer = Timer.periodic(_options.flushInterval, (_) {
      if (_jobCount == 0 && _held > 0) unawaited(flush());
    });
  }

  void reject() => _rejected++;

  void track(Pending pending) {
    if (_stopping) return;
    if (_held >= _options.queueCapacity) {
      _dropped++;
      _report(null, 'the queue is full', permanent: false);
      return;
    }

    _accepted++;
    _held++;
    final group = _groups[pending.key] ??= [];
    group.add(pending.event);

    if (group.length >= _options.batchSize && _fullGroups.add(pending.key)) {
      unawaited(_enqueue(() {
        _fullGroups.remove(pending.key);
        return _sendGroup(pending.key);
      }));
    }
    // Not restarted by each event: a steady stream would otherwise postpone the write forever.
    if (_spool != null) _spoolTimer ??= Timer(_options.spoolDebounce, persist);
  }

  /// Sends what is queued.
  Future<void> flush() => _enqueue(() async {
        final epoch = _epoch;
        for (final key in _groups.keys.toList()) {
          if (epoch != _epoch) return;
          await _sendGroup(key);
        }
      });

  /// Writes the queue to storage now.
  Future<void> persist() async {
    _spoolTimer?.cancel();
    _spoolTimer = null;
    await _spool?.save([
      for (final MapEntry(:key, value: events) in _groups.entries)
        for (final event in events) (key: key, event: event),
    ]);
  }

  /// Drops everything held, storage included. A request already on the wire still leaves, and is not retried.
  Future<void> clear() async {
    _epoch++;
    _dropped += _held;
    _held = 0;
    _groups.clear();
    _spoolTimer?.cancel();
    _spoolTimer = null;
    _endRetryDelay();
    await _spool?.clear();
  }

  /// One last flush without retries, then the sender stops. What it could not send stays in storage.
  Future<void> stop() async {
    _stopping = true;
    _flushTimer?.cancel();
    _endRetryDelay();
    await flush();
    await persist();
    _transport.close();
  }

  Future<void> _enqueue(Future<void> Function() job) {
    _jobCount++;
    return _jobs = _jobs.then((_) async {
      try {
        await job();
      } catch (error) {
        // One failed job must not end the chain.
        _report(error, 'the send failed', permanent: false);
      }
      _jobCount--;
      await persist();
    });
  }

  Future<void> _sendGroup(BatchKey key) async {
    final group = _groups[key];
    if (group == null) return;
    final epoch = _epoch;

    // The collector refuses them on arrival.
    final oldest = _now().subtract(maxEventAge).millisecondsSinceEpoch;
    final before = group.length;
    group.removeWhere((event) => event.ts <= oldest);
    if (before > group.length) {
      _drop(before - group.length, 'older than the collector accepts');
    }

    // Kept events stay at the head of the group. Events tracked during the send are appended, and wait for the next one.
    var kept = 0;
    var remaining = group.length;
    while (remaining > 0) {
      final count = min(remaining, _options.batchSize);
      final chunk = group.sublist(kept, kept + count);
      final isDone = await _send(key, chunk, epoch);
      if (epoch != _epoch) return;

      if (isDone) {
        group.removeRange(kept, kept + count);
      } else {
        kept += count;
      }
      remaining -= count;
    }
    if (group.isEmpty) _groups.remove(key);
  }

  /// Sends one batch and accounts for it. Returns false when the events are to be sent again later.
  Future<bool> _send(BatchKey key, List<Event> events, int epoch) async {
    final body = encodeBatch(key, events);

    for (var attempt = 1;; attempt++) {
      _requests++;
      final result = await _transport.post(body);

      switch (result) {
        case Sent():
          _sent += events.length;
          if (epoch == _epoch) {
            _held -= events.length;
          } else {
            // Counted by [clear] while the request was on the wire.
            _dropped -= events.length;
          }
          return true;

        case _ when epoch != _epoch:
          return false;

        case Refused(:final reason):
          _drop(events.length, reason);
          return true;

        case RetryLater(:final reason, :final after, :final error):
          if (attempt >= _options.maxAttempts || _stopping) {
            _report(
              error,
              'keeping ${events.length} events: $reason',
              permanent: false,
            );
            return false;
          }
          final delay = after > Duration.zero
              ? after
              : Duration(milliseconds: 250 << min(attempt - 1, 10));
          await _waitToRetry(delay < _maxRetryDelay ? delay : _maxRetryDelay);
          if (epoch != _epoch) return false;
      }
    }
  }

  void _drop(int count, String reason) {
    _dropped += count;
    _held -= count;
    _report(null, 'dropping $count events: $reason', permanent: true);
  }

  /// A fixed window: once it is full, everything is dropped until it ends.
  /// Counts one event in the rate window. False when the window is saturated: the event is lost.
  bool admits() {
    if (_withinRate()) return true;
    _dropped++;
    return false;
  }

  bool _withinRate() {
    final limit = _options.maxEventsPerWindow;
    if (limit <= 0) return true;

    final now = _now();
    final elapsed = switch (_windowStart) {
      null => _options.rateWindow,
      final start => now.difference(start),
    };
    if (elapsed >= _options.rateWindow || elapsed.isNegative) {
      _windowStart = now;
      _windowCount = 0;
    }

    _windowCount++;
    // Reported once per window, not once per dropped event.
    if (_windowCount == limit + 1) {
      _report(
        null,
        'rate window full ($limit events per ${_options.rateWindow.inSeconds} s), dropping until it ends',
        permanent: false,
      );
    }
    return _windowCount <= limit;
  }

  Future<void> _waitToRetry(Duration delay) async {
    final waiting = _retryDelay = Completer<void>();
    final timer = Timer(delay, _endRetryDelay);
    await waiting.future;
    timer.cancel();
  }

  void _endRetryDelay() {
    _retryDelay?.complete();
    _retryDelay = null;
  }
}
