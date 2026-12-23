//! One traversal of a media address, shared by `n` discovery, `n` replacement and expiry.
//!
//! YouTube writes a challenge or an expiry either as a query parameter (`?n=abc&expire=...`)
//! or as a path segment (`/n/abc/`, `/expire/1800000000/`). Both forms are read and rewritten
//! here so the operations never disagree about an address.

use std::collections::BTreeMap;

use url::Url;

/// The raw `name=value` query pairs of an address, without decoding them.
fn raw_query_pairs(url: &str) -> Vec<(&str, &str)> {
    let Some((_, rest)) = url.split_once('?') else {
        return Vec::new();
    };
    let query = rest.split('#').next().unwrap_or(rest);
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect()
}

fn path_segments(url: &str) -> Option<Vec<String>> {
    Url::parse(url)
        .ok()?
        .path_segments()
        .map(|segments| segments.map(str::to_string).collect())
}

/// Every `n` challenge in an address: each `n` query value and the segment after a path `n`.
pub fn n_values(url: &str) -> Vec<String> {
    let mut values = raw_query_pairs(url)
        .into_iter()
        .filter(|(key, _)| *key == "n")
        .map(|(_, value)| value.to_string())
        .collect::<Vec<_>>();
    if let Some(segments) = path_segments(url) {
        for (index, segment) in segments.iter().enumerate() {
            if segment == "n"
                && let Some(value) = segments.get(index + 1)
                && !value.is_empty()
            {
                values.push(value.clone());
            }
        }
    }
    values
}

/// Replaces every `n` value an address carries, in the query and in the path, with the value
/// the player script derived. The solved value is percent-encoded so `&`, `=`, `+` or `%`
/// stays one value.
pub fn replace_n(url: &str, solved: &BTreeMap<String, String>) -> String {
    let encoded = |value: &str| {
        url::form_urlencoded::byte_serialize(value.as_bytes())
            .collect::<String>()
            .replace('+', "%20")
    };
    let mut result = url.to_string();
    if let Some((before, rest)) = result.split_once('?') {
        let (query, fragment) = match rest.split_once('#') {
            Some((query, fragment)) => (query, Some(fragment)),
            None => (rest, None),
        };
        let mut changed = false;
        let query = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some(("n", value)) if solved.contains_key(value) => {
                    changed = true;
                    format!("n={}", encoded(&solved[value]))
                }
                _ => pair.to_string(),
            })
            .collect::<Vec<_>>()
            .join("&");
        if changed {
            let mut rewritten = format!("{before}?{query}");
            if let Some(fragment) = fragment {
                rewritten.push('#');
                rewritten.push_str(fragment);
            }
            result = rewritten;
        }
    }
    // A path-style challenge is rewritten on the raw address too, so every other query pair
    // and path segment keeps its original bytes.
    let (without_fragment, fragment) = match result.split_once('#') {
        Some((before, fragment)) => (before.to_string(), Some(fragment.to_string())),
        None => (result.clone(), None),
    };
    let (before_query, query) = match without_fragment.split_once('?') {
        Some((before, query)) => (before.to_string(), Some(query.to_string())),
        None => (without_fragment, None),
    };
    let Some(scheme_end) = before_query.find("://") else {
        return result;
    };
    let authority_end = before_query[scheme_end + 3..]
        .find('/')
        .map(|index| scheme_end + 3 + index);
    let Some(authority_end) = authority_end else {
        return result;
    };
    let mut segments = before_query[authority_end..]
        .split('/')
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut changed = false;
    for index in 0..segments.len() {
        if segments[index] == "n"
            && let Some(value) = segments.get(index + 1)
            && let Some(replacement) = solved.get(value)
        {
            segments[index + 1] = encoded(replacement);
            changed = true;
        }
    }
    if !changed {
        return result;
    }
    let mut rewritten = before_query[..authority_end].to_string() + &segments.join("/");
    if let Some(query) = query {
        rewritten.push('?');
        rewritten.push_str(&query);
    }
    if let Some(fragment) = fragment {
        rewritten.push('#');
        rewritten.push_str(&fragment);
    }
    rewritten
}

/// The expiry an address carries, from an `expire` query value or an `/expire/<seconds>/`
/// path segment.
pub fn expire(url: &str) -> Option<u64> {
    let from_query = raw_query_pairs(url)
        .into_iter()
        .find(|(key, _)| *key == "expire")
        .and_then(|(_, value)| value.parse::<u64>().ok());
    if from_query.is_some() {
        return from_query;
    }
    let segments = path_segments(url)?;
    let index = segments.iter().position(|segment| segment == "expire")?;
    segments.get(index + 1)?.parse::<u64>().ok()
}

/// Appends a solved signature to a cipher address under its parameter name (`signature` when
/// YouTube names none). The value is percent-encoded as one query value.
pub fn append_signature(url: &str, sp: Option<&str>, signature: &str) -> String {
    let name = sp.filter(|sp| !sp.is_empty()).unwrap_or("signature");
    let encoded = url::form_urlencoded::byte_serialize(signature.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    // The signature is a query parameter: insert it before any fragment so the fragment
    // stays at the end of the address.
    let (base, fragment) = match url.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (url, None),
    };
    let separator = if base.contains('?') { '&' } else { '?' };
    match fragment {
        Some(fragment) => format!("{base}{separator}{name}={encoded}#{fragment}"),
        None => format!("{base}{separator}{name}={encoded}"),
    }
}
