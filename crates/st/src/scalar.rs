//! Canonical VM slots. Narrow signed values are sign extended, REAL stores
//! its f32 bits in the low half. Integer operators wrap at the declared width.
use crate::{
    literal::{valid_instant, DAY_MS},
    Trap,
};

macro_rules! scalars {
    ($($ty:ident = $name:literal $(| $alias:literal)*),*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Scalar { $($ty,)* }
        impl Scalar {
            pub(crate) const SPELLINGS: &'static [&'static str] = &[$($name, $($alias,)*)*];
            pub fn from_name(s: &str) -> Option<Self> {
                // Snapshot type names are already canonical.
                Self::from_keyword(s).or_else(|| Self::from_keyword(crate::lex::keyword(s, &mut [0; 24])))
            }

            fn from_keyword(s: &str) -> Option<Self> {
                Some(match s {
                    $($name $(| $alias)* => Self::$ty,)*
                    _ => return None,
                })
            }

            pub fn name(self) -> &'static str {
                match self { $(Self::$ty => $name,)* }
            }
        }
    }
}
scalars! {
    Bool="BOOL", Int="INT", Dint="DINT", Real="REAL", Lreal="LREAL", Word="WORD",
    Sint="SINT", Lint="LINT", Usint="USINT", Uint="UINT", Udint="UDINT", Ulint="ULINT",
    Byte="BYTE", Dword="DWORD", Lword="LWORD", Time="TIME", Ltime="LTIME",
    Date="DATE", Tod="TOD" | "TIME_OF_DAY", Dt="DT" | "DATE_AND_TIME",
    Str="STRING", Wstr="WSTRING"
}
use Scalar::*;

/// A raw public slot decoded for telemetry. Preserve signedness and all 64
/// integer bits until a numeric consumer explicitly requests floating point.
#[derive(Clone, Copy, Debug)]
pub enum ScalarValue {
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    Float(f64),
}

impl ScalarValue {
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Bool(v) => u8::from(v) as f64,
            Self::Signed(v) => v as f64,
            Self::Unsigned(v) => v as f64,
            Self::Float(v) => v,
        }
    }
}

/// Only new computation results pass through these encoders. A raw
/// sample, assignment or recovery preserves the original payload.
#[inline(always)]
pub(crate) fn real_bits(x: f32) -> u64 {
    u64::from(if x.is_nan() { 0x7fc0_0000 } else { x.to_bits() })
}

impl Scalar {
    pub fn decode(self, bits: u64) -> Option<ScalarValue> {
        Some(match self {
            Bool => ScalarValue::Bool(bits != 0),
            Real | Lreal => ScalarValue::Float(self.float(bits)),
            Date | Dt | Tod | Str | Wstr => return None,
            _ if self.is_signed() => ScalarValue::Signed(self.normalize(bits) as i64),
            _ => ScalarValue::Unsigned(self.normalize(bits)),
        })
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Sint | Int | Dint | Lint | Time | Ltime | Date | Dt)
    }
    pub fn is_integer(self) -> bool {
        matches!(
            self,
            Sint | Int | Dint | Lint | Usint | Uint | Udint | Ulint
        )
    }
    pub fn is_float(self) -> bool {
        matches!(self, Real | Lreal)
    }
    pub fn is_bits(self) -> bool {
        matches!(self, Byte | Word | Dword | Lword)
    }
    pub fn is_text(self) -> bool {
        matches!(self, Str | Wstr)
    }
    pub fn is_persistent(self) -> bool {
        self == Bool || self.is_number() || self.is_bits()
    }
    /// Schema 3 stores an unsigned decimal word. Earlier runtimes could
    /// sign-extend a packed i32 (notably DWORD, UDINT and REAL). Admit that
    /// exact representation as well as zero extension, never arbitrary
    /// excess bits. Return the canonical value for the current VM.
    pub fn retained_bits(self, bits: u64) -> Option<u64> {
        if !self.is_persistent() {
            return None;
        }
        let value = self.normalize(bits);
        let raw = self.width() == 64 || bits < 1u64 << self.width();
        let legacy = self.width() == 32 && bits == bits as i32 as u64;
        (raw || value == bits || legacy).then_some(value)
    }
    pub fn is_number(self) -> bool {
        self.is_integer() || self.is_float()
    }
    pub fn width(self) -> u32 {
        match self {
            Bool => 1,
            Sint | Usint | Byte => 8,
            Int | Uint | Word => 16,
            Dint | Udint | Dword | Real => 32,
            _ => 64,
        }
    }
    /// Numeric subset accessible through IA2's signed 32-bit debug API.
    /// REAL travels as packed f32, LREAL as an integer converted by value.
    /// UDINT and DWORD use all 32 bits as unsigned values.
    pub fn debug_range(self) -> (i64, i64) {
        match self {
            Bool => (0, 1),
            Sint => (i8::MIN.into(), i8::MAX.into()),
            Int => (i16::MIN.into(), i16::MAX.into()),
            Usint | Byte => (0, u8::MAX.into()),
            Uint | Word => (0, u16::MAX.into()),
            Udint | Dword => (0, u32::MAX.into()),
            Ulint | Lword => (0, i32::MAX.into()),
            Tod => (0, 86_399_999),
            _ => (i32::MIN.into(), i32::MAX.into()),
        }
    }
    pub fn debug_integer(self, value: i32) -> i64 {
        match self {
            Udint | Dword => i64::from(value as u32),
            _ => i64::from(value),
        }
    }
    /// Range of the ordered integer representation, including civil time.
    pub fn integer_range(self) -> (i128, i128) {
        match self {
            Tod => (0, i128::from(DAY_MS - 1)),
            Date | Dt => crate::literal::civil_range(self == Date),
            _ if self.is_signed() => {
                let bound = 1i128 << (self.width() - 1);
                (-bound, bound - 1)
            }
            _ => (0, (1i128 << self.width()) - 1),
        }
    }

    pub(crate) fn fits(self, n: i128) -> bool {
        if self.is_signed() {
            let bound = 1i128 << (self.width() - 1);
            (-bound..bound).contains(&n)
        } else {
            (0..(1i128 << self.width())).contains(&n)
        }
    }
    #[inline]
    pub(crate) fn normalize(self, bits: u64) -> u64 {
        match self {
            Bool => (bits != 0) as u64,
            Sint => bits as i8 as u64,
            Int => bits as i16 as u64,
            Dint => bits as i32 as u64,
            Byte | Usint => bits as u8 as u64,
            Word | Uint => bits as u16 as u64,
            Dword | Udint | Real => bits as u32 as u64,
            _ => bits,
        }
    }
    pub(crate) fn integer(self, bits: u64) -> i128 {
        if self.is_signed() {
            bits as i64 as i128
        } else {
            bits as i128
        }
    }
    pub(crate) fn float(self, bits: u64) -> f64 {
        match self {
            Real => f32::from_bits(bits as u32) as f64,
            Lreal => f64::from_bits(bits),
            _ if self.is_signed() => bits as i64 as f64,
            _ => bits as f64,
        }
    }
    #[inline(always)]
    pub(crate) fn float_bits(self, n: f64) -> u64 {
        if self == Real {
            real_bits(n as f32)
        } else if n.is_nan() {
            0x7ff8_0000_0000_0000
        } else {
            n.to_bits()
        }
    }
    /// Explicit conversions preserve civil dates (whole days) and the
    /// time-of-day domain. Missing date information cannot be guessed.
    pub(crate) fn can_convert(self, to: Self) -> bool {
        if self == to {
            return true;
        }
        match (self, to) {
            (Dt, Date | Tod) | (Date, Dt) | (Tod, Time) | (Time, Tod) => true,
            (Date | Dt | Tod, _) => to.is_integer() || to.is_bits(),
            (_, Date | Dt | Tod) => self.is_integer() || self.is_bits(),
            _ => !self.is_text() && !to.is_text(),
        }
    }

    pub(crate) fn civil_bits(self, value: i64) -> Result<u64, Trap> {
        let valid = match self {
            Tod => (0..DAY_MS).contains(&value),
            Dt => valid_instant(value),
            Date => valid_instant(value) && value % DAY_MS == 0,
            _ => true,
        };
        valid.then_some(value as u64).ok_or(Trap::OutOfRange)
    }

    pub(crate) fn convert(self, bits: u64, to: Self) -> Result<u64, Trap> {
        if self == to {
            return Ok(bits);
        }
        if matches!(to, Date | Dt | Tod) {
            let ms = i64::try_from(self.integer(bits)).map_err(|_| Trap::OutOfRange)?;
            let value = match (self, to) {
                (Dt, Date) => ms
                    .div_euclid(DAY_MS)
                    .checked_mul(DAY_MS)
                    .ok_or(Trap::OutOfRange)?,
                (Dt, Tod) => ms.rem_euclid(DAY_MS),
                _ => ms,
            };
            return to.civil_bits(value);
        }
        if to.is_float() {
            if to == Real && !self.is_float() {
                let n = if self.is_signed() {
                    bits as i64 as f32
                } else {
                    bits as f32
                };
                return Ok(n.to_bits() as u64);
            }
            let n = self.float(bits);
            let converted = to.float_bits(n);
            if n.is_finite() && !to.float(converted).is_finite() {
                return Err(Trap::OutOfRange);
            }
            return Ok(converted);
        }
        if self.is_float() {
            let n = self.float(bits);
            if !n.is_finite() {
                return Err(Trap::OutOfRange);
            }
            // Boolean conversion tests the operand before integer rounding.
            if to == Bool {
                return Ok(u64::from(n != 0.0));
            }
            let rounded = n.round_ties_even() as i128;
            if !to.fits(rounded) {
                return Err(Trap::OutOfRange);
            }
            return Ok(rounded as u64);
        }
        if self == Time && to == Ltime {
            return (bits as i64)
                .checked_mul(1_000_000)
                .map(|v| v as u64)
                .ok_or(Trap::OutOfRange);
        }
        if self == Ltime && to == Time {
            return Ok(((bits as i64) / 1_000_000) as u64);
        }
        Ok(to.normalize(bits))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unary {
    Neg,
    Not,
    Abs,
    Sqrt,
    Ln,
    Log,
    Exp,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Trunc,
    Floor,
    Ceil,
    Round,
}
impl Unary {
    #[inline]
    pub(crate) fn eval(self, ty: Scalar, x: u64) -> Result<u64, Trap> {
        if self == Unary::Not && ty == Bool {
            return Ok(u64::from(x == 0));
        }
        self.general(ty, x)
    }

    fn general(self, ty: Scalar, x: u64) -> Result<u64, Trap> {
        use Unary::*;
        if ty.is_float() {
            let v = ty.float(x);
            let n = match self {
                Neg => -v,
                Abs => v.abs(),
                Sqrt => v.sqrt(),
                Ln => fpmath::ln(v),
                Log => fpmath::log10(v),
                Exp => fpmath::exp(v),
                Sin => fpmath::sin(v),
                Cos => fpmath::cos(v),
                Tan => fpmath::tan(v),
                Asin => fpmath::asin(v),
                Acos => fpmath::acos(v),
                Atan => fpmath::atan(v),
                Trunc => v.trunc(),
                Floor => v.floor(),
                Ceil => v.ceil(),
                Round => v.round_ties_even(),
                Not => return Err(Trap::InvalidOperation),
            };
            return Ok(ty.float_bits(n));
        }
        Ok(ty.normalize(match self {
            Neg => x.wrapping_neg(),
            Not => !x,
            Abs if ty.is_signed() => (x as i64).wrapping_abs() as u64,
            Abs => x,
            _ => return Err(Trap::InvalidOperation),
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Rol,
    Ror,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Min,
    Max,
}
impl Binary {
    pub(crate) fn comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Gt | Self::Le | Self::Ge
        )
    }
    #[inline(always)]
    pub(crate) fn compare<T: PartialOrd>(self, a: T, b: T) -> bool {
        match self {
            Self::Eq => a == b,
            Self::Ne => a != b,
            Self::Lt => a < b,
            Self::Le => a <= b,
            Self::Gt => a > b,
            Self::Ge => a >= b,
            _ => unreachable!("only comparisons resolve here"),
        }
    }
    #[inline(always)]
    pub(crate) fn test(self, ty: Scalar, x: u64, y: u64) -> bool {
        match ty {
            Real => self.compare(f32::from_bits(x as u32), f32::from_bits(y as u32)),
            Lreal => self.compare(f64::from_bits(x), f64::from_bits(y)),
            _ if ty.is_signed() => self.compare(x as i64, y as i64),
            _ => self.compare(x, y),
        }
    }
    #[inline(always)]
    pub(crate) fn eval(self, ty: Scalar, x: u64, y: u64) -> Result<u64, Trap> {
        use Binary::*;
        if self.comparison() {
            return Ok(self.test(ty, x, y) as u64);
        }
        if ty.is_float() {
            macro_rules! real {
                ($a:expr,$b:expr) => {{
                    let (a, b) = ($a, $b);
                    match self {
                        Add => a + b,
                        Sub => a - b,
                        Mul => a * b,
                        Div if b == 0.0 => return Err(Trap::DivideByZero),
                        Div => a / b,
                        Pow if a == 0.0 && b < 0.0 => return Err(Trap::DivideByZero),
                        Pow => fpmath::pow(f64::from(a), f64::from(b)) as _,
                        // Equal numbers can differ in their zero sign. Order
                        // -0 before +0 while ignoring a single NaN as usual.
                        Min | Max if a == b => {
                            if a.is_sign_negative() == (self == Min) {
                                a
                            } else {
                                b
                            }
                        }
                        Min => a.min(b),
                        Max => a.max(b),
                        _ => return Err(Trap::InvalidOperation),
                    }
                }};
            }
            return Ok(if ty == Real {
                real_bits(real!(f32::from_bits(x as u32), f32::from_bits(y as u32)))
            } else {
                Lreal.float_bits(real!(f64::from_bits(x), f64::from_bits(y)))
            });
        }
        let signed = ty.is_signed();
        let (a, b) = (x as i64, y as i64);
        let v = match self {
            Add | Sub if matches!(ty, Dt | Tod | Time | Ltime) => {
                let next = if self == Add {
                    a as i128 + b as i128
                } else {
                    a as i128 - b as i128
                };
                if ty == Tod {
                    return Ok(next.rem_euclid(DAY_MS as i128) as u64);
                }
                return ty.civil_bits(i64::try_from(next).map_err(|_| Trap::OutOfRange)?);
            }
            Add => x.wrapping_add(y),
            Sub => x.wrapping_sub(y),
            Mul => x.wrapping_mul(y),
            Div | Mod if y == 0 => return Err(Trap::DivideByZero),
            Div if signed => a.wrapping_div(b) as u64,
            Div => x / y,
            Mod if signed => a.wrapping_rem(b) as u64,
            Mod => x % y,
            Pow if signed && b < 0 => return Err(Trap::OutOfRange),
            Pow => power(x, y),
            And => x & y,
            Or => x | y,
            Xor => x ^ y,
            Shl | Shr if y >= ty.width() as u64 => 0,
            Shl => x << y,
            Shr => x >> y,
            Rol | Ror => {
                let n = ty.width() as u64;
                let k = if self == Rol { y % n } else { (n - y % n) % n };
                if k == 0 {
                    x
                } else {
                    (x << k) | (x >> (n - k))
                }
            }
            Min if signed => a.min(b) as u64,
            Max if signed => a.max(b) as u64,
            Min => x.min(y),
            Max => x.max(y),
            _ => return Err(Trap::InvalidOperation),
        };
        Ok(ty.normalize(v))
    }
}

// Integer ** preserves all exponent bits. At most 64 iterations.
fn power(mut base: u64, mut n: u64) -> u64 {
    let mut result = 1u64;
    while n != 0 {
        if n & 1 != 0 {
            result = result.wrapping_mul(base);
        }
        n >>= 1;
        base = base.wrapping_mul(base);
    }
    result
}

/// Select the common operand combinations once while lowering. Both
/// constant folding and execution still use the same scalar operators.
macro_rules! calculations {
    ($($name:ident: $op:ident $ty:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Calculation {
            $($name,)+
            General(Binary, Scalar),
        }
        impl Calculation {
            pub fn new(op: Binary, ty: Scalar) -> Self {
                match (op, ty) {
                    $((Binary::$op, Scalar::$ty) => Self::$name,)+
                    _ => Self::General(op, ty),
                }
            }
            pub fn parts(self) -> (Binary, Scalar) {
                match self {
                    $(Self::$name => (Binary::$op, Scalar::$ty),)+
                    Self::General(op, ty) => (op, ty),
                }
            }
            #[inline(always)]
            pub fn eval(self, x:u64, y:u64) -> Result<u64, Trap> {
                match self {
                    $(Self::$name => Binary::$op.eval(Scalar::$ty,x,y),)+
                    Self::General(op,ty) => op.eval(ty,x,y),
                }
            }
        }
    }
}

calculations! {
    AddF32: Add Real, SubF32: Sub Real, MulF32: Mul Real, DivF32: Div Real,
    AddF64: Add Lreal, SubF64: Sub Lreal, MulF64: Mul Lreal, DivF64: Div Lreal,
    AddI32: Add Dint, SubI32: Sub Dint, MulI32: Mul Dint, DivI32: Div Dint, ModI32: Mod Dint,
    AddI16: Add Int, SubI16: Sub Int, MulI16: Mul Int, DivI16: Div Int,
    And: And Bool, Or: Or Bool,
}
