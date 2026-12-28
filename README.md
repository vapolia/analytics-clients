# Vapolia Analytics: Clients SDK 

Doc: [Contract definition](clients/README.md)  
Legal: [What integrating a client commits you to](clients/OBLIGATIONS.md)  
Contributing: [Design notes](clients/README.code.md)  
Claude Code: the [`install-client` skill](plugins/analytics-client/skills/install-client/SKILL.md) walks the integration, from the package to the welcome popup. Add this repository as a plugin marketplace.

| Client | Runs on | Package |
|---|---|---|
| [Kotlin](clients/kotlin/README.md) | Android, minSdk 24 | `com.vapolia.analytics:analytics` |
| [Swift](clients/swift/README.md) | iOS 15+, macCatalyst | SwiftPM, product `VapoliaAnalytics` |
| [JS](clients/js/README.md) | Expo / React Native | `@vapolia/analytics` |
| [.NET](clients/dotnet/README.md) | MAUI, Android, iOS, Windows | `Vapolia.Analytics.Client` |
| [ASP.NET](clients/dotnet/README.md) | Blazor / ASP.NET Core | `Vapolia.Analytics.Client.AspNetCore` |
| [Flutter](clients/flutter/README.md) | Flutter 3.24+, iOS and Android | `vapolia_analytics` |
| [Go](clients/go/README.md) | Servers, and desktop apps on Windows, macOS and Linux | `github.com/vapolia/analytics-clients/clients/go` |
| [Rust](clients/rust/README.md) | Servers, and desktop apps on Windows, macOS and Linux | `vapolia-analytics`, from the repository |
| [Node](clients/node/README.md) | Node.js servers and websites, Node 22+ | `@vapolia/analytics-node` |
| [PHP](clients/php/README.md) | Server-rendered PHP sites, PHP 7.4+ | `clients/php/src/Analytics.php`, one file |

[![NuGet][dotnet-nuget-img]][dotnet-nuget-link]
[![NuGet][aspnet-nuget-img]][aspnet-nuget-link]
[![npm][js-npm-img]][js-npm-link]
[![npm][node-npm-img]][node-npm-link]

[dotnet-nuget-img]: https://img.shields.io/nuget/v/Vapolia.Analytics.Client
[dotnet-nuget-link]: https://www.nuget.org/packages/Vapolia.Analytics.Client/
[aspnet-nuget-img]: https://img.shields.io/nuget/v/Vapolia.Analytics.Client.AspNetCore
[aspnet-nuget-link]: https://www.nuget.org/packages/Vapolia.Analytics.Client.AspNetCore/
[js-npm-img]: https://img.shields.io/npm/v/@vapolia/analytics
[js-npm-link]: https://www.npmjs.com/package/@vapolia/analytics
[node-npm-img]: https://img.shields.io/npm/v/@vapolia/analytics-node
[node-npm-link]: https://www.npmjs.com/package/@vapolia/analytics-node
