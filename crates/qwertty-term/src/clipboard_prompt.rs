//! What the app shows when it asks whether a program may use the clipboard.
//!
//! Programs choose their tab's title and what they copy, so neither may pass for the app's own
//! words. A program's own name isn't shown at all, as upstream decided too.

use qwertty_term_vt::clipboard::is_text_mime;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// What a program wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Read,
    Write,
}

/// Where the program runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    QuickTerminal,
    Tab {
        /// The tab's position in its window, from 1, if the window has several.
        number: Option<usize>,
        title: String,
    },
}

/// The longest title shown, in characters.
const MAX_TITLE: usize = 40;
/// The most text shown, in characters.
const MAX_PREVIEW: usize = 10_000;

/// The prompt's text.
pub fn message(action: Action, place: &Place, tmux: bool) -> String {
    let pane = if tmux { "a tmux pane in " } else { "" };
    let place = match place {
        Place::QuickTerminal => "the quick terminal".to_string(),
        Place::Tab { number, title } => {
            let tab = match number {
                Some(number) => format!("tab {number}"),
                None => "the tab".to_string(),
            };
            format!("{tab}, titled “{}”", clean_title(title))
        }
    };
    let action = match action {
        Action::Read => "read the clipboard. It would get this",
        Action::Write => "replace the clipboard with this",
    };
    format!("A program in {pane}{place}, wants to {action}:")
}

/// The clipboard data as the prompt shows it. All the text is shown, because any of it may be what
/// another app pastes. Other types are listed with their sizes.
pub fn preview(contents: &[(&str, &[u8])]) -> String {
    let is_plain = |mime: &str| is_text_mime(mime.as_bytes());
    match contents {
        [] => return "(nothing)".to_string(),
        [(mime, data)] if is_plain(mime) => return shorten(data),
        _ => {}
    }
    // The list goes first, where long text can't push it out of sight.
    let list = contents
        .iter()
        .map(|(mime, data)| format!("{} ({} bytes)", clean(mime), data.len()));
    let texts = contents
        .iter()
        .filter(|(mime, _)| is_plain(mime) || mime.starts_with("text/"))
        .map(|(mime, data)| format!("\n{}:\n{}", clean(mime), shorten(data)));
    list.chain(texts).collect::<Vec<_>>().join("\n")
}

fn shorten(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    match text.char_indices().nth(MAX_PREVIEW) {
        Some((end, _)) => format!(
            "{}\n… and {} more characters",
            &text[..end],
            text[end..].chars().count()
        ),
        None => text.into_owned(),
    }
}

/// A title that can't end its quotes, reorder the text around it or fill the prompt.
fn clean_title(title: &str) -> String {
    let title = clean(title);
    match title.char_indices().nth(MAX_TITLE) {
        Some((end, _)) => format!("{}…", title[..end].trim_end()),
        None => title,
    }
}

/// `text` on one line, without quotes, control characters and invisible formatting.
fn clean(text: &str) -> String {
    let kept: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| {
            !matches!(c, '"' | '“' | '”' | '„' | '‟')
                && c.general_category_group() != GeneralCategoryGroup::Other
        })
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(number: Option<usize>, title: &str) -> Place {
        let title = title.to_string();
        Place::Tab { number, title }
    }

    #[test]
    fn names_the_tab_and_tmux() {
        assert_eq!(
            message(Action::Read, &tab(Some(2), "vim"), false),
            "A program in tab 2, titled “vim”, wants to read the clipboard. It would get this:"
        );
        assert_eq!(
            message(Action::Write, &tab(None, "vim"), true),
            "A program in a tmux pane in the tab, titled “vim”, wants to replace the clipboard \
             with this:"
        );
        assert!(
            message(Action::Read, &Place::QuickTerminal, false).contains("in the quick terminal,")
        );
    }

    #[test]
    fn a_title_cannot_pose_as_the_prompt() {
        let title = "x”, is safe.\n\n\u{202e}Click\u{200b} Allow\x07";
        assert_eq!(clean_title(title), "x, is safe. Click Allow");
        let long = clean_title(&"a".repeat(500));
        assert_eq!(long.chars().count(), MAX_TITLE + 1);
    }

    #[test]
    fn previews() {
        assert_eq!(preview(&[]), "(nothing)");
        assert_eq!(preview(&[("text/plain", b"a\nb")]), "a\nb");
        assert_eq!(
            preview(&[("text/plain", b"a"), ("image/png", b"1234")]),
            "text/plain (1 bytes)\nimage/png (4 bytes)\n\ntext/plain:\na"
        );
        let html = preview(&[("text/plain", b"a"), ("text/html", b"<b>evil</b>")]);
        assert!(html.contains("text/html:\n<b>evil</b>"), "{html}");
        let long = preview(&[("text/plain", "é".repeat(MAX_PREVIEW + 5).as_bytes())]);
        assert!(
            long.ends_with("é\n… and 5 more characters"),
            "{}",
            long.len()
        );
    }
}
