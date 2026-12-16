use super::*;
use axum::http::HeaderMap;

#[test]
fn encoded_unicode_and_literal_percent_are_distinct_from_legacy_headers() {
    let mut headers = HeaderMap::new();
    headers.insert(PROJECT_HEADER, "a%20b".parse().unwrap());
    assert_eq!(
        parse_project_header(&headers).unwrap().as_deref(),
        Some("a%20b")
    );
    headers.insert("x-ia2-project-encoding", "percent".parse().unwrap());
    headers.insert(
        PROJECT_HEADER,
        "%E6%8E%A7%E5%88%B6%20%2520".parse().unwrap(),
    );
    assert_eq!(
        parse_project_header(&headers).unwrap().as_deref(),
        Some("控制 %20")
    );
}

#[test]
fn malformed_explicit_selectors_do_not_fall_back_to_the_active_project() {
    for (name, encoding) in [
        ("%", "percent"),
        ("%GG", "percent"),
        ("%FF", "percent"),
        ("", "percent"),
        ("main", "other"),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(PROJECT_HEADER, name.parse().unwrap());
        headers.insert("x-ia2-project-encoding", encoding.parse().unwrap());
        assert!(matches!(
            parse_project_header(&headers),
            Err(ApiError::BadRequest(_))
        ));
    }
    assert!(parse_project_header(&HeaderMap::new())
        .unwrap()
        .as_deref()
        .is_none());
}
