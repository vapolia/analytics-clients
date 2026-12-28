/// The transport and the region setting. The web gets an implementation that does nothing, so an app that also targets it compiles.
library;

export 'platform_web.dart' if (dart.library.io) 'platform_io.dart';
