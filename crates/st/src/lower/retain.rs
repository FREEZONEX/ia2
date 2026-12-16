//! Schema 3 stores a value under each qualified scalar path. Keep shape
//! expansion in the compiler, where register offsets and source array
//! coordinates are both known. Never serialize an aggregate's marker slot.
use super::*;

impl<'a> Compiler<'a> {
    pub(super) fn retain(&mut self, decl: &Variable<'a>, value: Value) -> Result<()> {
        let at = decl.name.span;
        if self.persistent(value.ty) {
            return self.leaves(at, value.ty, value.slot);
        }
        // Keep an unsupported declaration visible to project admission.
        // The host rejects the entire declaration before opening a writer.
        self.retained.push(RetainSlot {
            path: self.catalog.work.retain_path(at, &self.path)?,
            slot: value.slot,
            scalar: None,
            type_name: decl.type_name().to_owned(),
        });
        Ok(())
    }

    fn persistent(&self, ty: Ty) -> bool {
        match ty {
            Ty::Scalar(s) => s.is_persistent(),
            Ty::Array(id) => self.persistent(self.arrays[id].elem),
            Ty::Record(id) => {
                let r = &self.records[id];
                matches!(r.body, Body::Struct { .. })
                    && r.fields.len() != 0
                    && r.fields.iter().all(|(_, f)| self.persistent(f.value.ty))
            }
            Ty::Range(..) | Ty::Enum(..) => false,
        }
    }

    fn leaves(&mut self, at: Span, ty: Ty, slot: Reg) -> Result<()> {
        match ty {
            Ty::Scalar(s) => self.retained.push(RetainSlot {
                path: self.catalog.work.retain_path(at, &self.path)?,
                slot,
                scalar: Some(s),
                type_name: s.name().into(),
            }),
            Ty::Record(id) => {
                let r = &self.records[id];
                let base = r.owned.start;
                let fields = r.fields.clone();
                // finish() sorts all leaves by actual slot before publishing.
                for (name, field) in fields.iter() {
                    self.path.push(PathPart::Member(name.0));
                    self.leaves(at, field.value.ty, slot + (field.value.slot - base))?;
                    self.path.pop();
                }
            }
            Ty::Array(id) => {
                let row = &self.arrays[id];
                let (elem, len, dims) = (row.elem, row.len, row.coordinates.clone());
                let width = (row.words as usize - 1) / len;
                for index in 0..len {
                    self.path.push(PathPart::Element {
                        dims: dims.clone(),
                        index,
                    });
                    self.leaves(at, elem, slot + 1 + (width * index) as Reg)?;
                    self.path.pop();
                }
            }
            _ => unreachable!("only supported shapes reach slot expansion"),
        }
        Ok(())
    }
}
