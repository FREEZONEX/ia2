//! Standard function blocks use contiguous, private instance storage.
//! The layout below is shared between pin binding and the evaluator.
use crate::Scalar::{self, Bool, Int, Time};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Block {
    Ton,
    Tof,
    Tp,
    Rising,
    Falling,
    Sr,
    Rs,
    Ctu,
    Ctd,
    Ctud,
}
use Block::*;

type Pins = &'static [(&'static str, Scalar)];
impl Block {
    pub fn named(s: &str) -> Option<Self> {
        Some(match crate::lex::keyword(s, &mut [0; 24]) {
            "TON" => Ton,
            "TOF" => Tof,
            "TP" => Tp,
            "R_TRIG" => Rising,
            "F_TRIG" => Falling,
            "SR" => Sr,
            "RS" => Rs,
            "CTU" => Ctu,
            "CTD" => Ctd,
            "CTUD" => Ctud,
            _ => return None,
        })
    }
    /// Input pins, output pins, hidden cells.
    pub fn layout(self) -> (Pins, Pins, usize) {
        match self {
            Ton | Tof | Tp => (
                &[("IN", Bool), ("PT", Time)],
                &[("Q", Bool), ("ET", Time)],
                3,
            ),
            Rising | Falling => (&[("CLK", Bool)], &[("Q", Bool)], 1),
            Sr => (&[("S1", Bool), ("R", Bool)], &[("Q1", Bool)], 0),
            Rs => (&[("S", Bool), ("R1", Bool)], &[("Q1", Bool)], 0),
            Ctu => (
                &[("CU", Bool), ("R", Bool), ("PV", Int)],
                &[("Q", Bool), ("CV", Int)],
                1,
            ),
            Ctd => (
                &[("CD", Bool), ("LD", Bool), ("PV", Int)],
                &[("Q", Bool), ("CV", Int)],
                1,
            ),
            Ctud => (
                &[
                    ("CU", Bool),
                    ("CD", Bool),
                    ("R", Bool),
                    ("LD", Bool),
                    ("PV", Int),
                ],
                &[("QU", Bool), ("QD", Bool), ("CV", Int)],
                2,
            ),
        }
    }
    pub fn execute(self, s: &mut [u64], us: u64) {
        let active = s[0] != 0;
        match self {
            Rising | Falling => {
                s[1] = (active == (self == Rising) && s[0] != s[2]) as u64;
                s[2] = s[0];
            }
            Sr => s[2] = s[0] | (s[2] & (s[1] ^ 1)),
            Rs => s[2] = (s[0] | s[2]) & (s[1] ^ 1),
            Ton | Tof | Tp => {
                // IN, PT, Q, ET, last IN, active interval, start in microseconds.
                let prev = s[4] != 0;
                let pt = (s[1] as i64).max(0) as u64;
                if (self == Ton && !active) || (self == Tof && active) {
                    s[5] = 0;
                    s[3] = 0;
                    s[2] = (self == Tof) as u64;
                } else {
                    let start = match self {
                        Ton => !prev,
                        Tof => prev,
                        Tp => active && !prev && s[5] == 0,
                        _ => unreachable!(),
                    };
                    if start {
                        s[6] = us;
                        s[5] = 1;
                    }
                    if s[5] != 0 {
                        let elapsed = us.saturating_sub(s[6]) / 1000;
                        s[3] = elapsed.min(pt);
                        let done = elapsed >= pt;
                        s[2] = (done == (self == Ton)) as u64;
                        if done && self != Ton {
                            s[5] = 0;
                        }
                    }
                    if self == Tp && s[5] == 0 && !active {
                        s[3] = 0;
                    }
                }
                s[4] = s[0];
            }
            Ctu | Ctd => {
                let pulse = active && s[5] == 0;
                s[5] = s[0];
                let mut cv = s[4] as i16;
                if s[1] != 0 {
                    cv = if self == Ctu { 0 } else { s[2] as i16 };
                } else if pulse {
                    cv = count(cv, s[2] as i16, self == Ctu, self == Ctd);
                }
                s[3] = if self == Ctu {
                    cv >= s[2] as i16
                } else {
                    cv <= 0
                } as u64;
                s[4] = cv as u64;
            }
            Ctud => {
                let up = active && s[8] == 0;
                let down = s[1] != 0 && s[9] == 0;
                s[8] = s[0];
                s[9] = s[1];
                let cv = s[7] as i16;
                let cv = if s[2] != 0 {
                    0
                } else if s[3] != 0 {
                    s[4] as i16
                } else {
                    count(cv, s[4] as i16, up, down)
                };
                s[5] = (cv >= s[4] as i16) as u64;
                s[6] = (cv <= 0) as u64;
                s[7] = cv as u64;
            }
        }
    }
}

/// Hold at the counting limits. A change of preset affects future pulses
/// and the comparator, never the stored count until a load/reset or pulse.
fn count(cv: i16, preset: i16, up: bool, down: bool) -> i16 {
    match (up, down) {
        (true, false) if cv < preset => cv + 1,
        (false, true) if cv > 0 => cv - 1,
        _ => cv,
    }
}
