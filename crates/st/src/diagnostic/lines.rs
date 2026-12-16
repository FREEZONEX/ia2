// A flag uses the high bit of its byte. Words are read little-endian so
// scanning from the lowest bit visits the original bytes in source order.
const TOP: u128 = u128::from_ne_bytes([0x80; 16]);
#[inline]
fn matches_byte(word: u128, byte: u8) -> u128 {
    // Each low seven-bit sum fits in one byte. Only a zero byte after
    // the XOR leaves its high bit clear in both terms.
    let x = word ^ u128::from_ne_bytes([byte; 16]);
    !(x | ((x & !TOP) + !TOP))
}

// Bit i marks the last byte of a line ending, or the start of a UTF-16
// code unit. Only built when individual offsets get too expensive.
#[derive(Clone, Debug)]
struct Marks {
    masks: Vec<u64>,
    // Number of marks strictly before each 64-byte word, plus the total.
    prefix: Vec<u32>,
}

#[inline]
fn pack(flags: u128) -> u64 {
    // Gather eight flags per half, one bit per source byte.
    let eight = |bits: u64| ((bits & TOP as u64) >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56;
    eight(flags as u64) | (eight((flags >> 64) as u64) << 8)
}
impl Marks {
    fn from_text<const LINES: bool>(data: &[u8]) -> Self {
        let mut masks = Vec::with_capacity(data.len().div_ceil(64));
        let mut prefix = Vec::with_capacity(masks.capacity() + 1);
        let mut total = 0;
        let mut carry = 0;
        for (n, block) in data.chunks(64).enumerate() {
            let mut tail = [0; 64];
            let bytes = if block.len() == 64 {
                block
            } else {
                tail[..block.len()].copy_from_slice(block);
                &tail
            };
            let (mut marks, mut extra) = (0, 0);
            for (j, &chunk) in bytes.as_chunks::<16>().0.iter().enumerate() {
                let word = u128::from_le_bytes(chunk);
                let (first, second) = if LINES {
                    (matches_byte(word, b'\n'), matches_byte(word, b'\r'))
                } else {
                    // Non-continuation bytes start one unit. A four-byte
                    // scalar has a second unit at its first continuation.
                    let continuation = word & !(word << 1);
                    let four = word & (word << 1) & (word << 2) & (word << 3);
                    (!continuation, four)
                };
                marks |= pack(first) << (j * 16);
                extra |= pack(second) << (j * 16);
            }
            if LINES {
                // Count CR on its own, and only the LF of a CRLF pair.
                let lf_next = u64::from(data.get(n * 64 + 64) == Some(&b'\n'));
                marks |= extra & !(marks >> 1 | lf_next << 63);
            } else {
                marks |= extra << 1 | carry;
                carry = extra >> 63;
            }
            marks &= u64::MAX >> (64 - block.len());
            prefix.push(total);
            total += marks.count_ones();
            masks.push(marks);
        }
        prefix.push(total);
        Self { masks, prefix }
    }

    #[inline]
    fn before(&self, byte: u32) -> u32 {
        let i = (byte >> 6) as usize;
        let Some(word) = self.masks.get(i) else {
            return self.prefix[self.masks.len()];
        };
        self.prefix[i] + (word & ((1u64 << (byte & 63)) - 1)).count_ones()
    }

    // A sequence of equal gaps needs just its length and stride.
    // A line starts after its mark, a code unit at the mark.
    // Verify all marks by shifting the stream one gap forward, seeding
    // the first mark and ignoring padding beyond the source.
    fn stride<const LINES: bool>(&self, bytes: usize) -> Option<u32> {
        let first = *self.masks.first()?;
        let by = if LINES {
            first.trailing_zeros() + 1
        } else {
            (first & !1).trailing_zeros()
        };
        if by >= 64 {
            return None;
        }
        let mut tail = if LINES { 1 << (by - 1) } else { 1 };
        for (i, &word) in self.masks.iter().enumerate() {
            let active = u64::MAX >> (64 - (bytes - i * 64).min(64));
            if word != ((word << by) | tail) & active {
                return None;
            }
            tail = word >> (64 - by);
        }
        Some(by)
    }

    fn line(&self, b: u32) -> (u32, u32) {
        let w = (b >> 6) as usize;
        if let Some(&bits) = self.masks.get(w) {
            let prev = bits & ((1u64 << (b & 63)) - 1);
            if prev != 0 {
                return (
                    self.prefix[w] + prev.count_ones(),
                    (w as u32 + 1) * 64 - prev.leading_zeros(),
                );
            }
        }
        let n = self.prefix[w.min(self.masks.len())];
        (
            n,
            n.checked_sub(1)
                .and_then(|p| self.select(p))
                .map_or(0, |b| b + 1),
        )
    }

    fn select(&self, ordinal: u32) -> Option<u32> {
        let i = self.prefix.partition_point(|&v| v <= ordinal) - 1;
        let mut word = *self.masks.get(i)?;
        let k = ordinal - self.prefix[i];
        // The prefix table guarantees this word has at least k+1 marks.
        for _ in 0..k {
            word &= word - 1;
        }
        let bit = word.trailing_zeros();
        Some(i as u32 * 64 + bit)
    }
}

#[derive(Clone, Debug)]
enum Index<T> {
    Sparse(Vec<T>),
    Dense(Box<Marks>),
    Even { step: u32, count: u32 },
}

/// Zero-based UTF-16 coordinates for one immutable source revision.
/// Most programs store line starts and a few non-ASCII corrections.
#[derive(Clone, Debug)]
pub struct LineIndex {
    starts: Index<u32>,
    deltas: Index<(u32, u32)>,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let bytes = source.as_bytes();
        let multiline = memchr::memchr2(b'\r', b'\n', bytes).is_some();
        let mut starts = Vec::new();
        let mut deltas = Vec::new();
        if !multiline && source.is_ascii() {
            return Self {
                starts: Index::Sparse(starts),
                deltas: Index::Sparse(deltas),
            };
        }
        // Stop collecting each list independently. Cap the sparse scratch
        // space as well as the number of offsets per source byte.
        let max_lines = (bytes.len() / 12).clamp(128, 65_536);
        let max_chars = (bytes.len() / 32).clamp(128, 65_536);
        let mut delta = 0;
        let mut line_mask = if multiline { TOP } else { 0 };
        let mut unicode_mask = TOP;
        for (n, chunk) in bytes.chunks(16).enumerate() {
            let word = if let Ok(block) = chunk.try_into() {
                u128::from_le_bytes(block)
            } else {
                let mut block = [0; 16];
                block[..chunk.len()].copy_from_slice(chunk);
                u128::from_le_bytes(block)
            };
            // A leading UTF-8 byte for a non-ASCII scalar starts with 11.
            // Continuation bytes never contribute their own corrections.
            let mut marks = ((matches_byte(word, b'\r') | matches_byte(word, b'\n')) & line_mask)
                | (word & (word << 1) & unicode_mask);
            if marks == 0 {
                continue;
            }
            while marks != 0 {
                let i = n * 16 + marks.trailing_zeros() as usize / 8;
                marks &= marks - 1;
                let b = bytes[i];
                if b.is_ascii() {
                    // In CRLF only LF ends the line, including at a word boundary.
                    if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                        continue;
                    }
                    if starts.is_empty() {
                        starts.reserve(1 + (bytes.len() / 40).min(16_384));
                    }
                    starts.push(i as u32 + 1);
                } else {
                    let width = b.leading_ones();
                    // The end offset can lie in the next word. A four-byte
                    // scalar contributes two UTF-16 units, all others one.
                    delta += width - if width == 4 { 2 } else { 1 };
                    deltas.push((i as u32 + width, delta));
                }
            }
            if starts.len() > max_lines {
                line_mask = 0;
            }
            if deltas.len() > max_chars {
                unicode_mask = 0;
            }
            if line_mask | unicode_mask == 0 {
                break;
            }
        }
        Self {
            starts: Self::index::<_, true>(bytes, starts, max_lines),
            deltas: Self::index::<_, false>(bytes, deltas, max_chars),
        }
    }

    fn index<T, const LINES: bool>(bytes: &[u8], entries: Vec<T>, max: usize) -> Index<T> {
        if entries.len() <= max {
            return Index::Sparse(entries);
        }
        drop(entries);
        let map = Marks::from_text::<LINES>(bytes);
        match map.stride::<LINES>(bytes.len()) {
            Some(step) => Index::Even {
                step,
                count: map.prefix[map.masks.len()] + u32::from(LINES),
            },
            None => Index::Dense(Box::new(map)),
        }
    }

    #[inline]
    fn ascii(&self) -> bool {
        matches!(&self.deltas, Index::Sparse(d) if d.is_empty())
    }

    fn units(&self, byte: u32) -> u32 {
        match &self.deltas {
            Index::Sparse(d) => {
                let i = d.partition_point(|(end, _)| *end <= byte);
                byte - if i == 0 { 0 } else { d[i - 1].1 }
            }
            Index::Dense(m) => m.before(byte),
            Index::Even { step, .. } => byte.div_ceil(*step),
        }
    }

    /// The input is a UTF-8 boundary from a token or diagnostic span.
    #[inline]
    pub fn coordinate(&self, byte: u32) -> (u32, u32) {
        let (line, start) = match &self.starts {
            Index::Sparse(s) => {
                // The first line implicitly starts at zero.
                let n = s.partition_point(|&v| v <= byte);
                let start = if n == 0 { 0 } else { s[n - 1] };
                (n as u32, start)
            }
            Index::Dense(m) => m.line(byte),
            Index::Even { step, count } => {
                let n = (byte / step).min(count - 1);
                (n, n * step)
            }
        };
        let column = if self.ascii() {
            byte - start
        } else {
            self.units(byte) - self.units(start)
        };
        (line, column)
    }

    /// Use the same source revision. Clip columns past the end of a line.
    /// There is no UTF-8 boundary halfway through a surrogate pair.
    #[inline]
    pub fn byte(&self, text: &str, line: u32, column: u32) -> Option<u32> {
        let (start, next) = match &self.starts {
            Index::Sparse(s) => {
                let i = line as usize;
                (if i == 0 { 0 } else { *s.get(i - 1)? }, s.get(i).copied())
            }
            Index::Dense(m) => {
                let first = if line == 0 {
                    0
                } else {
                    m.select(line - 1)? + 1
                };
                (first, m.select(line).map(|b| b + 1))
            }
            Index::Even { step, count } => {
                if line >= *count {
                    return None;
                }
                (line * step, (line + 1 < *count).then(|| (line + 1) * step))
            }
        };
        let end = if let Some(next) = next {
            let mut end = next - 1;
            if end > start && text.as_bytes().get(end as usize - 1) == Some(&b'\r') {
                end -= 1;
            }
            end
        } else {
            text.len() as u32
        };
        if self.ascii() {
            return Some(start.saturating_add(column).min(end));
        }
        let units = self.units(start).saturating_add(column);
        if units >= self.units(end) {
            return Some(end);
        }
        let byte = match &self.deltas {
            Index::Sparse(d) => {
                let i = d.partition_point(|&(b, delta)| b - delta <= units);
                units + if i == 0 { 0 } else { d[i - 1].1 }
            }
            Index::Dense(m) => m.select(units)?,
            Index::Even { step, .. } => units * step,
        };
        text.is_char_boundary(byte as usize).then_some(byte)
    }
}
