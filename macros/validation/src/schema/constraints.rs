//! Only literal values cross into the schema. In particular, never emit a rule constructor,
//! a choice expression, or a call to a user's default function.

use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Lit, Token, Type};

use crate::validation::collection_item;

#[derive(Default)]
pub(super) struct Constraints {
    pub(super) required: bool,
    pub(super) non_null: bool,
    pub(super) default: Option<TokenStream>,
    keywords: Vec<(&'static str, TokenStream)>,
    items: Option<Box<Self>>,
}

impl Constraints {
    pub(super) fn read(attrs: &[Attribute]) -> Self {
        let mut constraints = Self::default();
        for attr in attrs {
            if attr.path().is_ident("__laravel_default") {
                constraints.default = attr.parse_args::<Expr>().ok().as_ref().and_then(literal);
            } else if attr.path().is_ident("validate")
                && let Ok(rules) = attr.parse_args_with(Punctuated::<Expr, Token![,]>::parse_terminated)
            {
                for rule in &rules {
                    constraints.rule(rule);
                }
            }
        }
        constraints
    }

    fn rule(&mut self, expr: &Expr) {
        let (name, args) = match expr {
            Expr::MethodCall(call) => return self.rule(&call.receiver),
            Expr::Path(path) => (path, Vec::new()),
            Expr::Call(call) => {
                let Expr::Path(path) = &*call.func else { return };
                (path, call.args.iter().collect())
            }
            _ => return,
        };
        let Some(ident) = name.path.get_ident() else { return };
        let name = ident.to_string();
        match (name.as_str(), args.as_slice()) {
            ("required" | "accepted" | "declined", []) => {
                self.required = true;
                self.non_null = true;
            }
            ("present", []) => self.required = true,
            ("filled", []) => self.non_null = true,
            ("distinct", []) => self.keywords.push(("uniqueItems", quote!(true))),
            ("email" | "date" | "ipv4" | "ipv6" | "uuid", _) => self.keywords.push(("format", quote!(#name))),
            ("datetime", _) => self.keywords.push(("format", quote!("date-time"))),
            ("url", _) => self.keywords.push(("format", quote!("uri"))),
            ("between", [min, max]) => {
                self.keyword("minimum", min);
                self.keyword("maximum", max);
            }
            ("each", _) => {
                let items = self.items.get_or_insert_with(Default::default);
                for rule in args {
                    items.rule(rule);
                }
            }
            (_, [value]) => {
                let keyword = match name.as_str() {
                    "min_length" => "minLength",
                    "max_length" => "maxLength",
                    "min_items" => "minItems",
                    "max_items" => "maxItems",
                    "min_value" => "minimum",
                    "max_value" => "maximum",
                    "multiple_of" => "multipleOf",
                    "one_of" => "enum",
                    "regex" => "pattern",
                    _ => return,
                };
                self.keyword(keyword, value);
            }
            _ => {}
        }
    }

    fn keyword(&mut self, key: &'static str, value: &Expr) {
        if let Some(value) = literal(value) {
            self.keywords.push((key, value));
        }
    }

    pub(super) fn tokens(&self, ty: &Type) -> TokenStream {
        let collection = collection_item(ty);
        let mut tokens = TokenStream::new();
        if self.non_null {
            tokens.extend(quote! {
                match __schema["type"].as_str() {
                    Some("string") => __schema["minLength"] = __api::json!(1),
                    Some("array") => __schema["minItems"] = __api::json!(1),
                    Some("object") if __schema.get("additionalProperties").is_some() => {
                        __schema["minProperties"] = __api::json!(1);
                    }
                    _ => {}
                }
            });
        }
        for (key, value) in &self.keywords {
            let key = match (*key, collection) {
                ("minItems", Some((true, _))) => "minProperties",
                ("maxItems", Some((true, _))) => "maxProperties",
                ("uniqueItems", Some((true, _))) => continue,
                _ => *key,
            };
            tokens.extend(quote!(__schema[#key] = __api::json!(#value);));
        }
        if let Some(items) = &self.items
            && let Some((map, item)) = collection
        {
            let key = if map { "additionalProperties" } else { "items" };
            let constraints = items.tokens(item);
            tokens.extend(quote!({
                let __schema = &mut __schema[#key];
                #constraints
            }));
        }
        tokens
    }
}

fn literal(expr: &Expr) -> Option<TokenStream> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Int(number) => number.base10_parse::<u64>().ok().map(|n| quote!(#n)),
            Lit::Float(number) => number
                .base10_parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| quote!(#n)),
            value @ (Lit::Str(_) | Lit::Bool(_) | Lit::Char(_)) => Some(quote!(#value)),
            _ => None,
        },
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
            let Expr::Lit(lit) = &*unary.expr else { return None };
            match &lit.lit {
                Lit::Int(number) => format!("-{}", number.base10_digits())
                    .parse::<i64>()
                    .ok()
                    .map(|n| quote!(#n)),
                Lit::Float(_) => literal(&unary.expr).map(|value| quote!(-#value)),
                _ => None,
            }
        }
        Expr::Array(array) => {
            let values = array.elems.iter().map(literal).collect::<Option<Vec<_>>>()?;
            Some(quote!([#(#values),*]))
        }
        _ => None,
    }
}
