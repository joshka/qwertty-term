//! What may differ after restoring a snapshot.
//!
//! The Rust engine sizes restored pages from what is in them, and 1.1.0 from the sizes in the
//! snapshot. So pages end at other rows, and a page grows at another time, which redraws it. That
//! is on purpose, see `docs/plans/vt-1.1/status/snapshot.md`. Everything else is still compared.

use crate::case::Difference;
use crate::hidden::PLACEMENTS;
use crate::state::Aspect;

/// Remove differences that come only from where pages end or when they grow.
pub(crate) fn remove_expected(differences: &mut Vec<Difference>) {
    // A page that ends within a wrapped line splits it when unwrapped, which cannot be told from
    // the text. The trimmed formats, compared as well, say whether pages end elsewhere.
    let moved = |d: &Difference| d.aspect == Aspect::Html && expected(d);
    let moved = differences.iter().any(moved);
    differences.retain(|d| !(expected(d) || moved && d.aspect == Aspect::Options));
}

/// Whether the difference comes only from where pages end or when they grow.
fn expected(difference: &Difference) -> bool {
    let Difference {
        aspect,
        reference,
        rust,
    } = difference;
    match aspect {
        Aspect::Dirty => same_or_redrawn(reference, rust, "full"),
        Aspect::RowIds => same_or_redrawn(reference, rust, "new"),
        // Contains the dirty rows of each view.
        Aspect::View => same_or_redrawn(reference, rust, "partial"),
        Aspect::Html | Aspect::Vt | Aspect::Extras | Aspect::Options => {
            without_page_breaks(reference) == without_page_breaks(rust)
        }
        Aspect::ImageStorage => {
            let images = |text: &str| -> Vec<String> {
                let storages = text.split("Storage {");
                let images = storages.map(|s| s.split(PLACEMENTS).next().unwrap().to_string());
                images.collect()
            };
            images(reference) == images(rust)
        }
        // A link that goes on to another page gets another number.
        Aspect::Screens => without_link_numbers(reference) == without_link_numbers(rust),
        // One bounded step compresses one page.
        Aspect::Events => {
            let pending = |text: &str| text.replace("compress pending", "compress complete");
            pending(reference) == pending(rust)
        }
        _ => false,
    }
}

/// The screens without the numbers given to links that have no ID.
fn without_link_numbers(text: &str) -> String {
    let mut after = "";
    let lines = text.lines().map(|line| {
        let number = after.ends_with("Implicit(") || line.contains(" hyperlink_implicit_id: ");
        after = line;
        if number { "(number)" } else { line }
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Whether each line is the same, or is an update in which either engine redrew it as new.
fn same_or_redrawn(reference: &str, rust: &str, redrawn: &str) -> bool {
    let (mut reference, mut rust) = (reference.lines(), rust.lines());
    loop {
        match (reference.next(), rust.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) if a.contains(redrawn) || b.contains(redrawn) => {
                // Only lines about updates start with a number and a colon.
                let update = |line: &str| {
                    let number = line.split(':').next().unwrap();
                    line.contains(':') && number.parse::<u32>().is_ok()
                };
                if !update(a) || !update(b) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Formatter output without what it writes at the end of a page: a new block in HTML, and in both
/// formats the end of a link and its start on the next page. The cells are compared with their
/// links as well.
fn without_page_breaks(text: &str) -> String {
    const BREAK: &str = "</div><div style=\"font-family: monospace; white-space: pre;\">";
    let text = without(&without(text, "<a href=", ">"), "\\e]8;", "\\e\\\\");
    let text = text.replace("</a>", "").replace(BREAK, "\n");
    // A last page of blank rows.
    text.replace("\n</div>", "</div>")
}

/// `text` without anything from a `start` to the next `end`.
fn without(text: &str, start: &str, end: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(start) {
        out.push_str(before);
        rest = after.split_once(end).map_or("", |(_, rest)| rest);
    }
    out.push_str(rest);
    out
}
