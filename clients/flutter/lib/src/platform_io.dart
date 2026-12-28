import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'transport.dart';

Transport? createTransport(Uri url,
        {required Duration timeout, String? token}) =>
    HttpTransport(url, timeout: timeout, token: token);

/// One request to `POST {endpoint}/{source}`, on the `HttpClient` of `dart:io`.
final class HttpTransport implements Transport {
  HttpTransport(this._url, {required Duration timeout, String? token})
      : _timeout = timeout,
        _token = token,
        _client = HttpClient()..connectionTimeout = timeout;

  final Uri _url;
  final Duration _timeout;
  final String? _token;
  final HttpClient _client;

  @override
  Future<SendResult> post(String body) async {
    HttpClientRequest? request;
    var expired = false;

    Future<SendResult> send() async {
      final opened = request = await _client.postUrl(_url);
      if (expired) {
        opened.abort();
        return const RetryLater('timeout');
      }

      final bytes = utf8.encode(body);
      opened.headers.contentType = ContentType.json;
      if (_token case final token? when token.isNotEmpty) {
        opened.headers.set(HttpHeaders.authorizationHeader, 'Bearer $token');
      }
      opened.contentLength = bytes.length;
      opened.add(bytes);

      final response = await opened.close();
      // Read to the end, so the connection goes back to the pool.
      await response.drain<void>();
      return resultOf(
        response.statusCode,
        response.headers.value(HttpHeaders.retryAfterHeader),
      );
    }

    try {
      return await send().timeout(_timeout);
    } catch (error) {
      expired = true;
      request?.abort();
      return RetryLater('network error: $error', error: error);
    }
  }

  @override
  void close() => _client.close();
}

/// The region setting of an Apple device, or null elsewhere.
///
/// `PlatformDispatcher.locale` is the preferred language on iOS: a phone in British English set to Germany says `en-GB` there.
/// CoreFoundation gives the region setting itself, without a native plugin.
String? regionSetting() {
  if (!Platform.isIOS && !Platform.isMacOS) return null;

  try {
    final library = DynamicLibrary.process();
    final copyCurrent = library.lookupFunction<Pointer<Void> Function(),
        Pointer<Void> Function()>('CFLocaleCopyCurrent');
    final getValue = library.lookupFunction<
        Pointer<Void> Function(Pointer<Void>, Pointer<Void>),
        Pointer<Void> Function(
            Pointer<Void>, Pointer<Void>)>('CFLocaleGetValue');
    final release = library.lookupFunction<Void Function(Pointer<Void>),
        void Function(Pointer<Void>)>('CFRelease');
    final lengthOf = library.lookupFunction<Long Function(Pointer<Void>),
        int Function(Pointer<Void>)>('CFStringGetLength');
    final characterAt = library.lookupFunction<
        Uint16 Function(Pointer<Void>, Long),
        int Function(Pointer<Void>, int)>('CFStringGetCharacterAtIndex');
    final countryCode =
        library.lookup<Pointer<Void>>('kCFLocaleCountryCode').value;

    final locale = copyCurrent();
    if (locale == nullptr) return null;
    try {
      // Owned by the locale, so not released on its own.
      final region = getValue(locale, countryCode);
      if (region == nullptr) return null;
      return String.fromCharCodes([
        for (var i = 0; i < lengthOf(region); i++) characterAt(region, i),
      ]);
    } finally {
      release(locale);
    }
  } on ArgumentError {
    // A symbol is missing: the caller falls back on the locale.
    return null;
  }
}
