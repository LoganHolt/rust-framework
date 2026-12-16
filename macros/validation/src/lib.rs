//! Laravel for Rust's validation and API schema derives. Use them through the `laravel` crate.

mod schema;
mod validation;

use laravel_rust_macro_support::{self as syntax, expand};
use proc_macro::TokenStream;

#[proc_macro_derive(
    ApiSchema,
    attributes(serde, validate, __laravel_query, __laravel_default, __laravel_include)
)]
pub fn api_schema(input: TokenStream) -> TokenStream {
    expand(input, schema::expand)
}

#[proc_macro_derive(Validate, attributes(validate, transform, serde))]
pub fn validate(input: TokenStream) -> TokenStream {
    expand(input, validation::expand)
}

#[proc_macro_derive(QueryInput, attributes(validate, transform, serde))]
pub fn query_input(input: TokenStream) -> TokenStream {
    expand(input, validation::expand_query)
}
