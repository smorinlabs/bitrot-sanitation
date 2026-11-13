//! P01-TS05: every FR/NFR requirement ID appears in design §17.
use std::collections::BTreeSet;

fn read(rel: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel))
        .expect("read repo document")
}

/// First-column IDs of table rows that start with `| FR-` or `| NFR-`.
fn row_ids(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("| "))
        .filter(|rest| rest.starts_with("FR-") || rest.starts_with("NFR-"))
        .filter_map(|rest| rest.split(" |").next())
        .map(|id| id.trim().to_owned())
        .collect()
}

fn section_17(design: &str) -> &str {
    let start = design.find("\n## 17.").expect("design has §17");
    let rest = &design[start + 1..];
    let end = rest[1..].find("\n## ").map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

#[test]
fn every_requirement_is_traced_in_design_17() {
    let requirements = row_ids(&read("docs/requirements.md"));
    assert!(
        requirements.len() >= 90,
        "parsed only {} requirement IDs",
        requirements.len()
    );
    let traced = row_ids(section_17(&read("docs/design.md")));
    let missing: Vec<_> = requirements.difference(&traced).collect();
    assert!(missing.is_empty(), "missing from design §17: {missing:?}");
}
