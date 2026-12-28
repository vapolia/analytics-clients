/// Flutter client for the Vapolia audience-measurement collector.
library;

export 'src/analytics.dart' show Analytics;
export 'src/consent.dart'
    show localeRequiresPriorConsent, priorConsentCountries;
export 'src/options.dart'
    show
        AnalyticsAdvancedOptions,
        AnalyticsAppOptions,
        AnalyticsErrorHandler,
        AnalyticsLogger,
        AnalyticsOptions,
        AnalyticsStats,
        InstallSeed,
        installAgeBucket;
export 'src/storage.dart' show AnalyticsStorage;
