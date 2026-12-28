# AGENTS.md

Guidance for coding agents working in this repository.

## Commit messages

Write commit messages in English.

## Dependencies

Update every dependency and fix the reported vulnerabilities at least once a day. Before other work, read the date of the last commit
whose message starts with `Dependencies`. When it is not today's, do these steps first:

1. List the open alerts: `gh api --paginate "repos/vapolia/analytics-clients/dependabot/alerts?state=open"`.
2. Update each client to its latest versions:

| Client | Update | Check |
|---|---|---|
| `js`, `node` | `pnpm update --latest --depth 100` | `pnpm audit`, `pnpm outdated`, `pnpm test`, `pnpm typecheck`, `pnpm build` |
| `rust` | `cargo update` | `cargo test --locked --all-features` |
| `flutter` | `flutter pub outdated`, then `pubspec.yaml` | `flutter analyze`, `flutter test` |
| `dotnet` | `dotnet list <project> package --outdated`, then the project files | The tests, on every target framework |
| `kotlin` | `gradle/libs.versions.toml` and the Gradle wrapper | `./gradlew :analytics:testDebugUnitTest` |
| `.github/workflows` | The major version of each action, and the Flutter version | The runs after the push |

The Go, PHP and Swift clients have no dependency.

3. For a vulnerable transitive package whose parent has no fix, set a minimum version under `overrides` in `clients/js/pnpm-workspace.yaml`.
4. Keep the minimum versions the clients support: the Rust `rust-version`, the Flutter and Go minimums, Node 22, Android minSdk 24.
