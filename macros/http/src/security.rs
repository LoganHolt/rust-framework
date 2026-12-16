use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Ident, ItemImpl, LitStr, Token};

pub(crate) const PLACEMENT: &str = "`#[laravel::security]` goes on an `impl RequestGuard for ...` block";

pub(crate) struct Security {
    name: LitStr,
    header: Option<LitStr>,
}

impl Parse for Security {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let scheme: Ident = input.parse()?;
        let default_name = match scheme.to_string().as_str() {
            "bearer" => "bearer",
            "api_key" => "apiKey",
            _ => return Err(syn::Error::new(scheme.span(), "use `bearer` or `api_key`")),
        };

        let mut name = None;
        let mut header = None;
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let key: Ident = input.parse()?;
            let slot = match key.to_string().as_str() {
                "name" => &mut name,
                "header" if scheme == "api_key" => &mut header,
                "header" => return Err(syn::Error::new(key.span(), "only `api_key` takes a `header`")),
                _ => return Err(syn::Error::new(key.span(), "expected `name` or `header`")),
            };
            if slot.is_some() {
                return Err(syn::Error::new(key.span(), format!("duplicate `{key}`")));
            }
            input.parse::<Token![=]>()?;
            *slot = Some(input.parse::<LitStr>()?);
        }

        let name = name.unwrap_or_else(|| LitStr::new(default_name, scheme.span()));
        if !valid_token(&name.value(), b".-_") {
            return Err(syn::Error::new(
                name.span(),
                "use a nonempty scheme name with only letters, digits, `.`, `-`, or `_`",
            ));
        }
        if let Some(header) = &header {
            if !valid_token(&header.value(), b"!#$%&'*+-.^_`|~") {
                return Err(syn::Error::new(
                    header.span(),
                    "use an HTTP header name, such as `X-API-Key`",
                ));
            }
        } else if scheme == "api_key" {
            return Err(syn::Error::new(
                scheme.span(),
                "`api_key` requires `header = \"X-API-Key\"` or another header name",
            ));
        }

        Ok(Self { name, header })
    }
}

fn valid_token(value: &str, punctuation: &[u8]) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || punctuation.contains(&byte))
}

pub(crate) fn expand(security: Security, mut implementation: ItemImpl) -> syn::Result<TokenStream> {
    if implementation.trait_.is_none() {
        return Err(syn::Error::new_spanned(&implementation.self_ty, PLACEMENT));
    }

    let name = security.name;
    let scheme = match security.header {
        Some(header) => quote!(ApiKey { name: #name, header: #header }),
        None => quote!(Bearer { name: #name }),
    };
    implementation.items.push(syn::parse_quote! {
        const __SECURITY: ::core::option::Option<::laravel::auth::__private::SecurityScheme> =
            ::core::option::Option::Some(::laravel::auth::__private::SecurityScheme::#scheme);
    });
    Ok(quote!(#implementation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_credential_descriptions() {
        for (args, message) in [
            ("cookie", "use `bearer` or `api_key`"),
            ("api_key", "requires `header"),
            (r#"bearer, header = "Token""#, "only `api_key`"),
            (r#"api_key, header = "X Key""#, "HTTP header name"),
            (r#"bearer, name = """#, "scheme name"),
            (r#"bearer, name = "a/b""#, "scheme name"),
            (r#"bearer, name = "one", name = "two""#, "duplicate `name`"),
        ] {
            let Err(error) = syn::parse_str::<Security>(args) else {
                panic!("accepted invalid security arguments: {args}");
            };
            assert!(error.to_string().contains(message), "{args}: {error}");
        }
    }
}
