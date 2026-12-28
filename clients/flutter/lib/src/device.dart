import 'dart:ui';

import 'platform.dart';

/// The two settings the client reads from the device: the language and the region. No hardware id, no advertising id, no geolocation.
abstract final class DeviceProbe {
  /// The device's region setting, null when unknown.
  static String? currentRegion() =>
      regionSetting() ?? PlatformDispatcher.instance.locale.countryCode;

  /// The language and the region setting as a BCP-47 tag, for the consent regime.
  static String currentLocale() {
    final language = PlatformDispatcher.instance.locale.languageCode;
    final region = currentRegion();
    return region == null ? language : '$language-$region';
  }

  /// Minutes east of UTC at that instant. Null outside the inhabited range.
  static int? timeZoneOffset(DateTime at) {
    final minutes = at.toLocal().timeZoneOffset.inMinutes;
    return minutes >= -12 * 60 && minutes <= 14 * 60 ? minutes : null;
  }
}
