//! The Log tab's filter box: plain words, AND / OR / NOT, quoted phrases and regular expressions.
//!
//! Syntax (matching ignores upper and lower case):
//! - `error timeout`      both words must appear (AND; the word `AND` is optional)
//! - `error | warning`    either side (OR; `|` or the word `OR`)
//! - `-heartbeat`         the word must not appear (NOT; `NOT heartbeat` also works)
//! - `"player joined"`    a quoted phrase, spaces included
//! - `/regex/`            the text between two slashes is a regular expression

use regex::{Regex, RegexBuilder};

/// One word or phrase, with whether it must be absent.
#[derive(Debug, Clone, PartialEq)]
struct Term {
    text: String,
    negated: bool,
}

#[derive(Debug, Clone)]
pub enum Filter {
    /// Nothing typed: every line matches.
    Empty,
    /// Groups joined by OR; inside a group every term must hold.
    Terms(Vec<Vec<Term>>),
    Regex(Regex),
    /// A `/regex/` that does not compile, with the reason.
    Invalid(String),
}

impl Filter {
    pub fn parse(input: &str) -> Self {
        let input = input.trim();
        if input.is_empty() {
            return Filter::Empty;
        }
        if input.len() > 2 && input.starts_with('/') && input.ends_with('/') {
            let pattern = &input[1..input.len() - 1];
            return match RegexBuilder::new(pattern).case_insensitive(true).build() {
                Ok(re) => Filter::Regex(re),
                Err(err) => Filter::Invalid(err.to_string()),
            };
        }

        let mut groups: Vec<Vec<Term>> = vec![Vec::new()];
        let mut negate_next = false;
        for (word, quoted) in tokens(input) {
            if !quoted {
                match word.as_str() {
                    "|" | "OR" => {
                        if !groups.last().map_or(true, Vec::is_empty) {
                            groups.push(Vec::new());
                        }
                        negate_next = false;
                        continue;
                    }
                    "AND" => continue,
                    "NOT" => {
                        negate_next = true;
                        continue;
                    }
                    _ => {}
                }
            }
            let mut negated = negate_next;
            let mut text = word;
            negate_next = false;
            if !quoted && text.len() > 1 && text.starts_with('-') {
                negated = true;
                text.remove(0);
            }
            if let Some(group) = groups.last_mut() {
                group.push(Term { text, negated });
            }
        }
        groups.retain(|g| !g.is_empty());
        if groups.is_empty() {
            Filter::Empty
        } else {
            Filter::Terms(groups)
        }
    }

    /// True when the text typed is a regular expression that does not compile.
    pub fn error(&self) -> Option<&str> {
        match self {
            Filter::Invalid(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Filter::Empty | Filter::Invalid(_))
    }

    pub fn matches(&self, line: &str) -> bool {
        match self {
            Filter::Empty | Filter::Invalid(_) => true,
            Filter::Regex(re) => re.is_match(line),
            Filter::Terms(groups) => groups.iter().any(|group| {
                group
                    .iter()
                    .all(|term| contains_ignore_case(line, &term.text) != term.negated)
            }),
        }
    }
}

/// Splits on spaces; a double-quoted run is one token. Returns `(text, was_quoted)`.
fn tokens(input: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut was_quoted = false;
    for c in input.chars() {
        match c {
            '"' => {
                if in_quotes {
                    out.push((std::mem::take(&mut current), true));
                    in_quotes = false;
                } else {
                    if !current.is_empty() {
                        out.push((std::mem::take(&mut current), false));
                    }
                    in_quotes = true;
                }
                was_quoted = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    out.push((std::mem::take(&mut current), false));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push((current, in_quotes && was_quoted));
    }
    out.retain(|(text, _)| !text.is_empty());
    out
}

/// Case-insensitive "contains" without building a lowercase copy of every line each frame.
pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(filter: &str, line: &str) -> bool {
        Filter::parse(filter).matches(line)
    }

    #[test]
    fn empty_matches_everything() {
        assert!(m("", "anything"));
        assert!(m("   ", "anything"));
    }

    #[test]
    fn words_are_anded_and_ignore_case() {
        assert!(m("error timeout", "ERROR: Timeout reached"));
        assert!(!m("error timeout", "error: other"));
        assert!(m("error AND timeout", "timeout error"));
    }

    #[test]
    fn or_with_bar_or_word() {
        assert!(m("error | warning", "a warning here"));
        assert!(m("error OR warning", "an error here"));
        assert!(!m("error | warning", "all fine"));
    }

    #[test]
    fn not_with_dash_or_word() {
        assert!(!m("error -heartbeat", "error heartbeat"));
        assert!(m("error -heartbeat", "error other"));
        assert!(!m("error NOT heartbeat", "error heartbeat"));
        assert!(m("-heartbeat", "plain line"));
    }

    #[test]
    fn quotes_keep_phrases_together() {
        assert!(m("\"player joined\"", "Player Joined the game"));
        assert!(!m("\"player joined\"", "player left, joined later"));
    }

    #[test]
    fn regex_between_slashes() {
        assert!(m("/\\(E\\)|\\(F\\)/", "SCRIPT (E): bad"));
        assert!(!m("/^abc$/", "abcd"));
    }

    #[test]
    fn bad_regex_is_reported_and_shows_everything() {
        let f = Filter::parse("/(/");
        assert!(f.error().is_some());
        assert!(f.matches("anything"));
    }
}
