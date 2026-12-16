//! Only PROGRAM instance names admit non-ASCII characters. Lowercase
//! the instance in isolation: Greek final sigma depends on the next
//! letter even across a dot. ST paths use ASCII case rules.
use std::borrow::Cow;

pub fn qualified_tag_key(instance: &str, path: &str) -> String {
    let mut key = instance.to_lowercase();
    key.push('.');
    key.push_str(path);
    key.make_ascii_lowercase();
    key
}

/// A bare ST name or a qualified runtime tag. Keep the original spelling
/// for display, diagnostics, case-sensitive alarms and audit records.
pub fn tag_key(name: &str) -> Cow<'_, str> {
    if !name.is_ascii() {
        if let Some((instance, path)) = name.split_once('.') {
            return qualified_tag_key(instance, path).into();
        }
    }
    if name.bytes().any(|c| c.is_ascii_uppercase()) {
        name.to_ascii_lowercase().into()
    } else {
        name.into()
    }
}

pub fn same_tag(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
        || ((!left.is_ascii() || !right.is_ascii()) && tag_key(left) == tag_key(right))
}
