//! Clipboard access with `NSPasteboard` (macOS).
//!
//! All access goes through [`pasteboard`], so that tests and smokes can't touch the user's
//! clipboard. [`read`] and [`write`] are plain text, for the user's own copy and paste. The rest serves
//! programs that use the clipboard by MIME type, as upstream's `NSPasteboard+Extension.swift`
//! does. Clipboard contents are private, so never log them.

#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::sync::OnceLock;

use objc2::Message;
use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString};
use objc2_foundation::{NSData, NSString, NSURL};
use objc2_uniform_type_identifiers::UTType;

use qwertty_term_vt::clipboard::is_text_mime;

const TEXT: &str = "text/plain";
const URI_LIST: &str = "text/uri-list";

/// The clipboard: the user's, or a private one for the whole process in tests and smokes.
pub fn pasteboard() -> Retained<NSPasteboard> {
    static PRIVATE_NAME: OnceLock<Option<String>> = OnceLock::new();
    let private = PRIVATE_NAME.get_or_init(|| {
        let names = std::env::vars_os().map(|(name, _)| name);
        (cfg!(test) || is_smoke(names))
            .then(|| NSPasteboard::pasteboardWithUniqueName().name().to_string())
    });
    match private {
        Some(name) => NSPasteboard::pasteboardWithName(&NSString::from_str(name)),
        None => NSPasteboard::generalPasteboard(),
    }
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

/// Read the string contents of `pasteboard`, if any.
pub fn read_text(pasteboard: &NSPasteboard) -> Option<String> {
    let s = pasteboard.stringForType(unsafe { NSPasteboardTypeString })?;
    Some(s.to_string())
}

/// Replace the clipboard with `text`. Returns whether the write succeeded.
pub fn write(text: &str) -> bool {
    write_data(&pasteboard(), &[(TEXT, text.as_bytes())])
}

/// Replace the contents of `pasteboard` with these `(MIME type, data)` pairs. None clears it. If
/// several pairs are the same type on the pasteboard, the first one counts, because that is the
/// text a prompt shows. Returns whether the write succeeded.
pub fn write_data(pasteboard: &NSPasteboard, contents: &[(&str, &[u8])]) -> bool {
    pasteboard.clearContents();
    let mut written = Vec::new();
    contents.iter().fold(true, |ok, (mime, data)| {
        let pasteboard_type = type_of(mime);
        if written.contains(&pasteboard_type) {
            return ok;
        }
        let data = NSData::with_bytes(data);
        let set = pasteboard.setData_forType(Some(&data), &pasteboard_type);
        written.push(pasteboard_type);
        set && ok
    })
}

/// The data for a MIME type, if `pasteboard` has it. Copied files are also text (their paths,
/// escaped for a shell) and a `text/uri-list`.
pub fn read_data(pasteboard: &NSPasteboard, mime: &str) -> Option<Vec<u8>> {
    if is_text_mime(mime.as_bytes()) {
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
    Some(pasteboard.dataForType(&type_of(mime))?.to_vec())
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

/// The pasteboard type for a MIME type.
fn type_of(mime: &str) -> Retained<NSString> {
    if is_text_mime(mime.as_bytes()) {
        return unsafe { NSPasteboardTypeString }.retain();
    }
    let mime = NSString::from_str(mime);
    UTType::typeWithMIMEType(&mime).map_or(mime, |t| t.identifier())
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
        Self(NSPasteboard::pasteboardWithUniqueName())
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
        assert!(write("private"));
        assert_eq!(read().as_deref(), Some("private"));
    }

    #[test]
    fn text_and_other_types_round_trip() {
        let board = PrivatePasteboard::new();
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
