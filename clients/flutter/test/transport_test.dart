import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:vapolia_analytics/src/clean.dart';
import 'package:vapolia_analytics/src/platform_io.dart';
import 'package:vapolia_analytics/src/transport.dart';

import 'support.dart';

class FakeHeaders extends Fake implements HttpHeaders {
  final values = <String, String>{};

  @override
  ContentType? contentType;

  @override
  void set(String name, Object value, {bool preserveHeaderCase = false}) =>
      values[name] = '$value';

  @override
  String? value(String name) => values[name];
}

class FakeResponse extends Fake implements HttpClientResponse {
  FakeResponse(this.statusCode);

  @override
  final int statusCode;

  @override
  final FakeHeaders headers = FakeHeaders();

  @override
  Future<E> drain<E>([E? futureValue]) async => futureValue as E;
}

class FakeRequest extends Fake implements HttpClientRequest {
  FakeRequest(this.answer);

  final Future<HttpClientResponse> Function() answer;
  final body = <int>[];
  bool isAborted = false;
  bool isClosed = false;

  @override
  final FakeHeaders headers = FakeHeaders();

  @override
  int contentLength = -1;

  @override
  void add(List<int> data) => body.addAll(data);

  @override
  Future<HttpClientResponse> close() {
    isClosed = true;
    return answer();
  }

  @override
  void abort([Object? exception, StackTrace? stackTrace]) => isAborted = true;
}

class FakeHttpClient extends Fake implements HttpClient {
  FakeHttpClient(this.connect);

  final Future<HttpClientRequest> Function() connect;
  final urls = <Uri>[];

  @override
  Duration? connectionTimeout;

  @override
  Future<HttpClientRequest> postUrl(Uri url) {
    urls.add(url);
    return connect();
  }
}

void main() {
  HttpTransport transport(FakeHttpClient client, {String? token}) =>
      HttpOverrides.runZoned(
        () => HttpTransport(
          url,
          timeout: const Duration(seconds: 10),
          token: token,
        ),
        createHttpClient: (_) => client,
      );

  test('posts the body as json, with the token as a bearer', () async {
    final request = FakeRequest(() async => FakeResponse(204));
    final client = FakeHttpClient(() async => request);

    final result = await transport(client, token: 'abc').post('{"a":"é"}');

    expect(result, isA<Sent>());
    expect(client.urls, [url]);
    expect(utf8.decode(request.body), '{"a":"é"}');
    expect(request.contentLength, request.body.length);
    expect(request.headers.contentType?.mimeType, 'application/json');
    expect(request.headers.values, {'authorization': 'Bearer abc'});
  });

  test('sends no header of its own without a token', () async {
    final request = FakeRequest(() async => FakeResponse(204));
    await transport(FakeHttpClient(() async => request)).post('{}');
    expect(request.headers.values, isEmpty);
  });

  test('passes Retry-After on', () async {
    final response = FakeResponse(429)..headers.set('retry-after', 7);
    final request = FakeRequest(() async => response);
    final result =
        await transport(FakeHttpClient(() async => request)).post('{}');
    expect((result as RetryLater).after, const Duration(seconds: 7));
  });

  test('a network error is worth a retry', () async {
    final result = await transport(
      FakeHttpClient(() async => throw const SocketException('offline')),
    ).post('{}');
    expect((result as RetryLater).error, isA<SocketException>());
  });

  testFake('a request without an answer is aborted at the timeout', (async) {
    final request = FakeRequest(() => Completer<HttpClientResponse>().future);
    SendResult? result;
    unawaited(transport(FakeHttpClient(() async => request))
        .post('{}')
        .then((r) => result = r));

    async.elapse(const Duration(seconds: 10));
    expect(result, isA<RetryLater>());
    expect(request.isAborted, isTrue);
  });

  testFake('a connection opened after the timeout sends nothing', (async) {
    final opening = Completer<HttpClientRequest>();
    final request = FakeRequest(() async => FakeResponse(204));
    unawaited(transport(FakeHttpClient(() => opening.future)).post('{}'));

    async.elapse(const Duration(seconds: 10));
    opening.complete(request);
    async.flushMicrotasks();
    expect(request.isAborted, isTrue);
    expect(request.isClosed, isFalse);
  });

  test('what each status means', () {
    expect(resultOf(204, null), isA<Sent>());
    for (final status in [302, 400, 401, 404, 413]) {
      expect(resultOf(status, null), isA<Refused>(), reason: '$status');
    }
    for (final status in [429, 500, 503]) {
      expect(resultOf(status, null), isA<RetryLater>(), reason: '$status');
    }
    for (final unusable in [null, 'soon', '-3']) {
      expect((resultOf(429, unusable) as RetryLater).after, Duration.zero);
    }
  });

  // Calls CoreFoundation, the same functions as on iOS.
  test(
    'reads the region setting of an Apple host',
    () => expect(Clean.country(regionSetting()), isNotNull),
    testOn: 'mac-os',
  );
}
