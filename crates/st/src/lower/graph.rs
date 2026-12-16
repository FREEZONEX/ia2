//! Lower one routine at a time. A long expression in a caller never keeps
//! the Rust stack live while compiling another routine. Resolve call targets
//! and compute the longest path only after all re-used bodies are known.
use super::*;

/// Static and indexed calls can share the same layout slot, but an
/// indexed binding must load through its formal's address register.
pub(super) type Signature = (usize, Vec<(Reg, bool)>);

pub(super) struct Routine<'a> {
    record: usize,
    aliases: Vec<(Key<'a>, Binding)>,
    start: Pc,
    at: Span,
}

impl<'a> Compiler<'a> {
    pub fn root(&mut self, pou: &'a Pou<'a>, visited: &mut HashSet<Span>) -> Result<()> {
        let root = self.routine(pou, pou.kind == PouKind::Program)?;
        if pou.kind == PouKind::Function {
            self.functions.insert(pou.name.key(), root);
        }
        self.enqueue(root, vec![])?;
        let mut i = 0;
        while i < self.pending.len() {
            let job = &mut self.pending[i];
            job.start = self.code.len() as Pc;
            let record = &self.records[job.record];
            let Body::User(pou) = record.body else {
                unreachable!("only user code has a body")
            };
            let mut scope = record.fields.clone();
            if !job.aliases.is_empty() {
                let slots = Rc::make_mut(&mut scope);
                for (key, binding) in job.aliases.drain(..) {
                    slots.insert(key, binding);
                }
            }
            self.body(pou, &scope)?;
            i += 1;
        }
        if self.pending.len() > 1 || self.records[root].result.is_some() {
            let mut depths = vec![0; self.pending.len()];
            self.max_depth = depth(0, &self.pending, &self.code, &mut depths, 1)?;
            for op in &mut self.code {
                if let Op::Call(id) = op {
                    *id = self.pending[*id as usize].start;
                }
            }
        }
        // Only a successful root proves its callees were checked. Reuse
        // the work list, which has one job per specialization.
        for job in &self.pending {
            visited.insert(job.at);
        }
        Ok(())
    }

    /// A reference parameter binds directly to the caller's storage.
    /// Specialize on the ordered list of actual slots, including aliases.
    pub(super) fn enqueue(
        &mut self,
        id: usize,
        mut aliases: Vec<(Key<'a>, Binding)>,
    ) -> Result<Pc> {
        let record = &mut self.records[id];
        let Body::User(pou) = record.body else {
            unreachable!("standard blocks execute inline")
        };
        let index = self.pending.len() as Pc;
        if aliases.is_empty() {
            if let Some(entry) = record.entry {
                return Ok(entry);
            }
            record.entry = Some(index);
        } else {
            aliases.sort_unstable_by_key(|(name, _)| record.fields[name].value.slot);
            let key = (
                id,
                aliases
                    .iter()
                    .map(|(_, b)| (b.value.slot, b.ptr.is_some()))
                    .collect(),
            );
            if let Some(entry) = self.specializations.get(&key) {
                return Ok(*entry);
            }
            let count = record.fields.len();
            self.reserve_fields(self.current, count)?;
            self.specializations.insert(key, index);
        }
        self.pending.push(Routine {
            record: id,
            aliases,
            start: 0,
            at: pou.name.span,
        });
        Ok(index)
    }
}

/// An entry marked MAX is on the current path. Finished entries memoize
/// *remaining* depth, so a deeper use of the same function still counts.
fn depth(
    id: usize,
    jobs: &[Routine<'_>],
    code: &[Op],
    depths: &mut [usize],
    level: usize,
) -> Result<usize> {
    let job = &jobs[id];
    if level > MAX_DEPTH {
        return Err(Diagnostic::limit(job.at, "call nesting"));
    }
    match depths[id] {
        usize::MAX => return Err(recursive(job.at)),
        0 => depths[id] = usize::MAX,
        done => return Ok(done),
    }
    let end = jobs
        .get(id + 1)
        .map_or(code.len(), |next| next.start as usize);
    let mut height = 1;
    for op in &code[job.start as usize..end] {
        if let Op::Call(target) = op {
            let child = depth(*target as usize, jobs, code, depths, level + 1)?;
            height = height.max(1 + child);
            if height > MAX_DEPTH {
                return Err(Diagnostic::limit(job.at, "call nesting"));
            }
        }
    }
    depths[id] = height;
    Ok(height)
}
