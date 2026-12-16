//! Only negotiate on routes that can actually supply either representation.
use axum::{
    extract::FromRequestParts,
    http::{header, request::Parts, StatusCode},
    response::{IntoResponse, Response},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Coding {
    Identity,
    Gzip,
    GzipRequired,
}

impl<S: Sync> FromRequestParts<S> for Coding {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        let (mut gzip, mut identity, mut wildcard) = (None, None, None);
        for field in parts.headers.get_all(header::ACCEPT_ENCODING) {
            let Ok(text) = field.to_str() else { continue };
            for item in text.split(',') {
                let (name, weight) = match item.split_once(';') {
                    Some((name, param)) => (name.trim(), quality(param.trim()).unwrap_or(0)),
                    None => (item.trim(), 1000),
                };
                let slot =
                    if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                        &mut gzip
                    } else if name.eq_ignore_ascii_case("identity") {
                        &mut identity
                    } else if name == "*" {
                        &mut wildcard
                    } else {
                        continue;
                    };
                *slot = Some(slot.unwrap_or(1000u16).min(weight));
            }
        }
        // Identity is acceptable by default, unless explicitly excluded
        // or covered by *;q=0. An absent or empty field keeps plain bytes.
        let q = gzip.or(wildcard).unwrap_or(0);
        if identity.or(wildcard) == Some(0) {
            if q == 0 {
                return Err((
                    StatusCode::NOT_ACCEPTABLE,
                    [(header::VARY, "Accept-Encoding")],
                )
                    .into_response());
            }
            Ok(Self::GzipRequired)
        } else if q == 0 || identity.is_some_and(|i| i > q) {
            Ok(Self::Identity)
        } else {
            Ok(Self::Gzip)
        }
    }
}

// RFC 9110 §12.4.2. Parse thousandths exactly, including 0. and 1.000.
fn quality(param: &str) -> Option<u16> {
    let (key, value) = param.split_once('=')?;
    if !key.trim().eq_ignore_ascii_case("q") {
        return None;
    }
    let value = value.trim();
    let (whole, digits) = value.split_once('.').unwrap_or((value, ""));
    if digits.len() > 3 || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let fraction = digits
        .bytes()
        .zip([100, 10, 1])
        .map(|(n, w)| u16::from(n - b'0') * w)
        .sum::<u16>();
    match whole {
        "0" => Some(fraction),
        "1" if fraction == 0 => Some(1000),
        _ => None,
    }
}
