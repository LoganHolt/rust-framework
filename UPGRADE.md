# Upgrade guide

Each section of this guide covers one minor version of Laravel for Rust and lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the framework's public API. Cargo treats it as incompatible, so an application that requires `laravel-rust = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-rust` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

## Unreleased

### Matching on database drivers

When you enable `database-surrealdb` or either embedded feature, add a `Driver::SurrealDb` arm to exhaustive matches on `laravel::db::Driver`. If a helper only needs to know whether it is using SurrealDB, call `driver.is_surrealdb()`. The method is available on every database build.

The [SurrealDB driver](docs/database.md#surrealdb) uses SurrealQL. Review any raw queries and migrations before changing the connection URL.
