//! The names and visibility of Serde fields and variants in each direction.

use syn::{Attribute, Expr, LitStr, Token};

#[derive(Default)]
pub struct Names {
    pub rename: Option<String>,
    pub rename_all: Option<LitStr>,
    pub aliases: Vec<String>,
    pub skip: bool,
    pub skip_if: Option<String>,
    pub deny_unknown_fields: bool,
    pub custom: Option<syn::Path>,
}

impl Names {
    pub fn input(attrs: &[Attribute]) -> syn::Result<Self> {
        parse(
            attrs,
            "deserialize",
            "skip_deserializing",
            &["deserialize_with", "from", "try_from"],
        )
    }

    pub fn output(attrs: &[Attribute]) -> syn::Result<Self> {
        parse(attrs, "serialize", "skip_serializing", &["serialize_with", "into"])
    }
}

fn parse(attrs: &[Attribute], direction: &str, skip: &str, conversions: &[&str]) -> syn::Result<Names> {
    let mut names = Names::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") || meta.path.is_ident("rename_all") {
                let mut value = None;
                if meta.input.peek(Token![=]) {
                    value = Some(meta.value()?.parse::<LitStr>()?);
                } else {
                    meta.parse_nested_meta(|meta| {
                        let text = meta.value()?.parse::<LitStr>()?;
                        if meta.path.is_ident(direction) {
                            value = Some(text);
                        }
                        Ok(())
                    })?;
                }
                if let Some(value) = value {
                    if meta.path.is_ident("rename") {
                        names.rename = Some(value.value());
                    } else {
                        names.rename_all = Some(value);
                    }
                }
            } else if direction == "deserialize" && meta.path.is_ident("alias") {
                names.aliases.push(meta.value()?.parse::<LitStr>()?.value());
            } else if meta.path.is_ident("skip") || meta.path.is_ident(skip) {
                names.skip = true;
            } else if direction == "serialize" && meta.path.is_ident("skip_serializing_if") {
                names.skip_if = Some(meta.value()?.parse::<LitStr>()?.value());
            } else if meta.path.is_ident("deny_unknown_fields") {
                names.deny_unknown_fields = true;
            } else if meta.input.peek(Token![=]) {
                let _: Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|meta| {
                    let _: Expr = meta.value()?.parse()?;
                    Ok(())
                })?;
            }
            if ["flatten", "with", "transparent", "tag", "untagged", "other"]
                .iter()
                .chain(conversions)
                .any(|name| meta.path.is_ident(name))
            {
                names.custom = Some(meta.path);
            }
            Ok(())
        })?;
    }
    Ok(names)
}

pub fn rename(name: &str, case: Option<&LitStr>) -> syn::Result<String> {
    let Some(case) = case else {
        return Ok(name.to_owned());
    };
    let pascal = || {
        name.split('_')
            .map(|part| {
                let mut chars = part.chars();
                chars
                    .next()
                    .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                    .unwrap_or_default()
            })
            .collect::<String>()
    };
    Ok(match case.value().as_str() {
        "snake_case" | "lowercase" => name.to_owned(),
        "UPPERCASE" | "SCREAMING_SNAKE_CASE" => name.to_ascii_uppercase(),
        "PascalCase" => pascal(),
        "camelCase" => {
            let value = pascal();
            let mut chars = value.chars();
            chars
                .next()
                .map(|first| first.to_ascii_lowercase().to_string() + chars.as_str())
                .unwrap_or_default()
        }
        "kebab-case" => name.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => name.to_ascii_uppercase().replace('_', "-"),
        _ => {
            return Err(syn::Error::new(case.span(), "unsupported serde rename_all convention"));
        }
    })
}
