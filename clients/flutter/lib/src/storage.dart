import 'package:shared_preferences/shared_preferences.dart';

/// The key/value store the client persists to. An app that has its own passes it as `advanced.storage`.
abstract interface class AnalyticsStorage {
  Future<String?> getItem(String key);
  Future<void> setItem(String key, String value);
  Future<void> removeItem(String key);
}

/// The default: `UserDefaults` on iOS, the app's preferences DataStore on Android.
final class SharedPreferencesStorage implements AnalyticsStorage {
  final _preferences = SharedPreferencesAsync();

  @override
  Future<String?> getItem(String key) => _preferences.getString(key);

  @override
  Future<void> setItem(String key, String value) =>
      _preferences.setString(key, value);

  @override
  Future<void> removeItem(String key) => _preferences.remove(key);
}

/// Runs the writes one after the other, so a removal asked for after a write always ends last. A failed write is reported, not thrown.
final class SerialStorage {
  SerialStorage(this._storage, this._onFailure);

  final AnalyticsStorage _storage;
  final void Function(Object error, String key) _onFailure;
  Future<void> _last = Future.value();

  Future<String?> read(String key) => _storage.getItem(key);

  Future<void> write(String key, String value) =>
      _run(key, () => _storage.setItem(key, value));

  Future<void> remove(String key) => _run(key, () => _storage.removeItem(key));

  /// Completes once every write asked for so far is done.
  Future<void> get idle => _last;

  Future<void> _run(String key, Future<void> Function() operation) =>
      _last = _last.then((_) async {
        try {
          await operation();
        } catch (error) {
          _onFailure(error, key);
        }
      });
}
