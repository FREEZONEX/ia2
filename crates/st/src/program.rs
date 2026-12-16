use crate::{
    blocks::Block,
    scalar::{Binary, Calculation, Unary},
    Scalar, Span,
};
use std::sync::Arc;

pub(crate) type Reg = u16;
pub(crate) type Pc = u32;

/// Only the compiler constructs code. The scheduler never accepts serialized
/// instructions. The VM owns the mutable instance and borrows immutable code.
#[derive(Debug, Clone)]
pub struct Program {
    pub schedule: Schedule,
    pub max_call_depth: u16,
    pub(crate) debug: Arc<DebugInfo>,
    pub(crate) image: Arc<Image>,
}

/// Code, constants and reset values have the same lifetime. Keep one
/// immutable image per compiled entry and one private cell array per VM.
#[derive(Debug)]
pub(crate) struct Image {
    pub(crate) code: Box<[Op]>,
    pub(crate) copies: Box<[crate::changes::CopyPlan]>,
    pub(crate) sweeps: Box<[crate::sweep::Sweep]>,
    pub(crate) initial: crate::initial::Initial,
    pub(crate) text: Box<[Text]>,
    pub(crate) bounds: Box<[Bounds]>,
    pub(crate) cases: Box<[crate::case::CaseTable]>,
}
#[derive(Debug, Clone)]
pub struct Schedule {
    pub entries: Vec<String>,
    pub interval_us: u64,
    pub watchdog_us: u64,
    /// An embedding host may shorten the normal 250 ms grace period.
    /// A zero duration interrupts on the first observation of Stop.
    pub stop_grace: std::time::Duration,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct Source {
    pub path: String,
    pub content_hash: [u8; 32],
    pub(crate) id: u32,
    pub(crate) lines: crate::LineIndex,
    /// Shared by every instance and specialization compiled from this file.
    pub(crate) routines: Box<[(u32, Box<str>)]>,
}

/// An instruction in the exact ST input used for this image. Lines and
/// UTF-16 columns start at one, including for synthesized diagram sources.
#[derive(Debug, Clone, Copy)]
pub struct StackFrame<'a> {
    pub file: u32,
    pub path: &'a str,
    pub pou: &'a str,
    pub line: u32,
    pub column: u32,
}
#[derive(Debug, Clone)]
pub struct DebugInfo {
    pub variables: Vec<Symbol>,
    /// Persistence follows the declaration's qualified path. A private FB
    /// member never becomes a public debug variable through this table.
    pub retained: Vec<RetainSlot>,
    pub source_files: Arc<[Source]>,
    pub line_map: Vec<(Pc, Span)>,
}
impl DebugInfo {
    pub fn var(&self, slot: u16) -> Option<&Symbol> {
        // Public scalar declarations often occupy the first cells.
        // Aggregates, temporaries and private fields can introduce gaps.
        if let Some(v) = self.variables.get(slot as usize).filter(|v| v.slot == slot) {
            return Some(v);
        }
        self.variables
            .binary_search_by_key(&slot, |v| v.slot)
            .ok()
            .map(|i| &self.variables[i])
    }
    pub fn location(&self, pc: Pc) -> Option<(&str, usize, usize)> {
        let frame = self.frame(pc)?;
        Some((frame.path, frame.line as usize, frame.column as usize))
    }

    pub(crate) fn frame(&self, pc: Pc) -> Option<StackFrame<'_>> {
        let idx = self
            .line_map
            .partition_point(|(p, _)| *p <= pc)
            .checked_sub(1)?;
        let span = self.line_map[idx].1;
        let file = self.source_files.iter().find(|f| f.id == span.file)?;
        let (line, column) = file.lines.coordinate(span.start);
        let at = file
            .routines
            .partition_point(|(start, _)| *start <= span.start);
        let (_, pou) = file.routines.get(at.checked_sub(1)?)?;
        Some(StackFrame {
            file: span.file,
            path: &file.path,
            pou,
            line: line + 1,
            column: column + 1,
        })
    }
}
#[derive(Debug, Clone)]
pub struct RetainSlot {
    pub path: String,
    pub slot: u16,
    pub scalar: Option<Scalar>,
    pub type_name: String,
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub type_name: std::borrow::Cow<'static, str>,
    pub slot: u16,
    pub scalar: Option<Scalar>,
    pub retain: bool,
    pub writable: bool,
    pub(crate) labels: Option<Arc<[(String, i64)]>>,
    pub(crate) text: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub(crate) struct Text {
    /// Unique owner of this buffer. Declared in strictly increasing order.
    pub slot: Reg,
    pub max: usize,
    pub initial: Vec<u16>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub low: i64,
    pub high: i64,
    pub stride: Reg,
    /// The storage type of an array element. Subranges and aggregate
    /// layouts alone do not justify narrowing a VM word.
    pub element: Option<Scalar>,
}

impl Bounds {
    /// Array layouts fit entirely in the register image. Subtract in
    /// i128 first so even a lower bound of LINT_MIN is representable.
    #[inline]
    pub fn offset(self, index: i128) -> Option<Reg> {
        if !(i128::from(self.low)..=i128::from(self.high)).contains(&index) {
            return None;
        }
        Some((index - i128::from(self.low)) as Reg * self.stride)
    }
}

/// Block operations start at the selected value in the image. An indirect
/// address is the result of a bounds-checked index calculation.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Address {
    Direct(Reg),
    Indirect(Reg),
}

impl Address {
    #[inline]
    pub fn resolve(self, cells: &[u64]) -> usize {
        match self {
            Self::Direct(slot) => slot as usize,
            Self::Indirect(ptr) => cells[ptr as usize] as usize,
        }
    }
}

/// Frozen bounds of a FOR statement. The counter itself remains live.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct Iteration {
    pub counter: Address,
    pub ty: Scalar,
    pub step: Reg,
    pub limit: Reg,
}
impl Iteration {
    #[inline]
    pub fn contains(self, value: i128, stride: i128, limit: u64) -> bool {
        let limit = self.ty.integer(limit);
        if stride < 0 {
            value >= limit
        } else {
            value <= limit
        }
    }
}

/// Three-address instructions. Type selection, pin binding and branch
/// resolution are all completed before a scan can start.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Op {
    Copy(Reg, Reg),
    CopyThree([(Reg, Reg); 3]),
    CopyBlock {
        dst: Address,
        src: Address,
        words: Reg,
        cost: Reg,
    },
    SyncBlock {
        dst: Reg,
        src: Reg,
        words: Reg,
        cursor: Reg,
    },
    ResetBlock(Reg, Reg),
    /// Deep assignment or reset of a value that owns text buffers.
    /// The source is absent for reset to the declared initial contents.
    TextBlock {
        dst: Address,
        src: Option<Address>,
        words: Reg,
    },
    Reset(Reg),
    Convert(Reg, Reg, Scalar, Scalar),
    CheckFits(Reg, Scalar, Scalar),
    Unary(Reg, Unary, Scalar, Reg),
    Binary(Reg, Calculation, Reg, Reg),
    Select(Reg, Reg, Reg, Reg),
    Jump(Pc),
    Case(Reg, u32),
    Branch {
        cond: Reg,
        when: bool,
        target: Pc,
    },
    BinaryBranch {
        op: Binary,
        ty: Scalar,
        a: Reg,
        b: Reg,
        when: bool,
        target: Pc,
    },
    Call(Pc),
    Return,
    Standard(Block, Address),
    CheckRange(Reg, Scalar, Reg),
    Offset {
        dst: Reg,
        base: Address,
        index: Reg,
        bounds: Reg,
        ty: Scalar,
        load: Option<Reg>,
    },
    Read(Reg, Reg),
    Write(Reg, Reg),
    TextCopy(Reg, Reg),
    TextReset(Reg),
    TextCompare(Reg, Binary, Reg, Reg),
    TextLen(Reg, Reg),
    TextFind(Reg, Reg, Reg),
    TextFn(Reg, TextFn, [Reg; 4]),
    ForBegin(Iteration, Pc),
    ForSum(crate::reduction::Sum),
    ForSweep(u32),
    ForNext(Iteration, Pc),
}
impl Op {
    pub(crate) fn copy_block(dst: Address, src: Address, words: Reg) -> Self {
        Self::CopyBlock {
            dst,
            src,
            words,
            cost: words,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum TextFn {
    Concat,
    Left,
    Right,
    Mid,
    Insert,
    Delete,
    Replace,
}

impl Program {
    /// Slot bindings are part of the compiled image. A monitor can retain
    /// the table after a run, but cannot replace the running program's map.
    pub fn debug(&self) -> &Arc<DebugInfo> {
        &self.debug
    }

    pub fn initial_value(&self, slot: u16) -> Option<u64> {
        self.image.initial.get(slot as usize).copied()
    }
    /// Source identity is independent of allocator addresses, HashMap order,
    /// directory location and the platform's native integer byte order.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(b"ia2-st-v1\0");
        for source in self.debug.source_files.iter() {
            h.update(&source.content_hash);
        }
        for entry in &self.schedule.entries {
            h.update(entry.as_bytes());
            h.update(&[0]);
        }
        h.update(&self.schedule.interval_us.to_le_bytes());
        h.update(&self.schedule.watchdog_us.to_le_bytes());
        h.update(&self.schedule.stop_grace.as_nanos().to_le_bytes());
        h.update(&[self.schedule.enabled as u8]);
        *h.finalize().as_bytes()
    }
}
impl Symbol {
    pub fn is_enumeration(&self) -> bool {
        self.labels.is_some()
    }

    /// Maximum UTF-16 code units to reserve in an external sample buffer.
    pub fn text_capacity(&self) -> Option<usize> {
        self.text.map(|(_, max)| max)
    }

    /// Check debug writes before any slot, force table or pulse is modified.
    /// Device samples and persisted cells have a separate raw encoding.
    pub fn encode_write(&self, value: i32) -> Result<u64, crate::Trap> {
        let ty = self
            .scalar
            .filter(|s| self.writable && !s.is_text())
            .ok_or(crate::Trap::ReadOnly)?;
        let (lo, hi) = ty.debug_range();
        let integer = ty.debug_integer(value);
        if !(lo..=hi).contains(&integer)
            || (ty == Scalar::Date && value % 86_400_000 != 0)
            || (ty == Scalar::Real && !f32::from_bits(value as u32).is_finite())
        {
            return Err(crate::Trap::OutOfRange);
        }
        Ok(match ty {
            Scalar::Lreal => f64::from(value).to_bits(),
            Scalar::Real => value as u32 as u64,
            _ => integer as u64,
        })
    }

    /// The monitor exposes values, never VM string handles or FB addresses.
    pub fn render(&self, bits: u64, text: Option<&[u16]>) -> String {
        use crate::Scalar::*;
        use std::fmt::Write;
        match self.scalar {
            Some(ty @ (Str | Wstr)) => {
                let quote = if ty == Str { '\'' } else { '"' };
                let mut s = quote.to_string();
                for &c in text.unwrap_or_default() {
                    match c {
                        9 => s.push_str("$T"),
                        10 => s.push_str("$L"),
                        12 => s.push_str("$P"),
                        13 => s.push_str("$R"),
                        32..=126 => {
                            let ch = c as u8 as char;
                            if ch == quote || ch == '$' {
                                s.push('$');
                            }
                            s.push(ch);
                        }
                        _ if ty == Str => {
                            let _ = write!(s, "${c:02X}");
                        }
                        _ => {
                            let _ = write!(s, "${c:04X}");
                        }
                    }
                }
                s.push(quote);
                s
            }
            Some(ty) => ty.render(bits),
            None => {
                let labels = self.labels.as_deref().unwrap_or_default();
                if let Ok(i) = labels.binary_search_by_key(&(bits as i64), |(_, n)| *n) {
                    let (name, n) = &labels[i];
                    format!("{name} ({n})")
                } else {
                    format!("<{}>", self.type_name)
                }
            }
        }
    }
}

impl Scalar {
    pub(crate) fn render(self, bits: u64) -> String {
        use Scalar::*;
        match self {
            Bool => {
                if bits == 0 {
                    "FALSE".into()
                } else {
                    "TRUE".into()
                }
            }
            Real => f32::from_bits(bits as u32).to_string(),
            Lreal => f64::from_bits(bits).to_string(),
            Time => format!("T#{}ms", bits as i64),
            Ltime => format!("LT#{}ns", bits as i64),
            Date => format!("D#{}", crate::literal::render_date(bits as i64)),
            Tod => format!("TOD#{}", crate::literal::render_time(bits as i64)),
            Dt => format!(
                "DT#{}-{}",
                crate::literal::render_date(bits as i64),
                crate::literal::render_time(bits as i64)
            ),
            ty if ty.is_bits() => {
                format!("16#{bits:0width$X}", width = ty.width() as usize / 4)
            }
            ty if ty.is_signed() => (bits as i64).to_string(),
            _ => bits.to_string(),
        }
    }
}
