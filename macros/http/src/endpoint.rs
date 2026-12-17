use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Expr, FnArg, Ident, ItemFn, LitInt, LitStr, ReturnType, Token, Type, parenthesized};

use crate::syntax;

#[derive(Default)]
pub(crate) struct Endpoint {
    id: Option<LitStr>,
    tag: Option<LitStr>,
    example: Option<Expr>,
    responses: Vec<Response>,
}

struct Response {
    status: u16,
    body: Option<Type>,
    description: LitStr,
}

impl Parse for Endpoint {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut endpoint = Self::default();

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            match key.to_string().as_str() {
                "id" if endpoint.id.is_none() => endpoint.id = Some(value(input)?),
                "tag" if endpoint.tag.is_none() => endpoint.tag = Some(value(input)?),
                "example" if endpoint.example.is_none() => endpoint.example = Some(value(input)?),
                "response" => {
                    let args;
                    parenthesized!(args in input);
                    let response: Response = args.parse()?;
                    if endpoint.responses.iter().any(|r| r.status == response.status) {
                        return Err(syn::Error::new(key.span(), "describe each response status only once"));
                    }
                    endpoint.responses.push(response);
                }
                _ => {
                    return Err(syn::Error::new(
                        key.span(),
                        "expected `id`, `tag`, `example`, or `response(...)`",
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        Ok(endpoint)
    }
}

fn value<T: Parse>(input: ParseStream<'_>) -> syn::Result<T> {
    input.parse::<Token![=]>()?;
    input.parse()
}

impl Parse for Response {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let code: LitInt = input.parse()?;
        let status = code.base10_parse()?;
        if !(100..600).contains(&status) {
            return Err(syn::Error::new(
                code.span(),
                "expected an HTTP status between 100 and 599",
            ));
        }
        input.parse::<Token![,]>()?;

        let body = if input.peek(LitStr) {
            None
        } else {
            let ty = input.parse()?;
            input.parse::<Token![,]>()?;
            Some(ty)
        };

        Ok(Self {
            status,
            body,
            description: input.parse()?,
        })
    }
}

pub(crate) fn expand(endpoint: Endpoint, function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    syntax::require_async(
        signature,
        "`endpoint` requires an async handler without generic parameters",
    )?;
    let name = &signature.ident;
    let docs = function
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .filter_map(|a| a.meta.require_name_value().ok().map(|m| &m.value));
    let inputs = signature.inputs.iter().filter_map(|argument| match argument {
        FnArg::Typed(arg) => Some(&arg.ty),
        FnArg::Receiver(_) => None,
    });
    let Endpoint {
        id,
        tag,
        example,
        responses,
    } = endpoint;
    let id = id.map(|id| quote!(op.id(#id);));
    let tag = tag.map(|tag| quote!(op.tag(#tag);));
    let example = example.map(|example| quote!(op.example(#example)?;));
    let output = match &signature.output {
        _ if responses.iter().any(|r| (200..300).contains(&r.status)) => None,
        ReturnType::Type(_, ty) => Some(quote!(op.output::<#ty>()?;)),
        ReturnType::Default => Some(quote!(op.output::<()>()?;)),
    };
    let responses = responses.iter().map(
        |Response {
             status,
             body,
             description,
         }| match body {
            Some(ty) => quote!(op.json::<#ty>(#status, #description)?;),
            None => quote!(op.status(#status, #description);),
        },
    );

    Ok(quote! {
        #function
        ::laravel::__inventory::submit! {
            ::laravel::api::__private::__Endpoint {
                handler: || ::laravel::api::__private::__handler(#name),
                docs: &[#(#docs),*],
                describe: |op| {
                    #id
                    #tag
                    #(op.argument::<#inputs, _>()?;)*
                    #example
                    #output
                    #(#responses)*
                    ::core::result::Result::Ok(())
                },
            }
        }
    })
}
