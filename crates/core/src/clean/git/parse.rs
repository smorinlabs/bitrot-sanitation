//! Parsers for git's porcelain output (design §6.2). Lane C1.

/// The non-empty lines of `for-each-ref --format=%(refname)` output.
#[must_use]
pub fn ref_names(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_names_skip_blank_lines() {
        assert_eq!(ref_names("refs/a\n\n refs/b \n"), ["refs/a", "refs/b"]);
    }
}
