//! Human-readable explanations from the same registry as the compiler.
pub use ia2_st::problem as lookup_problem_doc;
pub fn lookup_problem_explanation(code: &str) -> Option<String> {
    lookup_problem_doc(code).map(|(body, _)| body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_p4007() {
        let (body, title) = lookup_problem_doc("P4007").expect("P4007 should exist");
        assert!(!body.is_empty());
        assert!(!title.is_empty());
        // The CLI uses this human-readable title.
        assert!(
            title.to_lowercase().contains("variable") || title.to_lowercase().contains("not"),
            "got title: {title}"
        );
    }

    #[test]
    fn unknown_code_returns_none() {
        // Pick something well outside the registry (P0–P9999).
        assert!(lookup_problem_doc("XX-INVALID").is_none());
        assert!(lookup_problem_doc("").is_none());
        assert!(lookup_problem_doc("P10000").is_none());
    }

    #[test]
    fn explanation_is_plain_text() {
        let body = lookup_problem_explanation("P4007").expect("P4007 should exist");
        // Body should NOT start with the `===` overline.
        assert!(
            !body.trim_start().starts_with('='),
            "body should have its title stripped; got start: {:?}",
            &body[..40.min(body.len())]
        );
        // And it should still contain real content — at minimum the
        // word "variable" or similar.
        assert!(body.to_lowercase().contains("variable"));
    }
}
