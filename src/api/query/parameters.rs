use std::collections::BTreeSet;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use percent_encoding::percent_decode_str;

use super::{ApiIncludes, ApiQuery, Requested, Resource, has_include};

impl<S: Send + Sync, R: Resource> FromRequestParts<S> for ApiQuery<R> {
    type Rejection = crate::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> crate::Result<Self> {
        Self::parse(parts.uri.query().unwrap_or_default())
    }
}

impl<S: Send + Sync, R: Resource> FromRequestParts<S> for ApiIncludes<R> {
    type Rejection = crate::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> crate::Result<Self> {
        Self::parse(parts.uri.query().unwrap_or_default())
    }
}

impl<R: Resource> ApiQuery<R> {
    fn parse(raw: &str) -> crate::Result<Self> {
        let mut query = Self {
            filters: Vec::new(),
            sort: None,
            includes: Vec::new(),
        };

        for (key, value) in parse_pairs(raw)? {
            let invalid = || crate::abort_with(400, format!("Invalid query parameter `{key}`."));

            match key.as_str() {
                "page" => {
                    if !value.bytes().all(|byte| byte.is_ascii_digit()) || value.parse::<u32>().unwrap_or(0) == 0 {
                        return Err(invalid());
                    }
                }
                "cursor" => {}
                "sort" => {
                    let name = value.strip_prefix('-');
                    query.sort = Some(R::__sort(name.unwrap_or(&value), name.is_some()).ok_or_else(invalid)?);
                }
                "include" => parse_include(&mut query.includes, &value).ok_or_else(invalid)?,
                key => {
                    let field = key
                        .strip_prefix("filter[")
                        .and_then(|s| s.strip_suffix(']'))
                        .ok_or_else(invalid)?;
                    let filter = R::__filter(field, value.into()).ok_or_else(invalid)?;
                    if !crate::model::fits_column::<R::Model>(&filter)? {
                        return Err(invalid());
                    }
                    query.filters.push(filter);
                }
            }
        }

        Ok(query)
    }
}

impl<R: Resource> ApiIncludes<R> {
    fn parse(raw: &str) -> crate::Result<Self> {
        let mut includes = Vec::new();

        for (key, value) in parse_pairs(raw)? {
            let invalid = || crate::abort_with(400, format!("Invalid query parameter `{key}`."));
            if key != "include" {
                return Err(invalid());
            }
            parse_include(&mut includes, &value).ok_or_else(invalid)?;
        }

        Ok(Self { includes })
    }
}

fn parse_pairs(raw: &str) -> crate::Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut seen = BTreeSet::new();

    for pair in raw.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key).ok_or_else(|| crate::abort_with(400, "Invalid query parameter name."))?;
        let invalid = || crate::abort_with(400, format!("Invalid query parameter `{key}`."));
        let value = decode(value).ok_or_else(invalid)?;
        if value.is_empty() || !seen.insert(key.clone()) {
            return Err(invalid());
        }
        pairs.push((key, value));
    }

    Ok(pairs)
}

fn parse_include<R: Resource>(includes: &mut Vec<Requested<R>>, value: &str) -> Option<()> {
    for name in value.split(',') {
        let &relation = R::__RELATIONS.iter().find(|relation| relation.name == name)?;
        if has_include(includes, relation) {
            return None;
        }
        includes.push(Requested {
            relation,
            condition: None,
        });
    }
    Some(())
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
