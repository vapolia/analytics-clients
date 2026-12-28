import 'dart:async';

import 'package:flutter/widgets.dart';

import 'batch.dart';
import 'clean.dart';
import 'consent.dart';
import 'device.dart';
import 'identity.dart';
import 'options.dart';
import 'sender.dart';
import 'spool.dart';
import 'storage.dart';
import 'transport.dart';

typedef _Held = ({
  String name,
  Map<String, Object> props,
  String context,
  DateTime at,
  int? tz,
});

/// One running client: the identity, the consent gate, the sender and the lifecycle observer.
///
/// `Analytics` is the entry point an app uses. This class takes its clock, storage and transport from its caller.
final class AnalyticsClient with WidgetsBindingObserver {
  AnalyticsClient(
    this._options, {
    required AnalyticsStorage storage,
    required Transport transport,
    required this.country,
    String? locale,
    DateTime Function() now = DateTime.now,
    int? Function(DateTime at) timeZoneOffset = DeviceProbe.timeZoneOffset,
    this.onForeground,
    this.onBackground,
  })  : _now = now,
        _timeZoneOffset = timeZoneOffset {
    final advanced = _options.advanced;
    _storage = SerialStorage(
      storage,
      (error, key) => _report(error, 'cannot write $key', permanent: false),
    );
    identity = Identity(
      _storage,
      requiresPriorConsent:
          _options.requiresPriorConsent ?? localeRequiresPriorConsent(locale),
      now: now,
      idLifetime: advanced.installIdLifetime,
      optOutLifetime: advanced.optOutLifetime,
    );
    _spool = Spool(_storage, _options.source, advanced.spoolCapacity);
    _sender = Sender(
      advanced,
      transport: transport,
      spool: advanced.spoolCapacity > 0 ? _spool : null,
      report: _report,
      now: now,
    );
  }

  final AnalyticsOptions _options;
  final DateTime Function() _now;
  final int? Function(DateTime at) _timeZoneOffset;
  late final SerialStorage _storage;
  late final Identity identity;
  late final Spool _spool;
  late final Sender _sender;

  /// The region setting, or the app's correction of it.
  String? country;

  void Function()? onForeground;
  void Function()? onBackground;

  /// What was tracked before storage answered or while the consent question is unanswered, in memory only. An acceptance sends it. A
  /// refusal or the end of the process drops it.
  final _held = <_Held>[];
  final _reportedProps = <(String, String, String)>{};

  Future<void>? _starting;
  bool _isReady = false;
  bool _isUnusable = false;
  bool _isInForeground = false;

  bool get isReady => _isReady;
  bool get isOptedOut => !_isReady || identity.isOptedOut;
  AnalyticsStats get stats => _sender.stats;

  /// The current id, created when there is none yet. Null when nothing may be measured.
  String? get installId => !_isReady || _isExcluded(Clean.country(country))
      ? null
      : identity.current();

  /// The regime asks first, and the person has not answered.
  bool get _isUnanswered =>
      identity.consentAnswer == null && identity.isOptedOut;

  Future<void> start() => _starting ??= _start();

  Future<void> _start() async {
    final Iterable<Pending> spooled;
    try {
      await identity.load();
      if (_options.seedInstallId case final seed? when identity.acceptsSeed) {
        identity.seed = await _readSeed(seed);
      }

      // What a previous session wrote must not leave while the person is opted out, or has not answered under a regime that asks first.
      if (identity.isOptedOut || _options.advanced.spoolCapacity <= 0) {
        await _spool.clear();
        spooled = const [];
      } else {
        spooled = (await _spool.load())
            .where((pending) => !_isExcluded(pending.key.country));
      }
    } catch (error) {
      // An unreadable storage may hold a refusal.
      _isUnusable = true;
      _held.clear();
      _report(
        error,
        'cannot read the storage, nothing is measured until the next start',
        permanent: true,
      );
      return;
    }

    _sender.start(spooled);
    _isReady = true;
    if (!_isUnanswered) _release();

    WidgetsBinding.instance.addObserver(this);
    final state = WidgetsBinding.instance.lifecycleState;
    if (state != null) didChangeAppLifecycleState(state);
  }

  Future<InstallSeed?> _readSeed(
    FutureOr<InstallSeed?> Function() seed,
  ) async {
    try {
      return await seed();
    } catch (error) {
      _report(error, 'seedInstallId threw', permanent: false);
      return null;
    }
  }

  void track(String name, Map<String, Object?>? props) {
    if (_isUnusable) return;
    final isHeld = !_isReady || _isUnanswered;
    if (Clean.text(name) == null ||
        !isHeld &&
            (identity.isOptedOut || _isExcluded(Clean.country(country)))) {
      _sender.reject();
      return;
    }
    // A held event counts when it is tracked, not when an acceptance sends it.
    if (!_sender.admits()) return;

    final at = _now();
    final event = (
      name: name,
      props: Clean.props(
        props,
        dropped: (key, reason) => _reportProp(name, key, reason),
      ),
      context: _currentContext(),
      at: at,
      tz: _timeZoneOffset(at),
    );

    if (isHeld) {
      if (_held.length < maxEventsPerBatch) _held.add(event);
      return;
    }
    _send(event);
  }

  void _send(_Held event) {
    final name = Clean.text(event.name);
    final region = Clean.country(country);
    // Checked before the id is read: reading it creates it, and an excluded country stores nothing.
    final installId =
        name == null || _isExcluded(region) ? null : identity.current();
    if (name == null || installId == null) {
      _sender.reject();
      return;
    }

    _sender.track((
      key: (installId: installId, country: region, context: event.context),
      event: Event(
        name,
        event.at.millisecondsSinceEpoch,
        props: event.props,
        tz: event.tz,
      ),
    ));
  }

  void _release() {
    final held = [..._held];
    _held.clear();
    held.forEach(_send);
  }

  Future<void> flush() async {
    await start();
    if (_isReady) await _sender.flush();
  }

  Future<void> stop() async {
    await start();
    WidgetsBinding.instance.removeObserver(this);
    _held.clear();
    await _sender.stop();
    await _storage.idle;
  }

  /// Records the answer once storage has been read. A refusal forgets the id and everything not sent.
  Future<void> setOptedOut(bool value) async {
    await start();

    final wasUnanswered = identity.consentAnswer == null;
    identity.answer(optedOut: value);
    if (value) {
      _held.clear();
      await _sender.clear();
    } else if (wasUnanswered && _isReady) {
      _release();
    }
    await _storage.idle;
  }

  /// Foreground is raised once per foreground period: an app switcher or a notification centre pulled down goes through `inactive`
  /// and back to `resumed` without `paused`.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    switch (state) {
      case AppLifecycleState.resumed:
        if (_isInForeground) return;
        _isInForeground = true;
        _guard('onForeground', onForeground);

      case AppLifecycleState.paused:
        _isInForeground = false;
        _guard('onBackground', onBackground);
        if (!_options.app.flushesOnBackground) return;
        // The isolate is suspended soon after: the write comes first, the send is best effort.
        unawaited(_sender.persist());
        unawaited(_sender.flush());

      case AppLifecycleState.inactive:
      case AppLifecycleState.hidden:
      case AppLifecycleState.detached:
        break;
    }
  }

  bool _isExcluded(String? region) =>
      region != null &&
      _options.excludedCountries.any((c) => Clean.country(c) == region);

  String _currentContext() {
    Map<String, Object?>? current;
    _guard('context', () => current = _options.context?.call());
    return encodeContext(
      Clean.props(
        current,
        maxKeys: maxContextKeys,
        dropped: (key, reason) => _reportProp('(context)', key, reason),
      ),
    );
  }

  /// Logs a prop or a context key left out of an event, once per event name, key and reason.
  void _reportProp(String event, String key, String reason) {
    if (_reportedProps.length < 256 &&
        _reportedProps.add((event, key, reason))) {
      _options.advanced.logger
          ?.warn('analytics: $event: prop $key dropped: $reason');
    }
  }

  void _report(Object? error, String reason, {required bool permanent}) {
    final logger = _options.advanced.logger;
    if (permanent) {
      logger?.error('analytics: $reason', error);
    } else {
      logger?.warn('analytics: $reason', error);
    }

    try {
      _options.advanced.onError?.call(error, reason, permanent);
    } catch (thrown) {
      logger?.warn('analytics: onError threw', thrown);
    }
  }

  /// Runs a callback of the app. What it throws is logged, and reaches neither `track` nor the sender.
  void _guard(String name, void Function()? callback) {
    try {
      callback?.call();
    } catch (error) {
      _options.advanced.logger?.error('analytics: $name threw', error);
    }
  }
}
