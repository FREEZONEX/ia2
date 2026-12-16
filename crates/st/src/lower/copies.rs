//! Prove which cells can change between aggregate assignments, across
//! all branches, routine specializations and scans. Direct stores have
//! known destinations. Only indexed scalar stores need runtime tracking.

use super::*;
use crate::changes::{sparse_limit, CopyPlan};
use std::ops::Range;
use Address::Direct;

struct Writes {
    span: Range<usize>,
    fixed: Option<Vec<Reg>>,
    indexed: bool,
}

impl Compiler<'_> {
    pub(super) fn plan_copies(&mut self) -> Box<[CopyPlan]> {
        // Inspect the original destinations before narrowing any of
        // them. Bound total analysis even with many assignments.
        let mut remaining = 4 * self.initial.len() + self.code.len();
        let mut copies = Vec::new();
        let mut plans = Vec::new();
        for (pc, &candidate) in self.code.iter().enumerate() {
            let Op::CopyBlock {
                dst: Direct(dst),
                src: Direct(src),
                words,
                cost,
            } = candidate
            else {
                continue;
            };
            // Preserve full memmove semantics for aliases.
            if words < 64 || dst.abs_diff(src) < words {
                continue;
            }
            let len = usize::from(words);
            let work = self.code.len() + self.variables.len() + self.retained.len() + len;
            if work > remaining {
                break;
            }
            remaining -= work;
            let (s, d) = (usize::from(src), usize::from(dst));
            let Some(Writes {
                span: mut dirty,
                fixed,
                indexed,
            }) = self.other_writes(pc, s, d, words)
            else {
                break;
            };
            let equal_defaults = self.initial.same(s, d, len);
            // An unchanged cell outside this span needs the same initial
            // value on both sides, including the very first assignment.
            if !indexed && !equal_defaults {
                dirty.start = (0..dirty.start)
                    .find(|&i| self.initial[s + i] != self.initial[d + i])
                    .unwrap_or(dirty.start);
                dirty.end = (dirty.end..len)
                    .rfind(|&i| self.initial[s + i] != self.initial[d + i])
                    .map_or(dirty.end, |i| i + 1);
            }
            // A pair of fixed writes far apart should not cause a whole
            // buffer copy on every scan. Always refresh those addresses,
            // plus any indexed writes since this instruction last ran.
            if let Some(mut fixed) = fixed {
                fixed.sort_unstable();
                fixed.dedup();
                if indexed || dirty.len() > (fixed.len() * 12).max(128) {
                    plans.push((
                        pc,
                        Op::SyncBlock {
                            dst,
                            src,
                            words,
                            cursor: copies.len() as Reg,
                        },
                    ));
                    copies.push(CopyPlan {
                        equal_defaults,
                        fixed: fixed.into_boxed_slice(),
                    });
                    continue;
                }
            }
            if indexed {
                continue;
            }
            // Keep the original PC and instruction charge even when
            // the entire payload can be omitted.
            let offset = dirty.start as Reg;
            plans.push((
                pc,
                Op::CopyBlock {
                    dst: Direct(dst + offset),
                    src: Direct(src + offset),
                    words: dirty.len() as Reg,
                    cost,
                },
            ));
        }
        for (pc, op) in plans {
            self.code[pc] = op;
        }
        copies.into_boxed_slice()
    }

    /// Only replace the first instruction. A branch into the middle of a
    /// group still executes the original suffix. Keep every register write
    /// in order, including the address used by a following indexed load.
    pub(super) fn pack_instructions(&mut self) {
        let mut pc = 0;
        while pc < self.code.len() {
            pc += match &mut self.code[pc..] {
                [Op::Offset { dst, load, .. }, Op::Read(out, ptr), ..] if dst == ptr => {
                    *load = Some(*out);
                    2
                }
                [Op::Copy(a, b), Op::Copy(c, d), Op::Copy(e, f), ..] => {
                    self.code[pc] = Op::CopyThree([(*a, *b), (*c, *d), (*e, *f)]);
                    3
                }
                _ => 1,
            };
        }
    }

    // Bound the part of either operand that another operation can
    // change. Offsets are relative to the start of the copy. A dynamic
    // scalar store can target either operand and needs the VM journal.
    fn other_writes(&self, pc: usize, s: usize, d: usize, words: Reg) -> Option<Writes> {
        let len = usize::from(words);
        let mut indexed = false;
        let mut dirty = len..0;
        let mut fixed = (len >= 256).then(Vec::new);
        let mut include = |at: Reg, width: usize| {
            let from = usize::from(at);
            for base in [s, d] {
                let start = base.max(from);
                let end = (from + width).min(base + len);
                if start < end {
                    dirty.start = dirty.start.min(start - base);
                    dirty.end = dirty.end.max(end - base);
                    if let Some(slots) = &mut fixed {
                        // Bound both expansion and sorting. On excess,
                        // keep only the conservative enclosing interval.
                        // Starting a journal for a mix of indexed and
                        // fixed writes costs more than copying a small row.
                        if len < 512 || slots.len() + (end - start) > sparse_limit(words) {
                            fixed = None;
                        } else {
                            slots.extend((start - base) as Reg..(end - base) as Reg);
                        }
                    }
                }
            }
        };
        for v in self.variables.iter().filter(|v| v.writable) {
            include(v.slot, 1);
        }
        for v in &self.retained {
            include(v.slot, 1);
        }
        for (other, &op) in self.code.iter().enumerate() {
            if other == pc {
                continue;
            }
            use Op::*;
            let (at, len) = match op {
                Copy(d, _)
                | Reset(d)
                | Convert(d, ..)
                | Unary(d, ..)
                | Binary(d, ..)
                | Select(d, ..)
                | Read(d, _)
                | Offset { dst: d, load: None, .. }
                | TextCompare(d, ..)
                | TextLen(d, _)
                | TextFind(d, ..)
                | ForNext(
                    Iteration {
                        counter: Direct(d), ..
                    },
                    _,
                ) => (d, 1),
                ResetBlock(d, words)
                | TextBlock {
                    dst: Direct(d),
                    words,
                    ..
                }
                | CopyBlock {
                    dst: Direct(d),
                    words,
                    ..
                } => (d, words as usize),
                Standard(block, Direct(d)) => {
                    let (inputs, outputs, hidden) = block.layout();
                    (d, inputs.len() + outputs.len() + hidden)
                }
                Write(..) => {
                    indexed = true;
                    continue;
                }
                // The runtime log covers individual elements only.
                ForNext(
                    Iteration {
                        counter: Address::Indirect(_),
                        ..
                    },
                    _,
                )
                | Standard(_, Address::Indirect(_))
                | TextBlock {
                    dst: Address::Indirect(_),
                    ..
                }
                | CopyThree(..)
                | Offset { load: Some(_), .. }
                | SyncBlock { .. }
                | CopyBlock {
                    dst: Address::Indirect(_),
                    ..
                } => return None,
                // Text instructions modify a separate arena, not the handles.
                TextCopy(..)
                | TextReset(_)
                | TextFn(..)
                | Jump(_)
                | Case(..)
                | Branch { .. }
                | BinaryBranch { .. }
                | Call(_)
                | Return
                | CheckFits(..)
                | CheckRange(..)
                // Loop optimizations keep the stores and back edge in the
                // instruction stream, so both writers are counted there.
                | ForSweep(..)
                | ForSum(..)
                | ForBegin(..) => continue,
            };
            include(at, len);
        }
        Some(Writes {
            span: dirty,
            fixed,
            indexed,
        })
    }
}
