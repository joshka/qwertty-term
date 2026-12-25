//! Clipboard access with `NSPasteboard` (macOS).
//!
//! All access goes through [`pasteboard`], so that tests and smokes can't touch the user's
//! clipboard. [`read`] and [`write`] are plain text, for the user's own copy and paste. The rest serves
//! programs that use the clipboard by MIME type, as upstream's `NSPasteboard+Extension.swift`
//! does. Clipboard contents are private, so never log them.

#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use objc2::Message;
use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString};
use objc2_foundation::{NSArray, NSData, NSString, NSURL};
use objc2_uniform_type_identifiers::{UTType, UTTypeText};

use qwertty_term_vt::clipboard::is_text_mime;

const TEXT: &str = "text/plain";
const URI_LIST: &str = "text/uri-list";

/// The name of the selection clipboard. Every process of the app uses the same one.
const SELECTION_NAME: &str = "net.joshka.qwertty-term.selection";

/// The names of the private clipboards for the whole process in tests and smokes: the one that
/// stands in for the user's, and the one for selections.
fn private_names() -> Option<&'static (String, String)> {
    static NAMES: OnceLock<Option<(String, String)>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let names = std::env::vars_os().map(|(name, _)| name);
        (cfg!(test) || is_smoke(names)).then(|| (private_name(), private_name()))
    });
    names.as_ref()
}

/// The clipboard: the user's, or a private one in tests and smokes.
pub fn pasteboard() -> Retained<NSPasteboard> {
    match private_names() {
        Some((name, _)) => NSPasteboard::pasteboardWithName(&NSString::from_str(name)),
        None => NSPasteboard::generalPasteboard(),
    }
}

/// The selection clipboard, which `copy-on-select` fills. It is separate from the user's
/// clipboard, as upstream's `NSPasteboard.ghosttySelection`.
pub fn selection_pasteboard() -> Retained<NSPasteboard> {
    let name = private_names().map_or(SELECTION_NAME, |(_, name)| name);
    NSPasteboard::pasteboardWithName(&NSString::from_str(name))
}

/// A new name for a private pasteboard. The system's own unique names come from the time, so two
/// processes can get the same one.
fn private_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    format!("qwertty-term-private-{}-{count}", std::process::id())
}

/// Whether environment variables with these names start a smoke.
fn is_smoke(names: impl IntoIterator<Item = OsString>) -> bool {
    let is_smoke = |name: OsString| name.to_string_lossy().starts_with("QWERTTY_TERM_SMOKE");
    names.into_iter().any(is_smoke)
}

/// Read the clipboard's text, if any.
pub fn read() -> Option<String> {
    read_text(&pasteboard())
}

/// Whether `pasteboard` has text, which can be empty. This doesn't copy the text, unlike
/// [`read_text`].
pub fn has_text(pasteboard: &NSPasteboard) -> bool {
    // SAFETY: this is a constant of AppKit.
    let types = NSArray::from_slice(&[unsafe { NSPasteboardTypeString }]);
    pasteboard.availableTypeFromArray(&types).is_some()
}

/// Read the string contents of `pasteboard`, if any.
pub fn read_text(pasteboard: &NSPasteboard) -> Option<String> {
    let s = pasteboard.stringForType(unsafe { NSPasteboardTypeString })?;
    Some(s.to_string())
}

/// Replace the clipboard with `text`. Returns whether the write succeeded.
pub fn write(text: &str) -> bool {
    write_text(&pasteboard(), text)
}

/// Replace the contents of `pasteboard` with `text`. Returns whether the write succeeded.
pub fn write_text(pasteboard: &NSPasteboard, text: &str) -> bool {
    write_data(pasteboard, &[(TEXT, text.as_bytes())])
}

/// Replace the contents of `pasteboard` with the [`writable`] ones of these `(MIME type, data)`
/// pairs. None clears it. Returns whether the write succeeded.
pub fn write_data(pasteboard: &NSPasteboard, contents: &[(&str, &[u8])]) -> bool {
    pasteboard.clearContents();
    writable(contents).iter().fold(true, |ok, (mime, data)| {
        let data = NSData::with_bytes(data);
        type_of(mime).is_some_and(|t| pasteboard.setData_forType(Some(&data), &t)) && ok
    })
}

/// The pairs that [`write_data`] writes, so that a prompt shows these and no others. If several are
/// the same type on the pasteboard, that is the first one.
pub fn writable<'a>(contents: &[(&'a str, &'a [u8])]) -> Vec<(&'a str, &'a [u8])> {
    let mut types = Vec::new();
    let is_new = |(mime, _): &&(&str, &[u8])| {
        type_of(mime).is_some_and(|t| {
            let is_new = !types.contains(&t);
            types.push(t);
            is_new
        })
    };
    contents.iter().filter(is_new).copied().collect()
}

/// The data for a MIME type, if `pasteboard` has it. Copied files are also text (their paths,
/// escaped for a shell) and a `text/uri-list`.
pub fn read_data(pasteboard: &NSPasteboard, mime: &str) -> Option<Vec<u8>> {
    let pasteboard_type = type_of(mime)?;
    if *pasteboard_type == *unsafe { NSPasteboardTypeString } {
        let items = pasteboard.pasteboardItems()?;
        let texts: Vec<String> = items
            .iter()
            .filter_map(|item| match file_url(&item) {
                Some(url) => Some(shell_escape(&url.path()?.to_string())),
                None => {
                    let text = item.stringForType(unsafe { NSPasteboardTypeString })?;
                    Some(text.to_string())
                }
            })
            .collect();
        return (!texts.is_empty()).then(|| texts.join(" ").into_bytes());
    }
    if mime == URI_LIST {
        let items = pasteboard.pasteboardItems()?;
        let urls: String = items
            .iter()
            .filter_map(|item| Some(format!("{}\r\n", file_url(&item)?.absoluteString()?)))
            .collect();
        return (!urls.is_empty()).then(|| urls.into_bytes());
    }
    Some(pasteboard.dataForType(&pasteboard_type)?.to_vec())
}

/// The MIME types that `pasteboard` has. This doesn't read any data, because a program may see the
/// list without permission.
pub fn available_mimes(pasteboard: &NSPasteboard) -> Vec<String> {
    let types = pasteboard
        .types()
        .map(|types| types.to_vec())
        .unwrap_or_default();
    let mimes: Vec<String> = types.iter().filter_map(|t| mime_of(t)).collect();
    let has_file = types
        .iter()
        .any(|t| **t == *unsafe { NSPasteboardTypeFileURL });

    let mut result = Vec::new();
    if has_file || mimes.iter().any(|mime| mime == TEXT) {
        result.push(TEXT.to_string());
    }
    if has_file {
        result.push(URI_LIST.to_string());
    }
    for mime in mimes {
        if !result.contains(&mime) {
            result.push(mime);
        }
    }
    result
}

/// Whether programs may use this name: a MIME type or one of the usual names for text. The
/// pasteboard's own names, such as `public.utf8-plain-text`, would let a program use a type without
/// the prompt knowing it.
pub fn is_mime(name: &str) -> bool {
    let is_token = |part: &str| {
        let is_token_char = |c: char| c.is_ascii_alphanumeric() || "!#$&^_.+-".contains(c);
        !part.is_empty() && part.chars().all(is_token_char)
    };
    let essence = name.split(';').next().unwrap_or_default().trim_end();
    let mut parts = essence.split('/');
    is_text_mime(name.as_bytes())
        || (parts.next().is_some_and(is_token)
            && parts.next().is_some_and(is_token)
            && parts.next().is_none())
}

/// The pasteboard type for a MIME type, or `None` if the name [isn't one](is_mime).
fn type_of(mime: &str) -> Option<Retained<NSString>> {
    if is_text_mime(mime.as_bytes()) {
        return Some(unsafe { NSPasteboardTypeString }.retain());
    }
    let name = is_mime(mime).then(|| NSString::from_str(mime))?;
    Some(UTType::typeWithMIMEType(&name).map_or(name, |t| t.identifier()))
}

/// `data` as text, if apps would take this type for text.
pub fn as_text(mime: &str, data: &[u8]) -> Option<String> {
    let pasteboard_type = type_of(mime)?;
    // SAFETY: this is an immutable constant of the framework.
    let is_text = UTType::typeWithIdentifier(&pasteboard_type)
        .is_some_and(|t| t.conformsToType(unsafe { UTTypeText }));
    // Types that macOS doesn't know, such as `text/plain; charset=utf-8`.
    let has_text_name = mime
        .get(..5)
        .is_some_and(|start| start.eq_ignore_ascii_case("text/"));
    if !is_text && !has_text_name {
        return None;
    }
    if !pasteboard_type.to_string().contains("utf16") {
        return Some(String::from_utf8_lossy(data).into_owned());
    }
    let (data, is_big_endian) = match data {
        [0xfe, 0xff, rest @ ..] => (rest, true),
        [0xff, 0xfe, rest @ ..] => (rest, false),
        _ => (data, false),
    };
    let units = data.chunks(2).map(|unit| match *unit {
        [a, b] if is_big_endian => u16::from_be_bytes([a, b]),
        [a, b] => u16::from_le_bytes([a, b]),
        _ => 0xfffd,
    });
    Some(
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
    )
}

fn mime_of(pasteboard_type: &NSString) -> Option<String> {
    let mime = UTType::typeWithIdentifier(pasteboard_type)?
        .preferredMIMEType()?
        .to_string();
    Some(match mime.as_str() {
        "text/plain;charset=utf-8" => TEXT.to_string(),
        _ => mime,
    })
}

fn file_url(item: &objc2_app_kit::NSPasteboardItem) -> Option<Retained<NSURL>> {
    let url = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
    NSURL::URLWithString(&url).filter(|url| url.isFileURL())
}

/// Escape a path as upstream's `Shell.escape` does, for use in a command line.
fn shell_escape(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for c in path.chars() {
        if "\\ ()[]{}<>\"'`!#$&;|*?\t".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A pasteboard of its own, so that tests don't touch the user's clipboard.
#[cfg(test)]
pub(crate) struct PrivatePasteboard(Retained<NSPasteboard>);

#[cfg(test)]
impl PrivatePasteboard {
    pub(crate) fn new() -> Self {
        let name = NSString::from_str(&private_name());
        Self(NSPasteboard::pasteboardWithName(&name))
    }

    pub(crate) fn retained(&self) -> Retained<NSPasteboard> {
        self.0.clone()
    }
}

#[cfg(test)]
impl std::ops::Deref for PrivatePasteboard {
    type Target = NSPasteboard;

    fn deref(&self) -> &NSPasteboard {
        &self.0
    }
}

#[cfg(test)]
impl Drop for PrivatePasteboard {
    fn drop(&mut self) {
        // SAFETY: this takes no arguments and returns nothing, and nothing uses the pasteboard
        // after this.
        let _: () = unsafe { objc2::msg_send![&*self.0, releaseGlobally] };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_and_smokes_leave_the_users_clipboard_alone() {
        let smoke = |names: &[&str]| is_smoke(names.iter().map(OsString::from));
        assert!(smoke(&["PATH", "QWERTTY_TERM_SMOKE_SEARCH"]));
        assert!(!smoke(&["PATH", "QWERTTY_TERM_COMMAND"]));

        // This process is a test, so this doesn't replace the user's clipboard.
        let user = NSPasteboard::generalPasteboard();
        assert_ne!(pasteboard().name(), user.name());
        assert_eq!(pasteboard().name(), pasteboard().name());
        let selection = selection_pasteboard().name();
        assert_ne!(selection.to_string(), SELECTION_NAME);
        assert_ne!(selection, pasteboard().name());
        assert_eq!(selection, selection_pasteboard().name());
        assert!(write("private"));
        assert_eq!(read().as_deref(), Some("private"));
    }

    #[test]
    fn text_and_other_types_round_trip() {
        let board = PrivatePasteboard::new();
        assert!(!has_text(&board));
        let contents: [(&str, &[u8]); 4] = [
            ("text/plain", "café".as_bytes()),
            ("text/html", b"<b>caf\xc3\xa9</b>"),
            ("image/png", b"\x89PNG\0"),
            ("application/x-qwertty-test", b"\0\xff"),
        ];
        assert!(write_data(&board, &contents));
        for (mime, data) in contents {
            assert_eq!(read_data(&board, mime).as_deref(), Some(data), "{mime}");
        }
        assert_eq!(read_data(&board, "UTF8_STRING").unwrap(), "café".as_bytes());
        assert_eq!(read_data(&board, "image/gif"), None);
        assert!(has_text(&board));
        assert_eq!(read_text(&board).as_deref(), Some("café"));

        let mimes = available_mimes(&board);
        for (mime, _) in contents {
            let count = mimes.iter().filter(|m| *m == mime).count();
            assert_eq!(count, 1, "{mime} in {mimes:?}");
        }

        // The first text counts.
        let twice: [(&str, &[u8]); 2] = [("text/plain", b"shown"), ("UTF8_STRING", b"hidden")];
        assert!(write_data(&board, &twice));
        assert_eq!(read_text(&board).as_deref(), Some("shown"));

        // A write replaces everything, and an empty one clears.
        assert!(write_data(&board, &[("text/html", b"x")]));
        assert_eq!(read_data(&board, "text/plain"), None);
        assert!(write_data(&board, &[]));
        assert!(available_mimes(&board).is_empty());
    }

    #[test]
    fn only_mime_types_are_names() {
        for name in [
            "text/plain",
            "UTF8_STRING",
            "image/svg+xml",
            "text/plain; charset=utf-8",
            "application/x-a.b",
        ] {
            assert!(is_mime(name), "{name}");
        }
        let board = PrivatePasteboard::new();
        for name in [
            "public.utf8-plain-text",
            "NSStringPboardType",
            "CorePasteboardFlavorType 0x54455854",
            "a b/c",
            "a/b/c",
            "/",
            "",
        ] {
            assert!(!is_mime(name), "{name}");
            assert!(write_data(&board, &[(name, b"x"), ("text/html", b"y")]));
            assert_eq!(read_text(&board), None, "{name}");
            assert_eq!(read_data(&board, name), None, "{name}");
        }
    }

    #[test]
    fn finds_text_by_its_pasteboard_type() {
        for mime in [
            "text/plain",
            "STRING",
            "TEXT/PLAIN;charset=utf-8",
            "Text/Html",
            "text/x-unknown",
            "application/json",
        ] {
            assert_eq!(as_text(mime, b"abc").as_deref(), Some("abc"), "{mime}");
        }
        for mime in ["image/png", "application/x-unknown", "public.html"] {
            assert_eq!(as_text(mime, b"abc"), None, "{mime}");
        }
        for data in [b"a\0b\0", &b"\xff\xfea\0b\0"[..], b"\xfe\xff\0a\0b"] {
            let text = as_text("text/plain;charset=utf-16", data);
            assert_eq!(text.as_deref(), Some("ab"), "{data:?}");
        }
    }

    #[test]
    fn files_are_paths_and_urls() {
        let board = PrivatePasteboard::new();
        board.clearContents();
        let url = NSString::from_str("file:///tmp/a%20b.txt");
        assert!(board.setString_forType(&url, unsafe { NSPasteboardTypeFileURL }));
        assert_eq!(
            read_data(&board, "text/plain").as_deref(),
            Some(&b"/tmp/a\\ b.txt"[..])
        );
        assert_eq!(
            read_data(&board, "text/uri-list").as_deref(),
            Some(&b"file:///tmp/a%20b.txt\r\n"[..])
        );
        assert_eq!(
            available_mimes(&board)[..2],
            ["text/plain", "text/uri-list"]
        );
    }
}
