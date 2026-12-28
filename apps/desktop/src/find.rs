//! The pattern both finds share (the editor's find bar and Find in Files):
//! plain text or a regular expression, ignoring case or not, as the macOS
//! find bars' "Contains / Regular Expression" and "Ignore Case".

use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct FindOptions {
    pub regex: bool,
    pub match_case: bool,
}

/// The query as a regex (plain text escaped). `Err` = an invalid pattern.
pub fn matcher(query: &str, opts: FindOptions) -> Result<Regex, regex::Error> {
    let pattern = if opts.regex { query.to_owned() } else { regex::escape(query) };
    RegexBuilder::new(&pattern).case_insensitive(!opts.match_case).multi_line(true).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_regex_and_case() {
        let plain = FindOptions::default();
        assert!(matcher("a.b", plain).unwrap().is_match("A.B"));
        assert!(!matcher("a.b", plain).unwrap().is_match("axb"), "plain text escapes the dot");
        let re = FindOptions { regex: true, match_case: false };
        assert!(matcher("a.b", re).unwrap().is_match("AXB"));
        assert!(matcher("^fn \\w+", re).unwrap().is_match("x\nfn main"), "^ is per line");
        assert!(!matcher("A", FindOptions { regex: false, match_case: true }).unwrap().is_match("a"));
        assert!(matcher("(", re).is_err());
    }
}
