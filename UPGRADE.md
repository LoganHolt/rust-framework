# Upgrade guide

Each section of this guide covers one minor version of Laravel for Rust and lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the framework's public API. Cargo treats it as incompatible, so an application that requires `laravel-rust = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-rust` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

## Unreleased

### Matching on database drivers

`laravel::db::Driver` has a new `SurrealDb` variant. It is present in every build, like the SQL variants, so add a `Driver::SurrealDb` arm to exhaustive matches. If a helper only needs to know whether it is using SurrealDB, call `driver.is_surrealdb()`. A connection can only select SurrealDB when `database-surrealdb` or one of the embedded features is enabled.

The [SurrealDB driver](docs/database.md#surrealdb) uses SurrealQL. Review any raw queries and migrations before changing the connection URL.
