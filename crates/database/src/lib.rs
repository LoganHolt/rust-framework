//! The database layer of Laravel for Rust: connections, the query builder, models, and pagination.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

// Without a driver, the connection and row enums have no variants. Report
// the missing feature before Rust checks the matches on those types.
cfg_select! {
    any(
        not(feature = "database"),
        feature = "database-sqlite",
        feature = "database-postgres",
        feature = "database-surrealdb",
        feature = "database-mysql"
    ) => {
        pub mod crypt;
        #[cfg(feature = "database")]
        pub mod db;
        #[cfg(feature = "database")]
        pub mod model;
        pub mod pagination;
    }
    _ => {
        compile_error!(
            "enable a database driver feature: `database-sqlite`, `database-postgres`, `database-mysql` or `database-surrealdb`"
        );
    }
}

#[doc(hidden)]
pub use laravel_core::*;
