//! Literals are converted once at compile time. Date/time parsing is
//! timezone independent and rejects loss of precision in TIME and LTIME.
use crate::{lex::keyword, Diagnostic, Scalar, Span};
use std::borrow::Cow;
use Scalar::*;

pub(crate) const DAY_MS: i64 = 86_400_000;
pub(crate) fn civil_range(days: bool) -> (i128, i128) {
    let end = year_start(10000) * DAY_MS - if days { DAY_MS } else { 1 };
    (i128::from(year_start(1) * DAY_MS), i128::from(end))
}
pub(crate) fn valid_instant(ms: i64) -> bool {
    (year_start(1) * DAY_MS..year_start(10000) * DAY_MS).contains(&ms)
}

pub(crate) enum Literal {
    Bits(Scalar, u64),
    Text(Scalar, Vec<u16>),
}

pub(crate) fn parse(at: Span, raw: &str, hint: Option<Scalar>) -> Result<Literal, Diagnostic> {
    let invalid = || {
        Diagnostic::new(
            at,
            "P4102",
            format!(
                "Invalid or out-of-range literal '{}'",
                &raw[..raw.floor_char_boundary(80)]
            ),
        )
    };
    // Most integer constants have no type, radix or separators.
    // i128 also covers unsigned 64-bit labels and a leading minus sign.
    if let Ok(n) = raw.parse::<i128>() {
        return integer_literal(n, None, hint).ok_or_else(invalid);
    }
    let (explicit, s) = match raw.split_once('#') {
        Some((tag, s)) if tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) => {
            let ty = if tag.eq_ignore_ascii_case("t") {
                Time
            } else if tag.eq_ignore_ascii_case("lt") {
                Ltime
            } else if tag.eq_ignore_ascii_case("d") {
                Date
            } else {
                Scalar::from_name(tag).ok_or_else(invalid)?
            };
            (Some(ty), s)
        }
        _ => (None, raw),
    };
    if s.starts_with(['\'', '"']) {
        let ty = if s.starts_with('"') { Wstr } else { Str };
        if explicit.is_some_and(|t| t != ty) {
            return Err(invalid());
        }
        let text = decode(s, ty).ok_or_else(|| {
            Diagnostic::new(
                at,
                "P4052",
                "Unrepresentable character or malformed IEC escape",
            )
        })?;
        if text.len() > 65535 {
            return Err(Diagnostic::limit(
                at,
                "string literal longer than 65535 characters",
            ));
        }
        return Ok(Literal::Text(ty, text));
    }
    if s.eq_ignore_ascii_case("TRUE") || s.eq_ignore_ascii_case("FALSE") {
        if explicit.is_some_and(|t| t != Bool) {
            return Err(invalid());
        }
        return Ok(Literal::Bits(Bool, s.eq_ignore_ascii_case("TRUE") as u64));
    }
    if let Some(ty @ (Time | Ltime | Date | Tod | Dt)) = explicit {
        let n = match ty {
            Time | Ltime => duration(s, ty == Ltime),
            Date => date(s).map(|n| n * DAY_MS),
            Tod => time(s),
            Dt => s
                .rsplit_once('-')
                .and_then(|(d, t)| date(d).zip(time(t)))
                .map(|(d, t)| d * DAY_MS + t),
            _ => None,
        }
        .ok_or_else(invalid)?;
        return Ok(Literal::Bits(ty, n as u64));
    }
    let real = match explicit {
        Some(ty) => ty.is_float(),
        None => !s.contains('#') && s.contains(['.', 'e', 'E']),
    };
    if real {
        let ty = explicit.unwrap_or(if hint == Some(Lreal) { Lreal } else { Real });
        let s = ungroup(s, Group::Decimal).ok_or_else(invalid)?;
        // Rust accepts `.5` and `1.`. ST requires a digit on each side.
        if let Some((left, right)) = s.split_once('.') {
            if !left.as_bytes().last().is_some_and(u8::is_ascii_digit)
                || !right.as_bytes().first().is_some_and(u8::is_ascii_digit)
            {
                return Err(invalid());
            }
        }
        // Converting decimal → f64 → f32 can round twice near the midpoint.
        let bits = if ty == Real {
            u64::from(s.parse::<f32>().map_err(|_| invalid())?.to_bits())
        } else {
            s.parse::<f64>().map_err(|_| invalid())?.to_bits()
        };
        if !ty.float(bits).is_finite() {
            return Err(invalid());
        }
        return Ok(Literal::Bits(ty, bits));
    }
    integer(s)
        .and_then(|n| integer_literal(n, explicit, hint))
        .ok_or_else(invalid)
}

fn integer_literal(n: i128, explicit: Option<Scalar>, hint: Option<Scalar>) -> Option<Literal> {
    let ty = explicit
        .or(hint.filter(|t| t.is_number() || t.is_bits()))
        .unwrap_or_else(|| {
            if Dint.fits(n) {
                Dint
            } else if Lint.fits(n) {
                Lint
            } else {
                Ulint
            }
        });
    if ty.is_float() {
        let bits = if ty == Real {
            u64::from((n as f32).to_bits())
        } else {
            (n as f64).to_bits()
        };
        return Some(Literal::Bits(ty, bits));
    }
    if ty.is_text() || !ty.fits(n) {
        return None;
    }
    Some(Literal::Bits(ty, n as u64))
}

fn integer(s: &str) -> Option<i128> {
    // A radix is an exact prefix. Only decimal values take a sign.
    let (radix, group, digits) = match s.split_once('#') {
        None => return ungroup(s, Group::Decimal)?.parse().ok(),
        Some(("2", digits)) => (2, Group::Decimal, digits),
        Some(("8", digits)) => (8, Group::Decimal, digits),
        Some(("16", digits)) => (16, Group::Hex, digits),
        Some(_) => return None,
    };
    if digits.starts_with(['+', '-']) {
        return None;
    }
    i128::from_str_radix(&ungroup(digits, group)?, radix).ok()
}

fn decode(s: &str, ty: Scalar) -> Option<Vec<u16>> {
    let mut chars = s.get(1..s.len().checked_sub(1)?)?.chars();
    let mut out = vec![];
    while let Some(c) = chars.next() {
        let n = if c != '$' {
            c as u32
        } else {
            match chars.next()? {
                c @ ('$' | '\'' | '"') => c as u32,
                'n' | 'N' | 'l' | 'L' => 10,
                'r' | 'R' => 13,
                't' | 'T' => 9,
                'p' | 'P' => 12,
                first => {
                    let mut v = first.to_digit(16)?;
                    for _ in 1..if ty == Wstr { 4 } else { 2 } {
                        v = v * 16 + chars.next()?.to_digit(16)?;
                    }
                    v
                }
            }
        };
        if n > 65535 || (n > 255 && ty == Str) || (0xd800..=0xdfff).contains(&n) {
            return None;
        }
        out.push(n as u16);
    }
    Some(out)
}

enum Group {
    Decimal,
    Hex,
    Duration,
}

/// Separators belong between digits or between duration components.
fn ungroup(s: &str, group: Group) -> Option<Cow<'_, str>> {
    if !s.contains('_') {
        return Some(Cow::Borrowed(s));
    }
    let digit = |b: u8| match group {
        Group::Hex => b.is_ascii_hexdigit(),
        _ => b.is_ascii_digit(),
    };
    let bytes = s.as_bytes();
    for i in memchr::memchr_iter(b'_', bytes) {
        let last = *bytes.get(i.checked_sub(1)?)?;
        let unit = matches!(group, Group::Duration) && last.is_ascii_alphabetic();
        if !(digit(last) || unit) || !digit(*bytes.get(i + 1)?) {
            return None;
        }
    }
    Some(Cow::Owned(s.replace('_', "")))
}

/// Convert the decimal magnitude to a whole number of ticks. Signs are
/// consumed once on the whole duration, never on individual components.
fn ticks(digits: &str, scale: i128) -> Option<i128> {
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if !whole.as_bytes().first()?.is_ascii_digit() || digits.ends_with('.') || fraction.len() > 9 {
        return None;
    }
    let whole = whole.parse::<i128>().ok()?.checked_mul(scale)?;
    if fraction.is_empty() {
        return Some(whole);
    }
    if !fraction.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    let numerator = fraction.parse::<i128>().ok()? * scale;
    let denominator = 10i128.pow(fraction.len() as u32);
    if numerator % denominator != 0 {
        return None;
    }
    whole.checked_add(numerator / denominator)
}

/// Fixed-point duration parser. Every component is exact in nanoseconds.
pub(crate) fn duration(input: &str, long: bool) -> Option<i64> {
    let clean = ungroup(input, Group::Duration)?;
    let negative = clean.starts_with('-');
    let mut s = clean.strip_prefix(['-', '+']).unwrap_or(&clean);
    let mut previous = i128::MAX;
    let mut total = 0i128;
    if s.is_empty() {
        return None;
    }
    while !s.is_empty() {
        let (n, rest) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic())?);
        let (unit, tail) = rest.split_at(
            rest.find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(rest.len()),
        );
        let scale = match keyword(unit, &mut [0; 24]) {
            "D" => 86_400_000_000_000,
            "H" => 3_600_000_000_000,
            "M" => 60_000_000_000,
            "S" => 1_000_000_000,
            "MS" => 1_000_000,
            "US" => 1_000,
            "NS" => 1,
            _ => return None,
        };
        if scale >= previous || (!tail.is_empty() && n.contains('.')) {
            return None;
        }
        previous = scale;
        total = total.checked_add(ticks(n, scale)?)?;
        s = tail;
    }
    if !long {
        if total % 1_000_000 != 0 {
            return None;
        }
        total /= 1_000_000;
    }
    i64::try_from(if negative { -total } else { total }).ok()
}

fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}
fn months(y: i64) -> [i64; 12] {
    [
        31,
        28 + leap(y) as i64,
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}
const fn year_start(y: i64) -> i64 {
    let n = y - 1;
    n * 365 + n / 4 - n / 100 + n / 400 - 719162
}
fn date(s: &str) -> Option<i64> {
    if !s.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return None;
    }
    let mut parts = s.split('-');
    let y = parts.next()?.parse::<i64>().ok()?;
    let m = parts.next()?.parse::<usize>().ok()?;
    let d = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some()
        || !(1..=9999).contains(&y)
        || !(1..=12).contains(&m)
        || !(1..=months(y)[m - 1]).contains(&d)
    {
        return None;
    }
    Some(year_start(y) + months(y)[..m - 1].iter().sum::<i64>() + d - 1)
}
fn time(s: &str) -> Option<i64> {
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
    {
        return None;
    }
    let mut parts = s.split(':');
    let h = parts.next()?.parse::<i64>().ok()?;
    let m = parts.next()?.parse::<i64>().ok()?;
    let sec = i64::try_from(ticks(parts.next()?, 1000)?).ok()?;
    if parts.next().is_some()
        || !(0..24).contains(&h)
        || !(0..60).contains(&m)
        || !(0..60_000).contains(&sec)
    {
        return None;
    }
    Some((h * 60 + m) * 60_000 + sec)
}
pub(crate) fn render_date(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    if !valid_instant(ms) {
        return "<out of range>".into();
    }
    let (mut y, mut end) = (1, 10000);
    while y + 1 < end {
        let mid = (y + end) / 2;
        if year_start(mid) <= days {
            y = mid;
        } else {
            end = mid;
        }
    }
    let mut d = days - year_start(y);
    for (i, n) in months(y).into_iter().enumerate() {
        if d < n {
            return format!("{y:04}-{:02}-{:02}", i + 1, d + 1);
        }
        d -= n;
    }
    unreachable!()
}
pub(crate) fn render_time(ms: i64) -> String {
    let t = ms.rem_euclid(DAY_MS);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

/// Parse one explicitly typed IEC scalar, without evaluating expressions
/// or accepting an untyped number whose width depends on context.
pub fn typed_literal(raw: &str) -> Result<(Scalar, u64), Diagnostic> {
    let at = Span {
        file: 0,
        start: 0,
        end: raw.len().min(u32::MAX as usize) as u32,
    };
    if raw.len() <= 128
        && raw.contains('#')
        && raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    {
        if let Literal::Bits(ty, bits) = parse(at, raw, None)? {
            return Ok((ty, bits));
        }
    }
    Err(Diagnostic::new(
        at,
        "P4102",
        "Expected an explicitly typed scalar literal (at most 128 bytes)",
    ))
}

impl Scalar {
    /// Render a canonical, round-trippable typed value. Use scientific
    /// notation for extreme floats so the result fits the input bound.
    pub fn typed_text(self, bits: u64) -> Option<String> {
        if self.is_text() || bits != self.normalize(bits) {
            return None;
        }
        let tag = self.name();
        Some(match self {
            Real | Lreal if !self.float(bits).is_finite() => return None,
            Real => format!("{tag}#{:?}", f32::from_bits(bits as u32)),
            Lreal => format!("{tag}#{:?}", f64::from_bits(bits)),
            Time | Ltime | Date | Tod | Dt => self.render(self.civil_bits(bits as i64).ok()?),
            _ => format!("{tag}#{}", self.render(bits)),
        })
    }
}
