import 'transport.dart';

/// Null: the web is not supported.
Transport? createTransport(Uri url,
        {required Duration timeout, String? token}) =>
    null;

String? regionSetting() => null;
