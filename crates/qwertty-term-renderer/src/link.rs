//! Regex URL detection for R7 clickable links (slice 2).
//!
//! Upstream detects non-OSC8 links by matching a URL regex over the visible
//! grid text (`config/url.zig` + `renderer/link.zig`). That regex relies on
//! Oniguruma look-behind/look-ahead (`(?<![,.])`, `(?=…\.)`) to strip trailing
//! sentence punctuation and balance parentheses — features the Rust `regex`
//! crate does not support. So this is a **documented deviation**: we match a
//! simpler scheme-anchored pattern and reproduce the two load-bearing trimming
//! heuristics (from `url.zig`'s doc comment) in post-processing:
//!
//! 1. A URL does not end with `.`, `,`, or `:` (sentence punctuation).
//! 2. A trailing `)` is dropped unless the span holds an unmatched `(` — so
//!    `https://en.wikipedia.org/wiki/Rust_(video_game)` keeps its parens but
//!    `(https://example.com)` does not.
//!
//! This finds the common cases (schemed URLs, `mailto:`/`tel:` and friends);
//! the many pathological cases upstream also punts on are out of scope. Detected
//! spans feed the same hover-underline path as OSC8 links (slice 1).

use qwertty_term_vt::snapshot::SnapshotCell;
use regex::Regex;
use std::ops::Range;
use std::sync::OnceLock;

/// The URL matcher. Scheme-anchored so we never match bare words:
/// `scheme://…` for the network schemes, or `scheme:…` for the flat ones
/// (`mailto:`, `tel:`, `news:`, `magnet:`). The trailing class is upstream's
/// `scheme_url_chars` minus the look-around trimming, which we do afterwards.
fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?xi)
            \b
            (?:
                (?: https? | ftp | ssh | git | file | ipfs | ipns | gemini | gopher ) ://
              | (?: mailto | tel | news | magnet ) :
            )
            [\w\-.~:/?\#@!$&*+,;=%]+
            # optional trailing bracketed word, e.g. Wikipedia's
            # `/Rust_(video_game)` — mirrors url.zig's bracketed-word suffix so a
            # balanced inner paren stays part of the URL.
            (?: [(\[] \w* [)\]] )?
            ",
        )
        .expect("URL regex compiles")
    })
}

/// Find every URL span in `line`, as byte ranges into `line`, with the
/// trailing-punctuation and parenthesis heuristics applied. Ranges are
/// non-overlapping and left-to-right. Callers map byte offsets to grid cells.
#[must_use]
pub fn find_urls(line: &str) -> Vec<Range<usize>> {
    let re = url_regex();
    let mut out = Vec::new();
    for m in re.find_iter(line) {
        let start = m.start();
        let mut end = m.end();
        // Trim trailing sentence punctuation / unbalanced close-paren.
        while end > start {
            let span = &line[start..end];
            match span.as_bytes()[span.len() - 1] {
                b',' | b'.' | b':' => end -= 1,
                b')' => {
                    let opens = span.bytes().filter(|&c| c == b'(').count();
                    let closes = span.bytes().filter(|&c| c == b')').count();
                    if opens < closes {
                        end -= 1;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        // A scheme alone (e.g. "https://" then trimmed to nothing meaningful)
        // is still a valid span start; keep anything past the scheme colon.
        if end > start {
            out.push(start..end);
        }
    }
    out
}

/// Whether `col`-th byte offset falls inside any detected URL on `line`.
/// Convenience for hover hit-testing once byte offsets are mapped to cells.
#[must_use]
pub fn url_span_at(line: &str, byte_offset: usize) -> Option<Range<usize>> {
    find_urls(line)
        .into_iter()
        .find(|r| r.contains(&byte_offset))
}

/// A URL found in the text of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridUrl {
    pub text: String,
    /// The columns that it covers in each of its rows, from top to bottom.
    pub spans: Vec<(usize, Range<usize>)>,
}

/// The URL that covers the cell at `col` in `row`, which can go on over several rows.
///
/// `cells` returns the cells of each of the `rows` rows, and `wrapped` whether the text of a row
/// goes on in the next one. Upstream joins wrapped rows in the same way (`renderer/link.zig:88`
/// for the underline, `Surface.zig:4553` for a click).
#[must_use]
pub fn url_at<'a>(
    rows: usize,
    cells: impl Fn(usize) -> &'a [SnapshotCell],
    wrapped: impl Fn(usize) -> bool,
    col: usize,
    row: usize,
) -> Option<GridUrl> {
    if row >= rows || col >= cells(row).len() {
        return None;
    }
    let mut first = row;
    while first > 0 && wrapped(first - 1) {
        first -= 1;
    }
    let mut last = row;
    while last + 1 < rows && wrapped(last) {
        last += 1;
    }

    let mut text = String::new();
    // Where each cell's text starts, and the cell's row and column. The second half of a wide
    // character has the same start as the first, and so belongs to the same URL.
    let mut starts: Vec<(usize, usize, usize)> = Vec::new();
    let mut hovered = None;
    for y in first..=last {
        let mut start = text.len();
        for (x, cell) in cells(y).iter().enumerate() {
            if !cell.is_spacer() {
                start = text.len();
                text.push(cell.ch);
                text.extend(&cell.combining);
            } else if x + 1 == cells(y).len() && x > 0 && !cells(y)[x - 1].is_wide() {
                // The column left empty because the wide character after it didn't fit.
                continue;
            }
            starts.push((start, y, x));
            if (x, y) == (col, row) {
                hovered = Some(start);
            }
        }
    }

    let url = url_span_at(&text, hovered?)?;
    let mut spans: Vec<(usize, Range<usize>)> = Vec::new();
    for (_, y, x) in starts.into_iter().filter(|(start, ..)| url.contains(start)) {
        match spans.last_mut() {
            Some((row, cols)) if *row == y => cols.end = x + 1,
            _ => spans.push((y, x..x + 1)),
        }
    }
    Some(GridUrl {
        text: text[url].to_string(),
        spans,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qwertty_term_vt::snapshot::SnapshotRow;
    use qwertty_term_vt::stream::{Stream, TerminalHandler};
    use qwertty_term_vt::terminal::{Options, Terminal};

    fn grid(cols: u16, output: &str) -> Vec<SnapshotRow> {
        let mut stream = Stream::new(TerminalHandler::new(
            Terminal::new(Options {
                cols,
                rows: 4,
                ..Default::default()
            })
            .unwrap(),
        ));
        stream.feed(output.as_bytes());
        stream.handler.terminal.snapshot_window(0).window
    }

    fn at(rows: &[SnapshotRow], col: usize, row: usize) -> Option<GridUrl> {
        url_at(
            rows.len(),
            |y| &rows[y].cells,
            |y| rows[y].wrapped,
            col,
            row,
        )
    }

    #[test]
    fn a_url_goes_on_over_wrapped_rows() {
        let rows = grid(10, "go http://a.test/long/path. ok");
        let url = GridUrl {
            text: "http://a.test/long/path".to_string(),
            spans: vec![(0, 3..10), (1, 0..10), (2, 0..6)],
        };
        for (col, row) in [(3, 0), (9, 0), (0, 1), (9, 1), (5, 2)] {
            assert_eq!(at(&rows, col, row).as_ref(), Some(&url), "{col}, {row}");
        }
        for (col, row) in [(0, 0), (2, 0), (6, 2), (8, 2), (0, 3), (10, 0), (0, 4)] {
            assert_eq!(at(&rows, col, row), None, "{col}, {row}");
        }
    }

    #[test]
    fn a_url_ends_with_a_row_that_does_not_wrap() {
        // The URL fills the first row exactly, but the next row is a line of its own.
        let rows = grid(10, "http://a.b\r\nnext");
        let url = at(&rows, 0, 0).unwrap();
        assert_eq!(url.text, "http://a.b");
        assert_eq!(url.spans, [(0, 0..10)]);
        assert_eq!(at(&rows, 0, 1), None);
    }

    #[test]
    fn a_url_has_both_halves_of_a_wide_character() {
        // The second wide character doesn't fit in the last column of the first row.
        let rows = grid(12, "http://a/\u{6f22}\u{5b57}/x");
        let url = GridUrl {
            text: "http://a/\u{6f22}\u{5b57}/x".to_string(),
            spans: vec![(0, 0..11), (1, 0..4)],
        };
        for (col, row) in [(9, 0), (10, 0), (0, 1), (1, 1), (3, 1)] {
            assert_eq!(at(&rows, col, row).as_ref(), Some(&url), "{col}, {row}");
        }
        assert_eq!(at(&rows, 11, 0), None);
    }

    fn spans(line: &str) -> Vec<&str> {
        find_urls(line).into_iter().map(|r| &line[r]).collect()
    }

    #[test]
    fn plain_https_url() {
        assert_eq!(
            spans("see https://example.com now"),
            ["https://example.com"]
        );
    }

    #[test]
    fn url_with_path_and_query() {
        assert_eq!(
            spans("go https://a.test/p?x=1&y=2#frag ok"),
            ["https://a.test/p?x=1&y=2#frag"]
        );
    }

    #[test]
    fn trailing_period_is_trimmed() {
        // Rule 1: a URL at the end of a sentence drops the period.
        assert_eq!(spans("visit https://example.com."), ["https://example.com"]);
        assert_eq!(spans("a https://x.io, b"), ["https://x.io"]);
    }

    #[test]
    fn parenthesized_url_drops_wrapping_paren() {
        // Rule 2: "(https://example.com)" excludes the wrapping paren...
        assert_eq!(spans("(https://example.com)"), ["https://example.com"]);
    }

    #[test]
    fn url_with_balanced_inner_parens_keeps_them() {
        // ...but a balanced inner paren stays part of the URL.
        assert_eq!(
            spans("https://en.wikipedia.org/wiki/Rust_(video_game)"),
            ["https://en.wikipedia.org/wiki/Rust_(video_game)"]
        );
    }

    #[test]
    fn flat_schemes() {
        assert_eq!(spans("mail me: mailto:a@b.test end"), ["mailto:a@b.test"]);
        assert_eq!(spans("call tel:+15551234"), ["tel:+15551234"]);
    }

    #[test]
    fn multiple_urls_on_a_line() {
        assert_eq!(
            spans("http://a.test and http://b.test"),
            ["http://a.test", "http://b.test"]
        );
    }

    #[test]
    fn no_scheme_no_match() {
        assert!(find_urls("just some example.com words").is_empty());
        assert!(find_urls("no links here at all").is_empty());
    }

    #[test]
    fn hit_test() {
        let line = "x https://example.com y";
        let inside = line.find("example").unwrap();
        assert!(url_span_at(line, inside).is_some());
        assert!(url_span_at(line, 0).is_none()); // the 'x'
    }
}
