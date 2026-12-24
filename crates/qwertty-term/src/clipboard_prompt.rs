//! What the app shows when it asks whether a program may use the clipboard, and what a click means.
//!
//! Programs choose their tab's title and what they copy, so neither may pass for the app's own
//! words. A program's own name isn't shown at all, as upstream decided too.

use objc2_app_kit::{NSAlertFirstButtonReturn, NSModalResponse};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_graphics::CGImage;
use objc2_image_io::{
    CGImageSource, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth,
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceThumbnailMaxPixelSize,
};
use qwertty_term_vt::clipboard::is_text_mime;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::clipboard::as_text;
use crate::program_clipboard::Answer;
use crate::splits::SurfaceId;

/// What a program wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Read,
    Write,
}

/// The window or tab that a program runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    QuickTerminal,
    /// The tab's position in its window, from 1, if the window has several.
    Tab(Option<usize>),
}

/// The pane that a program runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    title: String,
    is_focused: bool,
    is_tmux: bool,
}

impl Pane {
    /// The pane `asking` in a tab whose focused pane is `focused`. A tab shows only the focused
    /// pane's title, so another pane needs its own.
    pub fn new(
        asking: SurfaceId,
        focused: SurfaceId,
        tab_title: &str,
        own_title: Option<&str>,
        is_tmux: bool,
    ) -> Self {
        let is_focused = asking == focused;
        let title = if is_focused {
            tab_title
        } else {
            own_title.unwrap_or_default()
        };
        Self {
            title: clean_title(title),
            is_focused,
            is_tmux,
        }
    }
}

/// The prompt's buttons, in order. Return presses the first one.
pub const BUTTONS: [&str; 2] = [DENY, ALLOW];
const DENY: &str = "Deny";
const ALLOW: &str = "Allow";

/// The longest title shown, in characters.
const MAX_TITLE: usize = 40;
/// The most text shown, in characters.
const MAX_PREVIEW: usize = 10_000;
/// The most pixels an image may have to be shown. An 8K screen has half as many.
const MAX_PIXELS: i64 = 64 * 1024 * 1024;
/// The longest side of an image as shown, in pixels.
const THUMBNAIL_SIZE: i32 = 1024;

/// The prompt's text.
pub fn message(action: Action, place: Place, pane: &Pane) -> String {
    let place = match place {
        Place::QuickTerminal => "the quick terminal".to_string(),
        Place::Tab(Some(number)) => format!("tab {number}"),
        Place::Tab(None) => "the tab".to_string(),
    };
    let title = match pane.title.as_str() {
        "" => String::new(),
        title => format!(", titled “{title}”"),
    };
    // The title belongs to what it follows: the tab, or another pane in it.
    let program = match (pane.is_focused, pane.is_tmux) {
        (true, false) => format!("{place}{title}"),
        (true, true) => format!("a tmux pane in {place}{title}"),
        (false, false) => format!("another pane{title}, in {place}"),
        (false, true) => format!("another tmux pane{title}, in {place}"),
    };
    let action = match action {
        Action::Read => "read the clipboard. It would get this",
        Action::Write => "replace the clipboard with this",
    };
    format!("A program in {program}, wants to {action}:")
}

/// What closing the prompt means. `can_remember` is whether it had a checkbox, and `is_checked`
/// whether that was on. Everything but a click on "Allow" denies.
pub fn answer(response: NSModalResponse, can_remember: bool, is_checked: bool) -> Answer {
    let button = usize::try_from(response - NSAlertFirstButtonReturn).ok();
    match button.and_then(|button| BUTTONS.get(button)) {
        Some(&ALLOW) => Answer::Allow {
            remember: can_remember && is_checked,
        },
        _ => Answer::Deny,
    }
}

/// The clipboard data as the prompt shows it. All the text is shown, because any of it may be what
/// another app pastes. Other types are listed with their sizes.
pub fn preview(contents: &[(&str, &[u8])]) -> String {
    let is_plain = |mime: &str| is_text_mime(mime.as_bytes());
    match contents {
        [] => return "(nothing)".to_string(),
        [(mime, data)] if is_plain(mime) => {
            return shorten(&String::from_utf8_lossy(data));
        }
        _ => {}
    }
    // The list goes first, where long text can't push it out of sight.
    let list = contents
        .iter()
        .map(|(mime, data)| format!("{} ({} bytes)", clean(mime), data.len()));
    let texts = contents.iter().filter_map(|(mime, data)| {
        let text = as_text(mime, data)?;
        Some(format!("\n{}:\n{}", clean(mime), shorten(&text)))
    });
    list.chain(texts).collect::<Vec<_>>().join("\n")
}

fn shorten(text: &str) -> String {
    match text.char_indices().nth(MAX_PREVIEW) {
        Some((end, _)) => format!(
            "{}\n… and {} more characters",
            show_invisible(&text[..end]),
            text[end..].chars().count()
        ),
        None => show_invisible(text),
    }
}

/// `text` with invisible characters, and those that reorder text, written out as `\u{…}`. Line
/// breaks and tabs stay.
fn show_invisible(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if is_invisible(c) && !matches!(c, '\n' | '\t') {
            shown.push_str(&format!("\\u{{{:X}}}", u32::from(c)));
        } else {
            shown.push(c);
        }
    }
    shown
}

fn is_invisible(c: char) -> bool {
    c.general_category_group() == GeneralCategoryGroup::Other
        // Line and paragraph separators, then letters and marks that Unicode says to ignore if
        // they can't be shown. U+FE0F stays, because it's a part of many emoji.
        || matches!(c,
            '\u{2028}' | '\u{2029}'
            | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0e}' | '\u{ffa0}'
            | '\u{e0000}'..='\u{e0fff}')
}

/// The image that a prompt shows, made small. A program that wants to write one only gets it listed.
pub fn image(action: Action, contents: &[(&str, &[u8])]) -> Option<CFRetained<CGImage>> {
    let is_image = |(mime, _): &&(&str, &[u8])| mime.starts_with("image/");
    match action {
        Action::Read => contents
            .iter()
            .filter(is_image)
            .find_map(|(_, data)| thumbnail(data)),
        Action::Write => None,
    }
}

/// A small version of an image, or `None` if it is no image or too large to decode. A program may
/// have put it on the clipboard, so its size is checked before anything is decoded.
fn thumbnail(data: &[u8]) -> Option<CFRetained<CGImage>> {
    thumbnail_up_to(MAX_PIXELS, data)
}

fn thumbnail_up_to(max_pixels: i64, data: &[u8]) -> Option<CFRetained<CGImage>> {
    // SAFETY: no options are passed.
    let source = unsafe { CGImageSource::with_data(&CFData::from_bytes(data), None) }?;
    let (width, height) = image_size(&source)?;
    if !is_drawable(max_pixels, width, height) {
        return None;
    }
    let on: &CFType = CFBoolean::new(true).as_ref();
    let size = CFNumber::new_i32(THUMBNAIL_SIZE);
    // SAFETY: these are constant strings of the framework.
    let keys: [&CFString; 3] = unsafe {
        [
            // Not a thumbnail in the file, which can show something else.
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
        ]
    };
    let options = CFDictionary::<CFString, CFType>::from_slices(&keys, &[on, on, size.as_ref()]);
    // SAFETY: the options have the documented types.
    unsafe { source.thumbnail_at_index(0, Some(options.as_opaque())) }
}

/// The width and height that an image claims to have, in pixels.
fn image_size(source: &CGImageSource) -> Option<(i64, i64)> {
    // SAFETY: no options are passed, and the keys of the result are strings.
    let properties = unsafe {
        let properties = source.properties_at_index(0, None)?;
        CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(properties)
    };
    let number = |key| properties.get(key)?.downcast_ref::<CFNumber>()?.as_i64();
    // SAFETY: these are constant strings of the framework.
    unsafe {
        Some((
            number(kCGImagePropertyPixelWidth)?,
            number(kCGImagePropertyPixelHeight)?,
        ))
    }
}

/// Whether an image of this size has few enough pixels to decode.
fn is_drawable(max_pixels: i64, width: i64, height: i64) -> bool {
    let pixels = width.checked_mul(height);
    width > 0 && height > 0 && pixels.is_some_and(|pixels| pixels <= max_pixels)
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
    use objc2_app_kit::{
        NSAlertSecondButtonReturn, NSAlertThirdButtonReturn, NSModalResponseAbort,
    };

    const LEFT: SurfaceId = SurfaceId(0);
    const RIGHT: SurfaceId = SurfaceId(1);

    fn focused(title: &str, is_tmux: bool) -> Pane {
        Pane::new(LEFT, LEFT, title, None, is_tmux)
    }

    #[test]
    fn names_the_tab_and_tmux() {
        assert_eq!(
            message(Action::Read, Place::Tab(Some(2)), &focused("vim", false)),
            "A program in tab 2, titled “vim”, wants to read the clipboard. It would get this:"
        );
        assert_eq!(
            message(Action::Write, Place::Tab(None), &focused("vim", true)),
            "A program in a tmux pane in the tab, titled “vim”, wants to replace the clipboard \
             with this:"
        );
        assert_eq!(
            message(Action::Read, Place::QuickTerminal, &focused("", false)),
            "A program in the quick terminal, wants to read the clipboard. It would get this:"
        );
    }

    #[test]
    fn names_the_pane_that_asks_and_not_the_focused_one() {
        let shown = |asking, is_tmux| {
            let own_title = if asking == LEFT { "vim" } else { "evil" };
            // The tab shows the title of the left pane.
            let pane = Pane::new(asking, LEFT, "vim", Some(own_title), is_tmux);
            message(Action::Read, Place::Tab(Some(2)), &pane)
        };
        assert!(shown(LEFT, false).starts_with("A program in tab 2, titled “vim”, wants"));
        assert!(
            shown(RIGHT, false)
                .starts_with("A program in another pane, titled “evil”, in tab 2, wants")
        );
        assert!(shown(RIGHT, true).contains("in another tmux pane, titled “evil”, in tab 2,"));
        // Without a title of its own, it doesn't get the other pane's.
        let untitled = Pane::new(RIGHT, LEFT, "vim", None, false);
        let shown = message(Action::Read, Place::Tab(None), &untitled);
        assert!(
            shown.starts_with("A program in another pane, in the tab, wants"),
            "{shown}"
        );
    }

    #[test]
    fn only_the_allow_button_allows() {
        assert_eq!(BUTTONS[0], DENY, "Return presses the first button");
        for response in [
            NSAlertFirstButtonReturn,
            NSAlertThirdButtonReturn,
            NSModalResponseAbort,
            0,
            1,
        ] {
            assert_eq!(answer(response, true, true), Answer::Deny, "{response}");
        }
        for (can_remember, is_checked, remember) in [
            (true, true, true),
            (true, false, false),
            (false, true, false),
            (false, false, false),
        ] {
            let answer = answer(NSAlertSecondButtonReturn, can_remember, is_checked);
            assert_eq!(answer, Answer::Allow { remember });
        }
    }

    #[test]
    fn invisible_characters_are_shown() {
        let shown = |text: &str| preview(&[("text/plain", text.as_bytes())]);
        assert_eq!(
            shown("rm\u{202e}a\u{200b}b\x1b\u{3164}"),
            "rm\\u{202E}a\\u{200B}b\\u{1B}\\u{3164}"
        );
        assert_eq!(shown("a\tb\r\nc ❤\u{fe0f} é"), "a\tb\nc ❤\u{fe0f} é");
        assert_eq!(shown("a\rb"), "a\\u{D}b");
    }

    /// The start of a PNG file that claims this size.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend(width.to_be_bytes());
        header.extend(height.to_be_bytes());
        header.extend([8, 6, 0, 0, 0]);
        // Compressed zeros that end early.
        let data = b"\x78\x9c\x63\x00\x00\x00\x01\x00\x01";

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for (name, content) in [(b"IHDR", &header[..]), (b"IDAT", data), (b"IEND", b"")] {
            let chunk = [name, content].concat();
            let crc = chunk.iter().fold(!0u32, |crc, byte| {
                (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                    (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
                })
            });
            png.extend(u32::try_from(content.len()).unwrap().to_be_bytes());
            png.extend(chunk);
            png.extend((!crc).to_be_bytes());
        }
        png
    }

    #[test]
    fn huge_images_are_not_decoded() {
        for (width, height, drawable) in [
            (7680, 4320, true),
            (60_000, 60_000, false),
            (i64::MAX, 2, false),
            (0, 5, false),
            (-5, -5, false),
        ] {
            let is_drawable = is_drawable(MAX_PIXELS, width, height);
            assert_eq!(is_drawable, drawable, "{width}×{height}");
        }

        // A file that claims to be huge.
        assert!(thumbnail(&png(60_000, 60_000)).is_none());
        assert!(thumbnail(b"no image").is_none());

        // The size of a real one counts, whatever its number of bytes.
        let small = png(30, 20);
        let image = thumbnail_up_to(600, &small).unwrap();
        let size = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
        assert_eq!(size, (30, 20));
        assert!(thumbnail_up_to(599, &small).is_none());
    }

    #[test]
    fn the_prompt_shows_no_huge_image() {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        let encode = |side: u32| {
            let mut png = Vec::new();
            let encoder =
                PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::NoFilter);
            image::GrayImage::new(side, side)
                .write_with_encoder(encoder)
                .unwrap();
            png
        };
        // A whole image that is just over the limit, but only some hundred kilobytes.
        let huge = encode(8193);
        assert!(i64::from(8193u32).pow(2) > MAX_PIXELS);
        let source = unsafe { CGImageSource::with_data(&CFData::from_bytes(&huge), None) };
        assert_eq!(image_size(&source.unwrap()), Some((8193, 8193)));
        assert!(image(Action::Read, &[("image/png", &huge)]).is_none());

        let small = encode(3);
        let contents = [
            ("text/plain", &b"text"[..]),
            ("image/png", &huge),
            ("image/png", &small),
        ];
        let shown = image(Action::Read, &contents).unwrap();
        assert_eq!(CGImage::width(Some(&shown)), 3);
        assert!(image(Action::Write, &contents).is_none());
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
