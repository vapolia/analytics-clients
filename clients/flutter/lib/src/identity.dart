import 'dart:math';

import 'clean.dart';
import 'options.dart';
import 'storage.dart';

/// Holds the installation id, its dates and the consent answer, in memory after [load] and in storage.
///
/// The keys and the text format are those of the .NET client. The storage is the app's own preferences, never the Keychain, which
/// would outlive the installation.
final class Identity {
  Identity(
    this._storage, {
    required this.requiresPriorConsent,
    required DateTime Function() now,
    Duration idLifetime = const Duration(days: 390),
    Duration optOutLifetime = const Duration(days: 390),
  })  : _now = now,
        _idLifetime = idLifetime,
        _optOutLifetime = optOutLifetime;

  static const _keyId = 'vapolia.analytics.installId';
  static const _keyIssuedAt = 'vapolia.analytics.installIdIssuedAt';
  static const _keyFirstSeen = 'vapolia.analytics.firstSeen';
  static const _keyFirstRunDone = 'vapolia.analytics.firstRunDone';
  static const _keyOptedOut = 'vapolia.analytics.optedOut';
  static const _keyOptedOutAt = 'vapolia.analytics.optedOutAt';

  final SerialStorage _storage;
  final bool requiresPriorConsent;
  final DateTime Function() _now;
  final Duration _idLifetime;
  final Duration _optOutLifetime;

  String? _id;
  DateTime? _issuedAt;
  DateTime? _firstSeen;
  bool _firstRunDone = false;
  bool? _optedOut;
  InstallSeed? _seed;

  /// Reads storage. Throws when it cannot be read: a stored refusal would otherwise be ignored.
  Future<void> load() async {
    final [id, issuedAt, firstSeen, firstRunDone, optedOut, optedOutAt] =
        await Future.wait([
      _storage.read(_keyId),
      _storage.read(_keyIssuedAt),
      _storage.read(_keyFirstSeen),
      _storage.read(_keyFirstRunDone),
      _storage.read(_keyOptedOut),
      _storage.read(_keyOptedOutAt),
    ]);

    _id = Clean.installId(id);
    _issuedAt = _parse(issuedAt);
    _firstSeen = _parse(firstSeen);
    _firstRunDone = firstRunDone != null;
    _optedOut = optedOut == null ? null : optedOut == 'true';

    if (_optedOut != true) return;

    // A refusal is refreshed at every start, and lapses into an unanswered question once nobody opened the app for its lifetime.
    final now = _now();
    final recordedAt = _parse(optedOutAt) ?? now;
    if (now.difference(recordedAt) >= _optOutLifetime) {
      _optedOut = null;
      _remove(_keyOptedOut);
      _remove(_keyOptedOutAt);
    } else {
      _writeTime(_keyOptedOutAt, now);
    }
  }

  /// Whether a seed would be used: nothing was ever measured here, and nobody refused.
  bool get acceptsSeed => _id == null && !_firstRunDone && _optedOut != true;

  /// An installation created by another SDK, adopted when the first id is due.
  set seed(InstallSeed? seed) =>
      _seed = Clean.installId(seed?.installId) == null ? null : seed;

  /// True accepted, false refused, null not answered yet.
  bool? get consentAnswer => switch (_optedOut) {
        null => null,
        final optedOut => !optedOut,
      };

  bool get isOptedOut => _optedOut ?? requiresPriorConsent;

  /// Records the person's answer. A refusal forgets the id, so an acceptance later cannot resume the same installation.
  void answer({required bool optedOut}) {
    _optedOut = optedOut;
    _storage.write(_keyOptedOut, '$optedOut');
    if (!optedOut) {
      _remove(_keyOptedOutAt);
      return;
    }

    _writeTime(_keyOptedOutAt, _now());
    _id = _issuedAt = _firstSeen = _seed = null;
    _remove(_keyId);
    _remove(_keyIssuedAt);
    _remove(_keyFirstSeen);
  }

  /// The current id. Creates it when there is none, and renews it at its ceiling. Null when opted out.
  String? current() {
    if (isOptedOut) return null;

    if (_id == null) _adoptSeed();

    final now = _now();
    final issuedAt = _issuedAt;
    // A device clock moved backwards would otherwise freeze the id: reissue rather than extend.
    final isValid = issuedAt != null &&
        now.difference(issuedAt) < _idLifetime &&
        issuedAt.difference(now) <= const Duration(days: 1);
    if (_id case final id? when isValid) return id;

    final issued = randomUuid();
    _store(issued, issuedAt: now, firstSeen: _firstSeen ?? now);
    return issued;
  }

  /// Whether this installation has never been measured. Stored apart from the id: neither a renewal nor a refusal followed by an
  /// acceptance makes it a new installation.
  bool get isFirstRun => !_firstRunDone && _firstSeen == null && _seed == null;

  /// When this installation was first measured, kept across renewals. Null before the first event and when opted out.
  DateTime? get firstSeen => isOptedOut ? null : _firstSeen;

  void _adoptSeed() {
    final seed = _seed;
    _seed = null;
    if (seed == null) return;
    _store(
      Clean.installId(seed.installId)!,
      issuedAt: seed.issuedAt,
      firstSeen: seed.firstSeen,
    );
  }

  void _store(
    String id, {
    required DateTime issuedAt,
    required DateTime firstSeen,
  }) {
    _id = id;
    _issuedAt = issuedAt;
    _firstSeen = firstSeen;
    _firstRunDone = true;
    _storage.write(_keyId, id);
    _writeTime(_keyIssuedAt, issuedAt);
    _writeTime(_keyFirstSeen, firstSeen);
    _storage.write(_keyFirstRunDone, 'true');
  }

  void _remove(String key) => _storage.remove(key);

  void _writeTime(String key, DateTime value) =>
      _storage.write(key, '${value.millisecondsSinceEpoch}');

  static DateTime? _parse(String? value) => switch (int.tryParse(value ?? '')) {
        null => null,
        final ms => DateTime.fromMillisecondsSinceEpoch(ms),
      };
}

/// A random v4 UUID.
String randomUuid() {
  final random = Random.secure();
  final bytes = List.generate(16, (_) => random.nextInt(256));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;

  final hex = bytes.map((b) => b.toRadixString(16).padLeft(2, '0')).join();
  return '${hex.substring(0, 8)}-${hex.substring(8, 12)}-'
      '${hex.substring(12, 16)}-${hex.substring(16, 20)}-${hex.substring(20)}';
}
