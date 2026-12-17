//! `#[laravel::resource]`: a response struct and, optionally, a model projection.

use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::{Attribute, Expr, Field, Fields, ItemStruct, LitInt, Meta, MetaNameValue, Path, parse_quote};

use crate::syntax::names::{Names, rename};
use crate::syntax::{option_inner, type_argument};

pub(crate) struct Resource {
    model: Option<Path>,
}

impl Parse for Resource {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self { model: None });
        }
        match input.parse::<Meta>()? {
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(model),
                ..
            }) if path.is_ident("model") && input.is_empty() => Ok(Self {
                model: Some(model.path),
            }),
            option => Err(syn::Error::new_spanned(
                option,
                "expected `#[laravel::resource(model = Project)]`",
            )),
        }
    }
}

pub(crate) fn expand(resource: Resource, mut item: ItemStruct) -> syn::Result<TokenStream> {
    let Fields::Named(fields) = &mut item.fields else {
        return Err(syn::Error::new_spanned(&item.ident, "`resource` requires named fields"));
    };
    let name = &item.ident;
    let mut projection = Projection::default();
    let container = Names::output(&item.attrs)?;

    for field in &mut fields.named {
        let options = Options::take(field)?;
        let Some(model) = &resource.model else {
            if options.include.is_some() || options.filterable || options.sortable || options.from.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "model resource fields require `#[laravel::resource(model = Model)]`",
                ));
            }
            continue;
        };
        projection.field(model, field, options, &container)?;
    }

    let implementation = if let Some(model) = resource.model {
        if !item.generics.params.is_empty() {
            return Err(syn::Error::new_spanned(
                item.generics,
                "a model resource can't have generic parameters",
            ));
        }
        projection.implement(name, &model)
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        #[derive(::laravel::validation::__private::serde::Serialize, ::laravel::ApiSchema)]
        #[serde(crate = "::laravel::validation::__private::serde")]
        #item
        #implementation
    })
}

#[derive(Default)]
struct Options {
    filterable: bool,
    sortable: bool,
    include: Option<Attribute>,
    from: Option<Expr>,
}

impl Options {
    fn take(field: &mut Field) -> syn::Result<Self> {
        let mut options = Self::default();
        let mut from_attr = None;
        for attr in std::mem::take(&mut field.attrs) {
            if attr.path().is_ident("include") {
                if options.include.is_some() {
                    return Err(syn::Error::new_spanned(attr, "duplicate `#[include]`"));
                }
                options.include = Some(attr);
            } else if attr.path().is_ident("from") {
                if options.from.is_some() {
                    return Err(syn::Error::new_spanned(attr, "duplicate `#[from]`"));
                }
                options.from = Some(attr.parse_args::<Expr>()?);
                from_attr = Some(attr);
            } else if attr.path().is_ident("filterable") || attr.path().is_ident("sortable") {
                attr.meta.require_path_only()?;
                options.filterable |= attr.path().is_ident("filterable");
                options.sortable |= attr.path().is_ident("sortable");
            } else {
                field.attrs.push(attr);
            }
        }
        if let Some(attr) = from_attr
            && (options.filterable || options.sortable || options.include.is_some())
        {
            return Err(syn::Error::new_spanned(
                attr,
                "computed fields can't be filtered, sorted, or included",
            ));
        }
        if let Some(include) = &options.include
            && (options.filterable || options.sortable)
        {
            return Err(syn::Error::new_spanned(
                include,
                "only columns can be filtered or sorted",
            ));
        }

        Ok(options)
    }
}

#[derive(Default)]
struct Projection {
    names: HashSet<String>,
    computed: Vec<TokenStream>,
    fields: Vec<TokenStream>,
    filters: Vec<(String, TokenStream)>,
    sorts: Vec<(String, TokenStream)>,
    includes: Vec<(TokenStream, TokenStream)>,
}

impl Projection {
    fn field(&mut self, model: &Path, field: &mut Field, options: Options, container: &Names) -> syn::Result<()> {
        let ident = field.ident.as_ref().expect("named field");
        let ty = &field.ty;
        let names = Names::output(&field.attrs)?;
        let original = ident.unraw().to_string();
        let name = names
            .rename
            .unwrap_or(rename(&original, container.rename_all.as_ref())?);
        if !names.skip && !self.names.insert(name.clone()) {
            return Err(syn::Error::new_spanned(
                ident,
                format!("duplicate resource field `{name}`"),
            ));
        }

        if let Some(compute) = options.from {
            self.computed.push(quote! {
                let #ident: #ty = ::laravel::api::__private::__compute(&__laravel_model, #compute);
            });
            self.fields.push(quote!(#ident));
            return Ok(());
        }

        if options.include.is_none() {
            self.fields.push(quote!(#ident: __laravel_model.#ident));
            if !options.filterable && !options.sortable {
                return Ok(());
            }
        }

        if names.skip || name.is_empty() || name.starts_with('-') || name.contains(['.', ',', '[', ']']) {
            return Err(syn::Error::new_spanned(
                ident,
                "a query field needs a public, direct field name",
            ));
        }

        if options.filterable {
            let condition = quote!(#model::#ident.eq(value.deserialize::<#ty>().ok()?));
            self.filters.push((name.clone(), condition));
        }
        if options.sortable {
            self.sorts.push((name.clone(), quote!(#model::#ident)));
        }
        if let Some(attr) = options.include {
            self.include(model, field, &attr, &name)?;
        }

        Ok(())
    }

    fn include(&mut self, model: &Path, field: &mut Field, attr: &Attribute, name: &str) -> syn::Result<()> {
        let ident = field.ident.as_ref().expect("named field");
        let ty = &field.ty;
        let collection = type_argument(ty, "Vec");
        let limit = include_limit(attr, collection.is_some())?;
        let (rows, exceeded_limit, project) = if let Some(inner) = collection {
            field.attrs.push(parse_quote!(#[__laravel_include(#limit)]));
            let project = quote! {
                __laravel_model.#ident.iter().map(|row| {
                    let related: &<#inner as ::laravel::api::Resource>::Model = row;
                    <#inner>::from(related.clone())
                }).collect()
            };
            let max_rows = u64::from(limit) + 1;
            (
                quote!(::core::option::Option::Some(#max_rows)),
                quote!(|parent| (parent.#ident.len() > #limit as usize).then_some(#limit)),
                project,
            )
        } else {
            field.attrs.push(parse_quote!(#[__laravel_include]));
            let project = if let Some(inner) = option_inner(ty) {
                quote!(__laravel_model.#ident.as_ref().map(|row| <#inner>::from(row.clone())))
            } else {
                quote!(<#ty>::from((*__laravel_model.#ident).clone()))
            };
            (
                quote!(::core::option::Option::None),
                quote!(|_| ::core::option::Option::None),
                project,
            )
        };

        let vis = &field.vis;
        self.includes.push((
            quote!(Self::#ident),
            quote! {
                #[doc = "The relationship accepted by `ApiQuery::includes` and `ApiIncludes::includes`."]
                #[expect(non_upper_case_globals, reason = "the constant matches the relationship field")]
                #vis const #ident: &'static ::laravel::api::Include<Self> = &::laravel::api::Include::<Self>::__new(
                    #name,
                    |base, condition| ::laravel::api::__private::__with_bounded(base, #model::#ident, condition, #rows),
                    #exceeded_limit,
                );
            },
        ));
        self.fields
            .push(quote!(#ident: __laravel_requested(#name).then(|| #project)));
        field.ty = parse_quote!(::core::option::Option<#ty>);
        field
            .attrs
            .push(parse_quote!(#[serde(skip_serializing_if = "::core::option::Option::is_none")]));

        Ok(())
    }

    fn implement(self, name: &syn::Ident, model: &Path) -> TokenStream {
        let computed = self.computed;
        let fields = self.fields;
        let (filters, conditions): (Vec<_>, Vec<_>) = self.filters.into_iter().unzip();
        let (sorts, columns): (Vec<_>, Vec<_>) = self.sorts.into_iter().unzip();
        let (includes, declarations): (Vec<_>, Vec<_>) = self.includes.into_iter().unzip();

        quote! {
            impl #name {
                #(#declarations)*
            }

            impl ::core::convert::From<#model> for #name {
                fn from(model: #model) -> Self {
                    <Self as ::laravel::api::Resource>::__project(model, |_| false)
                }
            }

            impl ::laravel::api::Resource for #name {
                type Model = #model;

                const FILTERS: &'static [&'static str] = &[#(#filters),*];
                const SORTS: &'static [&'static str] = &[#(#sorts),*];
                const INCLUDES: &'static [&'static str] = &[#(#includes.name()),*];
                const __RELATIONS: &'static [&'static ::laravel::api::Include<Self>] = &[#(#includes),*];

                fn __filter(name: &str, value: ::laravel::validation::InputValue) -> Option<::laravel::db::Condition> {
                    match name {
                        #(#filters => Some(#conditions),)*
                        _ => None,
                    }
                }

                fn __sort(name: &str, descending: bool) -> Option<::laravel::db::Order> {
                    match name {
                        #(#sorts => Some(if descending { #columns.desc() } else { #columns.asc() }),)*
                        _ => None,
                    }
                }

                fn __project(__laravel_model: #model, __laravel_requested: impl Fn(&str) -> bool) -> Self {
                    #(#computed)*
                    Self { #(#fields),* }
                }
            }
        }
    }
}

fn include_limit(attr: &Attribute, collection: bool) -> syn::Result<u32> {
    if let Meta::Path(_) = attr.meta {
        return Ok(100);
    }
    let mut limit = None;
    attr.parse_nested_meta(|meta| {
        if !collection || !meta.path.is_ident("limit") || limit.is_some() {
            return Err(meta.error("only a collection accepts `#[include(limit = 10)]`"));
        }
        let value = meta.value()?.parse::<LitInt>()?;
        let count = value.base10_parse::<u32>()?;
        if count == 0 {
            return Err(syn::Error::new_spanned(value, "the collection limit must be positive"));
        }
        limit = Some(count);
        Ok(())
    })?;

    limit.ok_or_else(|| syn::Error::new_spanned(attr, "expected `#[include]` or `#[include(limit = 10)]`"))
}
