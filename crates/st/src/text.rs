//! STRING and WSTRING share one representation. Indices count Latin-1
//! or BMP characters, so a valid character always fits one u16.
use crate::{program::TextFn, Trap};

/// Each edit is a prefix, an optional insertion and a suffix. Describing
/// the result before copying lets the interpreter meter exactly the
/// materialized length and write directly into a preallocated result.
pub(crate) struct Parts<'a>([&'a [u16]; 3]);

impl Parts<'_> {
    pub(crate) fn len(&self, max: usize) -> usize {
        self.0.iter().map(|part| part.len()).sum::<usize>().min(max)
    }

    pub(crate) fn write(&self, target: &mut Vec<u16>, max: usize) {
        target.clear();
        for part in self.0 {
            target.extend_from_slice(&part[..part.len().min(max - target.len())]);
        }
    }
}

impl TextFn {
    pub(crate) fn second(self) -> bool {
        matches!(self, Self::Concat | Self::Insert | Self::Replace)
    }

    pub(crate) fn parts<'a>(
        self,
        s: &'a [u16],
        other: &'a [u16],
        [_, b, c, d]: [u64; 4],
    ) -> Result<Parts<'a>, Trap> {
        // The compiler normalizes widths and bounds unsigned lengths.
        // Huge counts clip at the end. Huge positions are invalid.
        let count = |v: u64| {
            if (v as i64) < 0 {
                Err(Trap::OutOfRange)
            } else {
                Ok(v.min(u16::MAX as u64 + 1) as usize)
            }
        };
        let pos = |v| {
            count(v)?
                .checked_sub(1)
                .filter(|&i| i <= s.len())
                .ok_or(Trap::OutOfRange)
        };
        let mut result: [&[u16]; 3] = [&[]; 3];
        match self {
            Self::Concat => result = [s, other, &[]],
            Self::Left => result[0] = &s[..s.len().min(count(b)?)],
            Self::Right => result[0] = &s[s.len().saturating_sub(count(b)?)..],
            Self::Mid => {
                let i = pos(c)?;
                result[0] = &s[i..s.len().min(i + count(b)?)];
            }
            Self::Insert => {
                let i = count(c)?;
                if i > s.len() {
                    return Err(Trap::OutOfRange);
                }
                result = [&s[..i], other, &s[i..]];
            }
            Self::Delete | Self::Replace => {
                let (i, len) = if self == Self::Delete {
                    (pos(c)?, count(b)?)
                } else {
                    (pos(d)?, count(c)?)
                };
                result = [&s[..i], other, &s[s.len().min(i + len)..]];
            }
        }
        Ok(Parts(result))
    }
}

/// One-based substring search. Linear worst-case time, constant space.
/// Empty patterns match at the start, even in an empty string.
pub(crate) fn find(text: &[u16], pattern: &[u16]) -> usize {
    if pattern.is_empty() {
        return 1;
    }
    if pattern.len() > text.len() {
        return 0;
    }
    if text.starts_with(pattern) {
        return 1;
    }
    if pattern.len() == text.len() {
        return 0;
    }
    // Probe a character unlike the first. Searching in chunks lets the
    // slice implementation vectorize runs that cannot contain a match.
    // Bound failed verifications before switching to two-way search, even on
    // highly repetitive inputs. Position zero was already ruled out.
    let anchor = pattern.iter().rposition(|c| *c != pattern[0]).unwrap_or(0);
    let needle = pattern[anchor];
    let candidates = text.len() - pattern.len();
    let mut start = 1;
    let mut checks = 8;
    for block in text[1 + anchor..1 + anchor + candidates].chunks(64) {
        if block.contains(&needle)
            && (anchor == 0 || text[start..start + block.len()].contains(&pattern[0]))
        {
            for (offset, &c) in block.iter().enumerate() {
                if c != needle {
                    continue;
                }
                let i = start + offset;
                if text[i..].starts_with(pattern) {
                    return i + 1;
                }
                checks -= 1;
                if checks == 0 {
                    let skipped = i + 1;
                    let pos = two_way(&text[skipped..], pattern);
                    return if pos == 0 { 0 } else { skipped + pos };
                }
            }
        }
        start += block.len();
    }
    0
}

/// Compute the extremal suffix and its local period for one ordering.
/// A complete repeat advances the candidate without revisiting the period.
fn maximal_suffix(s: &[u16], reverse: bool) -> (usize, usize) {
    let (mut best, mut next, mut matched, mut period) = (0, 1, 0, 1);
    while next + matched < s.len() {
        let a = s[best + matched];
        let b = s[next + matched];
        if a == b {
            matched += 1;
            if matched == period {
                next += period;
                matched = 0;
            }
        } else if (a > b) != reverse {
            next += matched + 1;
            period = next - best;
            matched = 0;
        } else {
            best = next;
            next += 1;
            matched = 0;
            period = 1;
        }
    }
    (best, period)
}

/// Crochemore–Perrin two-way search. The right factor determines a
/// safe shift on mismatch. Remember overlap only when the right
/// factor’s period also covers the left factor.
#[inline(never)]
fn two_way(text: &[u16], needle: &[u16]) -> usize {
    let n = needle.len();
    if n > text.len() {
        return 0;
    }
    let left = maximal_suffix(needle, false);
    let right = maximal_suffix(needle, true);
    let (cut, period) = if left.0 >= right.0 { left } else { right };
    let (shift, overlap) = if needle.get(period..period + cut) == Some(&needle[..cut]) {
        (period, n - period)
    } else {
        (cut.max(n - cut) + 1, 0)
    };
    let (mut offset, mut known) = (0, 0);
    while offset <= text.len() - n {
        let window = &text[offset..offset + n];
        let mut i = cut.max(known);
        while i < n && needle[i] == window[i] {
            i += 1;
        }
        if i != n {
            offset += i - cut + 1;
            known = 0;
        } else if known >= cut || needle[known..cut] == window[known..cut] {
            return offset + 1;
        } else {
            offset += shift;
            known = overlap;
        }
    }
    0
}
