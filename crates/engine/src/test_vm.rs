//! Run transpiled ST and return the public variables by name.
use crate::CompiledProgram;
use std::collections::HashMap;
/// Compile `st` through the same analyze + codegen path the runtime uses,
/// run `rounds` scans 100 ms apart, and return every named variable's raw
/// slot value.
pub(crate) fn run_st(st: &str, rounds: u32) -> HashMap<String, i64> {
    let compiled = crate::compile(st).unwrap_or_else(|e| panic!("does not compile: {e}\n{st}"));
    run_compiled(&compiled, rounds)
}

pub(crate) fn run_compiled(compiled: &CompiledProgram, rounds: u32) -> HashMap<String, i64> {
    let mut vm = compiled.start().expect("VM starts");
    for r in 0..rounds {
        vm.run_round(u64::from(r) * 100_000).expect("scan runs");
    }
    compiled
        .debug()
        .variables
        .iter()
        .map(|v| (v.name.clone(), vm.read_variable_raw(v.slot).unwrap() as i64))
        .collect()
}
