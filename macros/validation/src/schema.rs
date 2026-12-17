//! Describes the JSON a request accepts or a response sends, without constructing either value.

mod constraints;

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Attribute, Data, DeriveInput, Expr, Fields, Lit, Meta, Type};

use crate::syntax::names::{Names, rename};
use crate::syntax::{option_inner, serde_default, sometimes_inner};
use constraints::Constraints;

pub(crate) fn expand(mut input: DeriveInput) -> syn::Result<TokenStream> {
    let name = &input.ident;
    let component = name.unraw().to_string();
    let deserialize = Direction::Input.shape(&input)?;
    let serialize = Direction::Output.shape(&input)?;

    for parameter in input.generics.type_params_mut() {
        parameter.bounds.push(syn::parse_quote!(::laravel::ApiSchema));
    }
    let (implementation, types, constraints) = input.generics.split_for_impl();
    Ok(quote! {
        impl #implementation ::laravel::ApiSchema for #name #types #constraints {
            fn schema(
                __schemas: &mut ::laravel::api::Schemas,
                __contract: ::laravel::api::Contract,
            ) -> ::laravel::Result<::laravel::api::__private::Value> {
                use ::laravel::api::__private as __api;
                __api::define::<Self>(__schemas, #component, __contract, |__schemas, __expanded| {
                    match __contract {
                        ::laravel::api::Contract::Input => { #deserialize }
                        ::laravel::api::Contract::Output => { #serialize }
                    }
                })
            }
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Input,
    Output,
}

impl Direction {
    fn names(self, attrs: &[Attribute]) -> syn::Result<Names> {
        match self {
            Self::Input => Names::input(attrs),
            Self::Output => Names::output(attrs),
        }
    }

    fn shape(self, input: &DeriveInput) -> syn::Result<TokenStream> {
        let container = self.names(&input.attrs)?;
        let name = input.ident.unraw().to_string();
        let transparent = container
            .custom
            .as_ref()
            .is_some_and(|path| path.is_ident("transparent"));
        if let Some(path) = &container.custom
            && !transparent
        {
            return Ok(unsupported(&name, path));
        }

        let shape = match &input.data {
            Data::Struct(data)
                if data.fields.len() == 1 && (transparent || matches!(data.fields, Fields::Unnamed(_))) =>
            {
                let field = data.fields.iter().next().expect("one field");
                let attrs = self.names(&field.attrs)?;
                if let Some(path) = &attrs.custom {
                    return Ok(unsupported(&name, path));
                }
                describe(&field.ty, &name)
            }
            Data::Struct(syn::DataStruct {
                fields: Fields::Named(fields),
                ..
            }) if !transparent => return self.object(input, fields, &container),
            Data::Enum(data) => return self.enumeration(input, data, &container),
            _ => {
                return Err(syn::Error::new_spanned(
                    &input.ident,
                    "derive `ApiSchema` on a named struct, newtype, or fieldless enum, or implement `laravel::ApiSchema` directly",
                ));
            }
        };
        Ok(described(shape, &input.attrs))
    }

    fn object(self, input: &DeriveInput, fields: &syn::FieldsNamed, container: &Names) -> syn::Result<TokenStream> {
        let name = &input.ident;
        let query = input.attrs.iter().any(|a| a.path().is_ident("__laravel_query"));
        let defaults = serde_default(&input.attrs);
        let mut properties = Vec::new();
        let mut required = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for field in &fields.named {
            let attrs = self.names(&field.attrs)?;
            if attrs.skip {
                continue;
            }
            let ident = field.ident.as_ref().expect("named field").unraw().to_string();
            let context = format!("`{name}.{ident}`");
            if let Some(path) = &attrs.custom {
                return Ok(unsupported(&context, path));
            }
            let key = attrs.rename.unwrap_or(rename(&ident, container.rename_all.as_ref())?);
            if !seen.insert(key.clone()) {
                let error = format!(
                    "duplicate API field `{name}.{key}`; rename one of the fields with `#[serde(rename = ...)]`"
                );
                return Ok(quote!(::core::result::Result::Err(::laravel::Error::msg(#error))));
            }
            let (mandatory, schema) = match self {
                Self::Input => input_field(field, &context, defaults, query),
                Self::Output => output_field(field, &context, attrs.skip_if.as_deref()),
            };
            if mandatory {
                required.push(key.clone());
            }
            let include = field.attrs.iter().find(|a| a.path().is_ident("__laravel_include"));
            let limit = match include {
                Some(attr) if matches!(attr.meta, Meta::List(_)) => {
                    let count = attr.parse_args::<syn::LitInt>()?;
                    Some(quote!(__schema["maxItems"] = __api::json!(#count);))
                }
                _ => None,
            };
            let docs = description(&field.attrs);
            let property = quote!({
                let mut __schema = #schema;
                #limit
                #docs
                __object["properties"][#key] = __schema;
            });
            properties.push(if include.is_some() {
                quote!(if __expanded #property)
            } else {
                property
            });
        }
        let deny = (self == Self::Input && container.deny_unknown_fields)
            .then(|| quote!(__object["additionalProperties"] = __api::json!(false);));
        let shape = quote!({
            let mut __object = __api::json!({"type": "object", "properties": {}, "required": [#(#required),*]});
            #(#properties)*
            #deny
            __object
        });
        Ok(described(shape, &input.attrs))
    }

    fn enumeration(self, input: &DeriveInput, data: &syn::DataEnum, container: &Names) -> syn::Result<TokenStream> {
        let name = input.ident.unraw().to_string();
        let mut values = Vec::new();
        for variant in &data.variants {
            let attrs = self.names(&variant.attrs)?;
            if attrs.skip {
                continue;
            }
            if let Some(path) = &attrs.custom {
                return Ok(unsupported(&name, path));
            }
            if !matches!(variant.fields, Fields::Unit) {
                return Err(syn::Error::new_spanned(
                    variant,
                    "`ApiSchema` requires fieldless variants; implement `laravel::ApiSchema` for enums with data",
                ));
            }
            let ident = variant.ident.unraw().to_string();
            values.push(
                attrs
                    .rename
                    .unwrap_or(variant_name(&ident, container.rename_all.as_ref())?),
            );
            values.extend(attrs.aliases);
        }
        let shape = quote!(__api::json!({"type": "string", "enum": [#(#values),*]}));
        Ok(described(shape, &input.attrs))
    }
}

fn described(shape: TokenStream, attrs: &[Attribute]) -> TokenStream {
    let docs = description(attrs);
    quote! {
        let mut __schema = #shape;
        #docs
        ::core::result::Result::Ok(__schema)
    }
}

fn input_field(field: &syn::Field, context: &str, defaults: bool, query: bool) -> (bool, TokenStream) {
    let rules = Constraints::read(&field.attrs);
    let sometimes = sometimes_inner(&field.ty);
    let ty = sometimes.unwrap_or(&field.ty);
    let option = option_inner(ty);
    let fallback = defaults || serde_default(&field.attrs) || option.is_some();
    let required = sometimes.is_none() && (!fallback || (!query && rules.required));

    let ty = option.unwrap_or(ty);
    let schema = describe(ty, context);
    let constraints = rules.tokens(ty);
    let nullable = (option.is_some() && !rules.non_null).then(|| {
        quote! {
            let mut __schema = __api::json!({"anyOf": [__schema, {"type": "null"}]});
        }
    });
    let default = rules
        .default
        .map(|value| quote!(__schema["default"] = __api::json!(#value);));
    (
        required,
        quote!({
            let mut __schema = #schema;
            #constraints
            #nullable
            #default
            __schema
        }),
    )
}

fn output_field(field: &syn::Field, context: &str, skip_if: Option<&str>) -> (bool, TokenStream) {
    let ty = &field.ty;
    let ty = match skip_if {
        Some(path) if path == "Option::is_none" || path.ends_with("::Option::is_none") => {
            option_inner(ty).unwrap_or(ty)
        }
        _ => ty,
    };
    (skip_if.is_none(), describe(ty, context))
}

fn describe(ty: &Type, context: &str) -> TokenStream {
    quote!({
        use __api::UnknownField as _;
        (&__api::Field::<#ty>::NEW).describe(__schemas, __contract)
            .map_err(|error| error.context(#context))?
    })
}

fn unsupported(name: &str, path: &syn::Path) -> TokenStream {
    let error = format!(
        "can't infer the API schema for {name} with `#[serde({})]`; implement `laravel::ApiSchema` for the wire type",
        quote!(#path)
    );
    quote!(::core::result::Result::Err(::laravel::Error::msg(#error)))
}

fn description(attrs: &[Attribute]) -> Option<TokenStream> {
    let lines: Vec<_> = attrs
        .iter()
        .filter_map(|attr| {
            if attr.path().is_ident("doc")
                && let Meta::NameValue(meta) = &attr.meta
                && let Expr::Lit(lit) = &meta.value
                && let Lit::Str(text) = &lit.lit
            {
                let text = text.value();
                return Some(text.strip_prefix(' ').unwrap_or(&text).to_owned());
            }
            None
        })
        .collect();
    let joined = lines.join("\n");
    let text = joined.trim();
    (!text.is_empty()).then(|| quote!(__schema["description"] = __api::json!(#text);))
}

fn variant_name(name: &str, case: Option<&syn::LitStr>) -> syn::Result<String> {
    let Some(case) = case else { return Ok(name.to_owned()) };
    Ok(match case.value().as_str() {
        "lowercase" => name.to_ascii_lowercase(),
        "UPPERCASE" => name.to_ascii_uppercase(),
        "PascalCase" => name.to_owned(),
        "camelCase" => {
            let mut chars = name.chars();
            chars
                .next()
                .expect("variant identifier")
                .to_ascii_lowercase()
                .to_string()
                + chars.as_str()
        }
        _ => {
            let mut snake = String::new();
            for (i, ch) in name.char_indices() {
                if i > 0 && ch.is_uppercase() {
                    snake.push('_');
                }
                snake.push(ch.to_ascii_lowercase());
            }
            rename(&snake, Some(case))?
        }
    })
}
