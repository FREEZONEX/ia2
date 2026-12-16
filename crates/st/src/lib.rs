//! IA2 Structured Text. Parsing, checking, lowering and execution have no
//! knowledge of projects, devices, network services or the host scheduler.
#![forbid(unsafe_code)]
mod ast;
mod diagnostic;
mod enumeration;
mod lex;
mod navigation;
mod parse;

pub use ast::{File, Name, Pou, PouKind, Section, Variable};
pub use diagnostic::{position, problem, Diagnostic, DiagnosticData, LineIndex, Span};
pub use lex::MAX_SOURCE_BYTES;
pub use navigation::{analyze, Analysis, Declaration, DeclarationKind, Navigation};
pub use parse::parse;
mod blocks;
mod budget;
mod case;
mod changes;
mod initial;
mod literal;
mod program;
mod reduction;
mod scalar;
mod sweep;
mod text;
mod vm;
pub use budget::{run_scan, Budget, ScanOutcome};
pub use program::{DebugInfo, Program, RetainSlot, Schedule, StackFrame, Symbol};
pub use scalar::{Scalar, ScalarValue};
pub use vm::{CellWrite, RangeViolation, Trap, Vm};
mod limits;
mod link;
pub use limits::{SourceBudget, MAX_INSTANCES, MAX_PUBLIC_SYMBOLS, MAX_RETAIN_KEY_BYTES};
mod lower;
pub use link::{build, check, compile, CheckedBuffer, Library, SiblingNames, SourceCache};
pub use literal::typed_literal;
