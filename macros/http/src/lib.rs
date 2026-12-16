//! Laravel for Rust's procedural macros for requests, authentication, and routing.
//!
//! Use these macros through the `laravel` crate, which re-exports and documents them:
//!
//! - `#[laravel::auth::page]` and `laravel::auth::{Authenticatable, MustVerifyEmail, policy}`
//! - `#[laravel::input]` and `#[laravel::query]`
//! - `#[laravel::endpoint]`, `#[laravel::resource]`, and `#[laravel::security]`
//! - `#[laravel::http::middleware]`
//! - `laravel::routing::{resource!, debug_handler}`

mod api_resource;
mod auth_page;
mod authenticatable;
mod debug_handler;
mod endpoint;
mod input;
mod middleware;
mod policy;
mod query;
mod resource;
mod security;

use laravel_rust_macro_support::{self as syntax, NoArguments, attribute, expand};
use proc_macro::TokenStream;

#[proc_macro_attribute]
pub fn endpoint(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::endpoint]` goes on an async handler",
        endpoint::expand,
    )
}

#[proc_macro_derive(Authenticatable, attributes(auth))]
pub fn authenticatable(input: TokenStream) -> TokenStream {
    expand(input, authenticatable::expand)
}

#[proc_macro_derive(MustVerifyEmail, attributes(auth))]
pub fn must_verify_email(input: TokenStream) -> TokenStream {
    expand(input, authenticatable::expand_must_verify_email)
}

#[proc_macro_attribute]
pub fn auth_page(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::auth::page]` goes on the async handler of the page",
        auth_page::expand,
    )
}

#[proc_macro_attribute]
pub fn security(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(args, input, security::PLACEMENT, security::expand)
}

#[proc_macro_attribute]
pub fn input(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::input]` goes on a struct with named fields",
        input::expand,
    )
}

#[proc_macro_attribute]
pub fn query(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::query]` goes on a struct with named fields",
        query::expand,
    )
}

#[proc_macro]
pub fn resource(input: TokenStream) -> TokenStream {
    expand(input, resource::expand)
}

#[proc_macro_attribute]
pub fn api_resource(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::resource]` goes on a struct with named fields",
        api_resource::expand,
    )
}

#[proc_macro_attribute]
pub fn debug_handler(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[debug_handler]` goes on a handler function",
        |NoArguments, function| debug_handler::expand(function),
    )
}

#[proc_macro_attribute]
pub fn middleware(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[middleware]` goes on an async function",
        |NoArguments, function| middleware::expand(function),
    )
}

#[proc_macro_attribute]
pub fn policy(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[policy]` goes on the impl of a policy struct, as in `#[policy] impl PostPolicy { .. }`",
        |NoArguments, implementation| policy::expand(implementation),
    )
}
