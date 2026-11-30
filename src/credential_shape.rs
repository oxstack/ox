/// Recognize values that must remain private in typed settings projections.
pub fn looks_like_credential(value: &str) -> bool {
    ["sk-", "sk_", "oc_sk_", "xox", "ghp_", "github_pat_", "aiza"]
        .iter()
        .any(|prefix| {
            value
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
}
