//! A routine knows the number of declarations, including its result,
//! before binding the first one. Search short lists directly. Keep
//! randomized hashing for larger scopes and for unknown sizes.
use super::{Binding, HashMap, Key};

#[derive(Clone)]
pub(super) enum Scope<'a> {
    Local(Vec<(Key<'a>, Binding)>),
    Indexed(HashMap<Key<'a>, Binding>),
}

impl<'a> Scope<'a> {
    pub(super) fn new() -> Self {
        Self::Indexed(HashMap::new())
    }

    pub(super) fn routine(count: usize) -> Self {
        if count <= 24 {
            Self::Local(Vec::with_capacity(count))
        } else {
            Self::Indexed(HashMap::with_capacity(count))
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Local(fields) => fields.len(),
            Self::Indexed(map) => map.len(),
        }
    }

    pub(super) fn get(&self, key: &Key<'a>) -> Option<&Binding> {
        match self {
            Self::Local(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, b)| b),
            Self::Indexed(map) => map.get(key),
        }
    }

    pub(super) fn insert(&mut self, key: Key<'a>, value: Binding) -> Option<Binding> {
        let fields = match self {
            Self::Indexed(map) => return map.insert(key, value),
            Self::Local(fields) => fields,
        };
        // An aliased pin replaces its declaration, preserving the spelling.
        if let Some((_, slot)) = fields.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(slot, value));
        }
        fields.push((key, value));
        None
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&Key<'a>, &Binding)> {
        let (fields, map) = match self {
            Self::Local(fields) => (fields.as_slice(), None),
            Self::Indexed(map) => (&[][..], Some(map)),
        };
        fields
            .iter()
            .map(|(k, v)| (k, v))
            .chain(map.into_iter().flatten())
    }
}

impl<'a> std::ops::Index<&Key<'a>> for Scope<'a> {
    type Output = Binding;
    fn index(&self, key: &Key<'a>) -> &Binding {
        self.get(key).expect("declared variable")
    }
}
