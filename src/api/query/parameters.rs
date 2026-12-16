use std::collections::BTreeSet;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use percent_encoding::percent_decode_str;

use super::{ApiQuery, Requested, Resource};

impl<S: Send + Sync, R: Resource> FromRequestParts<S> for ApiQuery<R> {
    type Rejection = crate::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> crate::Result<Self> {
        Self::parse(parts.uri.query().unwrap_or_default()).ok_or_else(|| crate::abort(400))
    }
}

impl<R: Resource> ApiQuery<R> {
    fn parse(raw: &str) -> Option<Self> {
        let mut query = Self {
            filters: Vec::new(),
            sort: None,
            includes: Vec::new(),
        };
        let mut seen = BTreeSet::new();

        for pair in raw.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=')?;
            let key = decode(key)?;
            let value = decode(value)?;
            if value.is_empty() || !seen.insert(key.clone()) {
                return None;
            }

            match key.as_str() {
                "page" => {
                    if !value.bytes().all(|byte| byte.is_ascii_digit()) || value.parse::<u32>().ok()? == 0 {
                        return None;
                    }
                }
                "sort" => {
                    let name = value.strip_prefix('-');
                    query.sort = Some(R::__sort(name.unwrap_or(&value), name.is_some())?);
                }
                "include" => {
                    for name in value.split(',') {
                        let &relation = R::__RELATIONS.iter().find(|relation| relation.name == name)?;
                        if query.includes(relation) {
                            return None;
                        }
                        query.includes.push(Requested {
                            relation,
                            condition: None,
                        });
                    }
                }
                key => {
                    let field = key.strip_prefix("filter[")?.strip_suffix(']')?;
                    query.filters.push(R::__filter(field, value.into())?);
                }
            }
        }

        Some(query)
    }
}

// Form decoders normally replace invalid UTF-8 or keep bad escapes as literal filter text...
fn decode(value: &str) -> Option<String> {
    for (position, _) in value.match_indices('%') {
        if !value
            .as_bytes()
            .get(position + 1..position + 3)?
            .iter()
            .all(u8::is_ascii_hexdigit)
        {
            return None;
        }
    }

    Some(
        percent_decode_str(&value.replace('+', " "))
            .decode_utf8()
            .ok()?
            .into_owned(),
    )
}
