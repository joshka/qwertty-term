//! Opening links that came from terminal output.
//!
//! Any program can print a link, and the text of an OSC 8 link can hide its target, so a target is
//! checked before it reaches Launch Services. This is a port of upstream's `UntrustedURL.swift` and
//! `UntrustedURLAlert.swift` (`77537c806`, `f9e8ef02d`), and like upstream it covers both OSC 8
//! links and URLs found in the text.
//!
//! One rule is stricter than upstream: a local file or directory that looks harmless is confirmed
//! first, where upstream opens it directly.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, runtime::AnyObject};
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSBorderType, NSFont, NSFontWeightRegular,
    NSTextView, NSWorkspace,
};
use objc2_foundation::{
    NSPoint, NSRect, NSSize, NSString, NSURL, NSURLComponents, NSURLContentTypeKey,
};
use objc2_uniform_type_identifiers::{UTType, UTTypeApplication, UTTypeExecutable, UTTypeScript};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Why a target is never opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenialReason {
    MalformedUrl,
    UnsafeCharacters,
    InvalidWebUrl,
    InaccessibleFile,
    UnsafeFile,
}

impl DenialReason {
    fn message(self) -> &'static str {
        match self {
            Self::MalformedUrl => "The target is not an absolute URL with a scheme.",
            Self::UnsafeCharacters => "The target contains invisible or line-breaking characters.",
            Self::InvalidWebUrl => "The web target does not contain a valid host.",
            Self::InaccessibleFile => {
                "The local target does not exist or is not a regular file or directory."
            }
            Self::UnsafeFile => "Opening this local target could execute code.",
        }
    }
}

/// What to do with a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Open an ordinary web or mail link.
    Allow(Retained<NSURL>),
    /// Show the target and ask. `file` is the resolved path of a local target.
    Confirm {
        url: Retained<NSURL>,
        file: Option<PathBuf>,
    },
    /// Never open it.
    Deny(DenialReason),
}

/// Decide what to do with a link target from terminal output.
pub fn decide(target: &str) -> Decision {
    use DenialReason::{InvalidWebUrl, MalformedUrl, UnsafeCharacters};

    // Check before parsing, because parsing can percent-encode these characters and hide them.
    if target.chars().any(is_unsafe_char) {
        return Decision::Deny(UnsafeCharacters);
    }
    // The scheme has to be explicit, so nothing later can read the target as a path.
    let Some(url) = NSURL::URLWithString(&NSString::from_str(target)) else {
        return Decision::Deny(MalformedUrl);
    };
    let Some(scheme) = url.scheme().map(|s| s.to_string().to_ascii_lowercase()) else {
        return Decision::Deny(MalformedUrl);
    };
    match scheme.as_str() {
        "" => Decision::Deny(MalformedUrl),
        "http" | "https" => {
            // `https:relative` has a scheme but no host.
            if url.host().is_none_or(|h| h.is_empty()) {
                return Decision::Deny(InvalidWebUrl);
            }
            Decision::Allow(url)
        }
        "mailto" => {
            let address = NSURLComponents::componentsWithURL_resolvingAgainstBaseURL(&url, false)
                .and_then(|c| c.path());
            if address.is_none_or(|a| a.is_empty()) {
                return Decision::Deny(MalformedUrl);
            }
            Decision::Allow(url)
        }
        "file" => decide_file(&url),
        // Any installed app can handle a custom scheme.
        _ => Decision::Confirm { url, file: None },
    }
}

fn decide_file(url: &NSURL) -> Decision {
    use DenialReason::{InaccessibleFile, MalformedUrl, UnsafeFile};

    if url.query().is_some() || url.fragment().is_some() {
        return Decision::Deny(MalformedUrl);
    }
    // A remote host could cause network access.
    if let Some(host) = url.host().map(|h| h.to_string())
        && !host.is_empty()
        && !host.eq_ignore_ascii_case("localhost")
    {
        return Decision::Deny(MalformedUrl);
    }
    let Some(path) = url.path().map(|p| p.to_string()) else {
        return Decision::Deny(MalformedUrl);
    };
    // Judge, show and open the file itself, not a symlink that leads to it.
    let Ok(path) = std::fs::canonicalize(path) else {
        return Decision::Deny(InaccessibleFile);
    };
    let Ok(metadata) = std::fs::metadata(&path) else {
        return Decision::Deny(InaccessibleFile);
    };
    if !metadata.is_dir() && !metadata.is_file() {
        return Decision::Deny(InaccessibleFile);
    }
    // NSURL needs a UTF-8 path, and a lossy one would name a different file.
    let Some(path_str) = path.to_str() else {
        return Decision::Deny(InaccessibleFile);
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(path_str));
    let executable = metadata.is_file() && metadata.permissions().mode() & 0o111 != 0;
    if executable || has_unsafe_extension(&path) || has_unsafe_content_type(&url) {
        return Decision::Deny(UnsafeFile);
    }
    Decision::Confirm {
        url,
        file: Some(path),
    }
}

/// Launch Services picks a handler by extension, so these are unsafe even without the executable
/// bit.
fn has_unsafe_extension(path: &Path) -> bool {
    const UNSAFE: &[&str] = &[
        "action",
        "app",
        "applescript",
        "class",
        "command",
        "desktop",
        "inetloc",
        "jar",
        "mobileconfig",
        "mpkg",
        "pkg",
        "scpt",
        "terminal",
        "tool",
        "url",
        "webloc",
        "workflow",
    ];
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| UNSAFE.contains(&e.to_ascii_lowercase().as_str()))
}

/// Whether macOS considers the file an application, executable or script. A file whose type can't
/// be read counts as unsafe.
fn has_unsafe_content_type(url: &NSURL) -> bool {
    let mut value: Option<Retained<AnyObject>> = None;
    // SAFETY: the key is a valid resource key, and its value is a `UTType` or nil.
    let read = unsafe { url.getResourceValue_forKey_error(&mut value, NSURLContentTypeKey) };
    let Some(content_type) = read
        .ok()
        .and(value)
        .and_then(|v| v.downcast::<UTType>().ok())
    else {
        return true;
    };
    // SAFETY: these are immutable constants of the framework.
    let unsafe_types = unsafe { [UTTypeApplication, UTTypeExecutable, UTTypeScript] };
    unsafe_types.iter().any(|t| content_type.conformsToType(t))
}

/// Control, invisible and text-reversing characters, which can make a target look like another one.
fn is_unsafe_char(c: char) -> bool {
    matches!(c,
        '\0'..='\x1f' | '\x7f'..='\u{9f}'
        | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        | '\u{2028}'..='\u{2029}'
        | '\u{2060}' | '\u{feff}')
}

/// `target` with unsafe characters written out as `\u{…}`.
fn display_string(target: &str) -> String {
    let mut out = String::with_capacity(target.len());
    for c in target.chars() {
        if is_unsafe_char(c) {
            out.push_str(&format!("\\u{{{:X}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// The parts of opening a link that the user sees, so tests can check them without opening one.
pub trait LinkHost {
    fn open(&mut self, url: &NSURL);
    /// Show `target` and ask whether to open it.
    fn confirm(&mut self, url: &NSURL, target: &str) -> bool;
    /// Say that `target` was blocked, and why.
    fn blocked(&mut self, target: &str, reason: DenialReason);
}

/// Open a link target from terminal output, as far as [`decide`] and the user allow.
pub fn open_untrusted(target: &str, host: &mut dyn LinkHost) {
    let decision = decide(target);
    match &decision {
        Decision::Allow(url) => host.open(url),
        Decision::Confirm { url, file } => {
            let shown = match file {
                Some(path) => display_string(&path.to_string_lossy()),
                None => display_string(target),
            };
            // The file may have been replaced while the user was reading.
            if host.confirm(url, &shown) && decide(target) == decision {
                host.open(url);
            }
        }
        Decision::Deny(reason) => host.blocked(&display_string(target), *reason),
    }
}

/// The real [`LinkHost`]: Launch Services and modal alerts.
pub struct WorkspaceHost {
    pub mtm: MainThreadMarker,
}

impl WorkspaceHost {
    /// Run a warning alert that shows `target` in full. The first button is the default; returns
    /// whether the second one was chosen.
    fn alert(&self, message: &str, info: &str, target: &str, buttons: [&str; 2]) -> bool {
        let alert = NSAlert::new(self.mtm);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(info));
        for button in buttons {
            alert.addButtonWithTitle(&NSString::from_str(button));
        }

        // A long target scrolls, so it can't push the buttons off the screen.
        let scroll = NSTextView::scrollableTextView(self.mtm);
        scroll.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(480.0, 96.0),
        ));
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setAutohidesScrollers(true);
        if let Some(text) = scroll
            .documentView()
            .and_then(|v| v.downcast::<NSTextView>().ok())
        {
            text.setEditable(false);
            text.setSelectable(true);
            text.setRichText(false);
            // SAFETY: an immutable constant of the framework.
            let weight = unsafe { NSFontWeightRegular };
            text.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
                NSFont::systemFontSize(),
                weight,
            )));
            text.setTextContainerInset(NSSize::new(6.0, 6.0));
            text.setString(&NSString::from_str(target));
        }
        alert.setAccessoryView(Some(&scroll));
        // AppKit may start the focus on the second button, where the space bar would press it. Only a
        // finished layout keeps this.
        alert.layout();
        let first = alert.buttons().objectAtIndex(0);
        alert.window().setInitialFirstResponder(Some(&first));
        alert.runModal() == NSAlertSecondButtonReturn
    }
}

impl LinkHost for WorkspaceHost {
    fn open(&mut self, url: &NSURL) {
        if !NSWorkspace::sharedWorkspace().openURL(url) {
            eprintln!("open link: macOS could not open the target");
        }
    }

    fn confirm(&mut self, url: &NSURL, target: &str) -> bool {
        let handler = NSWorkspace::sharedWorkspace()
            .URLForApplicationToOpenURL(url)
            .and_then(|app| app.path())
            .and_then(|path| {
                let path = path.to_string();
                Some(format!("“{}”", Path::new(&path).file_stem()?.to_str()?))
            })
            .unwrap_or_else(|| "the default application".to_string());
        self.alert(
            "Open Link from Terminal Output?",
            &format!(
                "This link will open in {handler}. Only continue if you recognize and trust the \
                 destination."
            ),
            target,
            ["Cancel", "Open Link"],
        )
    }

    fn blocked(&mut self, target: &str, reason: DenialReason) {
        if self.alert(
            "Qwertty Term Blocked This Link",
            reason.message(),
            target,
            ["OK", "Copy Link"],
        ) {
            crate::clipboard::write(target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Records what would have happened, and answers confirmations with `answer`.
    #[derive(Default)]
    struct Recorder {
        answer: bool,
        opened: Vec<String>,
        asked: Vec<String>,
        blocked: Vec<(String, DenialReason)>,
        /// Run while the user is being asked.
        while_asking: Option<Box<dyn Fn()>>,
    }

    impl LinkHost for Recorder {
        fn open(&mut self, url: &NSURL) {
            self.opened.push(url.absoluteString().unwrap().to_string());
        }
        fn confirm(&mut self, _url: &NSURL, target: &str) -> bool {
            self.asked.push(target.to_string());
            if let Some(f) = &self.while_asking {
                f();
            }
            self.answer
        }
        fn blocked(&mut self, target: &str, reason: DenialReason) {
            self.blocked.push((target.to_string(), reason));
        }
    }

    fn click(target: &str, answer: bool) -> Recorder {
        let mut host = Recorder {
            answer,
            ..Default::default()
        };
        open_untrusted(target, &mut host);
        host
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("qt-links-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }
        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, "harmless\n").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn file_url(path: &Path) -> String {
        NSURL::fileURLWithPath(&NSString::from_str(path.to_str().unwrap()))
            .absoluteString()
            .unwrap()
            .to_string()
    }

    fn assert_blocked(target: &str, reason: DenialReason) {
        let host = click(target, true);
        assert_eq!(host.opened, [""; 0], "{target:?} was opened");
        assert_eq!(host.asked, [""; 0], "{target:?} was offered");
        assert_eq!(host.blocked.len(), 1, "{target:?}");
        assert_eq!(host.blocked[0].1, reason, "{target:?}");
    }

    #[test]
    fn web_and_mail_links_open_without_asking() {
        for target in [
            "http://example.com",
            "HTTPS://example.com/path?q=1#top",
            "mailto:user@example.com",
        ] {
            let host = click(target, false);
            assert_eq!(host.opened.len(), 1, "{target}");
            assert!(host.opened[0].eq_ignore_ascii_case(target), "{target}");
            assert!(host.asked.is_empty() && host.blocked.is_empty(), "{target}");
        }
    }

    #[test]
    fn paths_and_options_are_never_opened() {
        for target in [
            "",
            "/tmp/file.txt",
            "../file.txt",
            "notes.txt",
            "-a",
            "--args",
            "-a Example",
            "-h:example",
            "mailto:",
        ] {
            assert_blocked(target, DenialReason::MalformedUrl);
        }
        for target in ["https:relative", "http:///missing-host"] {
            assert_blocked(target, DenialReason::InvalidWebUrl);
        }
    }

    #[test]
    fn custom_schemes_open_only_after_confirmation() {
        for target in ["vscode://file/tmp/example.swift", "ssh://example.com"] {
            let declined = click(target, false);
            assert_eq!(declined.asked, [target]);
            assert_eq!(declined.opened, [""; 0]);
            assert_eq!(click(target, true).opened, [target]);
        }
    }

    #[test]
    fn invisible_characters_are_blocked_and_shown() {
        for c in [
            '\n', '\u{85}', '\u{2028}', '\u{202e}', '\u{2066}', '\u{200b}',
        ] {
            assert_blocked(
                &format!("https://example.com/a{c}b"),
                DenialReason::UnsafeCharacters,
            );
        }
        let host = click("https://example.com/a\u{202e}b", true);
        assert_eq!(host.blocked[0].0, "https://example.com/a\\u{202E}b");
    }

    #[test]
    fn harmless_local_targets_ask_and_show_the_resolved_path() {
        let dir = TempDir::new("harmless");
        let file = dir.file("a document.txt");
        let link = dir.0.join("link");
        symlink(&file, &link).unwrap();
        let shown = file.to_str().unwrap();

        assert_eq!(click(&file_url(&file), false).asked, [shown]);
        assert_eq!(click(&file_url(&file), false).opened, [""; 0]);
        let host = click(&file_url(&link), true);
        assert_eq!(host.asked, [shown]);
        assert_eq!(host.opened, [file_url(&file)]);

        let host = click(&file_url(&dir.0), false);
        assert_eq!(host.asked, [dir.0.to_str().unwrap()]);

        // A line break in a real name is shown as text.
        let odd = dir.file("a\nb.txt");
        let host = click(&file_url(&odd), false);
        assert!(host.asked[0].ends_with("a\\u{A}b.txt"), "{:?}", host.asked);
    }

    #[test]
    fn local_targets_that_can_run_code_are_blocked() {
        let dir = TempDir::new("code");
        for name in [
            "a.command",
            "a.TOOL",
            "a.app",
            "a.workflow",
            "a.webloc",
            "a.sh",
        ] {
            assert_blocked(&file_url(&dir.file(name)), DenialReason::UnsafeFile);
        }
        let bundle = dir.0.join("Bundle.app");
        std::fs::create_dir(&bundle).unwrap();
        assert_blocked(&file_url(&bundle), DenialReason::UnsafeFile);

        let executable = dir.file("executable.txt");
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_blocked(&file_url(&executable), DenialReason::UnsafeFile);

        let disguised = dir.0.join("document.txt");
        symlink(dir.0.join("a.command"), &disguised).unwrap();
        assert_blocked(&file_url(&disguised), DenialReason::UnsafeFile);
    }

    #[test]
    fn other_local_targets_are_blocked() {
        let dir = TempDir::new("other");
        let file = file_url(&dir.file("a.txt"));
        assert_blocked(
            &file_url(&dir.0.join("gone")),
            DenialReason::InaccessibleFile,
        );
        assert_blocked("file:///dev/null", DenialReason::InaccessibleFile);
        assert_blocked(&format!("{file}?q"), DenialReason::MalformedUrl);
        assert_blocked(&format!("{file}#f"), DenialReason::MalformedUrl);
        assert_blocked(
            &file.replace("file://", "file://elsewhere.example"),
            DenialReason::MalformedUrl,
        );
    }

    #[test]
    fn a_file_replaced_while_asking_is_not_opened() {
        let dir = TempDir::new("replaced");
        let file = dir.file("a.txt");
        let mut host = Recorder {
            answer: true,
            while_asking: Some(Box::new({
                let file = file.clone();
                move || {
                    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                        .unwrap();
                }
            })),
            ..Default::default()
        };
        open_untrusted(&file_url(&file), &mut host);
        assert_eq!(host.asked.len(), 1);
        assert_eq!(host.opened, [""; 0]);
    }
}
