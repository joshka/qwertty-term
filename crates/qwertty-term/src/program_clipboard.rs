//! Decides what programs may do with the clipboard (`clipboard-read` and `clipboard-write`).
//!
//! [`ProgramClipboard`] takes the requests that engines queue, and answers each one from the config
//! or keeps it until the user has answered a prompt. The app only shows the prompt, so all of this
//! runs without a window. The rules:
//!
//! - Programs get no clipboard data before the user or the config allows it. As upstream does,
//!   they do get the list of types.
//! - One prompt is open at a time. Whatever else needs permission meanwhile is denied, so programs
//!   can't queue up prompts.
//! - A prompt that nobody answers counts as denied. One whose program is gone gets no answer.
//! - After a denial, the same pane is denied without a prompt for a moment. Otherwise a program that
//!   asks in a loop would leave no time to close its tab.
//! - `deny` in the config wins, even over a prompt that was already open.
//!
//! Clipboard contents are private, so never log them.

#![cfg(target_os = "macos")]

use std::ops::DerefMut;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_app_kit::NSPasteboard;
use qwertty_term_vt::clipboard::{
    ClipboardAccess, ClipboardRequest, Content, Location, ReadReply, WriteReply,
};

use crate::clipboard::{available_mimes, read_data, write_data};
use crate::clipboard_prompt::Action;
use crate::config::Config;
use crate::engine::Engine;
use crate::osc52::Access;
use crate::splits::SurfaceId;
use crate::tabs::TabId;

/// How long a prompt waits before it counts as denied.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long after a denial a pane gets no new prompt.
const QUIET_TIME: Duration = Duration::from_secs(2);

/// The panes that programs run in.
pub trait Panes {
    /// The engine of a pane, or `None` if the pane is closed or has crashed.
    fn engine(&self, tab: TabId, surface: SurfaceId) -> Option<impl DerefMut<Target = Engine>>;
}

/// A program's use of the clipboard, to be allowed or not. It holds the data that a prompt shows, so
/// that this and nothing newer is what an approval gives away.
pub struct ClipboardUse {
    pub tab: TabId,
    surface: SurfaceId,
    kind: Kind,
}

enum Kind {
    Program {
        request: ClipboardRequest,
        /// For a read, the wanted data by MIME type, and the types there are.
        contents: Vec<(String, Vec<u8>)>,
        available: Vec<String>,
    },
    /// Text that a program in a tmux pane copied. tmux hears no answer.
    TmuxWrite(String),
}

impl ClipboardUse {
    pub fn action(&self) -> Action {
        match &self.kind {
            Kind::Program {
                request: ClipboardRequest::Read(_),
                ..
            } => Action::Read,
            _ => Action::Write,
        }
    }

    pub fn is_tmux(&self) -> bool {
        matches!(self.kind, Kind::TmuxWrite(_))
    }

    fn needs_permission(&self) -> bool {
        match &self.kind {
            Kind::Program { request, .. } => match request {
                ClipboardRequest::Read(read) => read.needs_permission(),
                ClipboardRequest::Write(write) => write.needs_permission(),
            },
            Kind::TmuxWrite(_) => true,
        }
    }

    /// Whether the prompt may offer not to ask again for this program.
    pub fn can_remember(&self) -> bool {
        match &self.kind {
            Kind::Program { request, .. } => match request {
                ClipboardRequest::Read(read) => read.can_remember(),
                ClipboardRequest::Write(write) => write.can_remember(),
            },
            Kind::TmuxWrite(_) => false,
        }
    }

    /// What the program would get or write, as `(MIME type, data)`.
    pub fn contents(&self) -> Vec<(&str, &[u8])> {
        match &self.kind {
            Kind::Program {
                request: ClipboardRequest::Write(write),
                ..
            } => write
                .contents()
                .into_iter()
                .filter_map(|content| Some((str::from_utf8(content.mime).ok()?, content.data)))
                .collect(),
            Kind::Program { contents, .. } => contents
                .iter()
                .map(|(mime, data)| (mime.as_str(), data.as_slice()))
                .collect(),
            Kind::TmuxWrite(text) if text.is_empty() => Vec::new(),
            Kind::TmuxWrite(text) => vec![("text/plain", text.as_bytes())],
        }
    }

    /// Whether the program that asked is still there.
    fn is_current(&self, panes: &impl Panes) -> bool {
        let engine = panes.engine(self.tab, self.surface);
        engine.is_some_and(|engine| match &self.kind {
            Kind::Program { request, .. } => engine.is_clipboard_request_current(request),
            Kind::TmuxWrite(_) => true,
        })
    }
}

/// The user's answer to a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow {
        /// Don't ask again for this program. Only counts if [`ClipboardUse::can_remember`].
        remember: bool,
    },
    Deny,
}

/// Names one prompt, so that a late answer can't go to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptId(u64);

struct Prompt {
    id: PromptId,
    wanted: ClipboardUse,
    deadline: Instant,
}

/// See the [module docs](self).
pub struct ProgramClipboard {
    pasteboard: Retained<NSPasteboard>,
    read: Access,
    write: Access,
    write_limit: Option<usize>,
    prompt: Option<Prompt>,
    last_id: u64,
    /// The last pane whose prompt was denied, and until when it gets no new one.
    quiet: Option<(TabId, SurfaceId, Instant)>,
}

impl ProgramClipboard {
    pub fn new(pasteboard: Retained<NSPasteboard>, config: &Config) -> Self {
        Self {
            pasteboard,
            read: config.clipboard_read(),
            write: config.clipboard_write(),
            write_limit: config.clipboard_write_limit_bytes(),
            prompt: None,
            last_id: 0,
            quiet: None,
        }
    }

    /// Take over the settings of a reloaded config. The engines need the new
    /// [`engine_settings`](Self::engine_settings) too.
    pub fn reload(&mut self, config: &Config) {
        self.read = config.clipboard_read();
        self.write = config.clipboard_write();
        self.write_limit = config.clipboard_write_limit_bytes();
    }

    /// What engines may ask for, and the most bytes in one write. They refuse the rest themselves.
    pub fn engine_settings(&self) -> (ClipboardAccess, Option<usize>) {
        let access = ClipboardAccess {
            read: self.read != Access::Deny,
            write: self.write != Access::Deny,
        };
        (access, self.write_limit)
    }

    fn policy(&self, action: Action) -> Access {
        match action {
            Action::Read => self.read,
            Action::Write => self.write,
        }
    }

    /// Tell a program about a paste, if it asked for that with mode 5522. Returns whether it did.
    /// It gets the types, and may then read the clipboard once.
    pub fn paste_event(&self, engine: &mut Engine) -> bool {
        engine.wants_paste_events() && engine.paste_event(&available_mimes(&self.pasteboard))
    }

    /// Carry out what a program asked, refuse it, or return the prompt to show for it.
    pub fn request(
        &mut self,
        panes: &impl Panes,
        tab: TabId,
        surface: SurfaceId,
        request: ClipboardRequest,
        now: Instant,
    ) -> Option<PromptId> {
        let location = match &request {
            ClipboardRequest::Read(read) => read.location(),
            ClipboardRequest::Write(write) => write.location(),
        };
        if location != Location::Standard {
            // macOS has only the one clipboard.
            let mut engine = panes.engine(tab, surface)?;
            match request {
                ClipboardRequest::Read(read) => {
                    engine.answer_clipboard_read(read, ReadReply::Unsupported);
                }
                ClipboardRequest::Write(write) => {
                    engine.answer_clipboard_write(write, WriteReply::Unsupported);
                }
            }
            return None;
        }
        let (mut contents, mut available) = (Vec::new(), Vec::new());
        if let ClipboardRequest::Read(read) = &request {
            // Leave the clipboard alone for a program that is refused anyway.
            if !read.needs_permission() || self.may_allow(Action::Read, tab, surface, now) {
                contents = read
                    .mimes()
                    .iter()
                    .filter_map(|mime| Some((mime.clone(), read_data(&self.pasteboard, mime)?)))
                    .collect();
            }
            if read.list() {
                available = available_mimes(&self.pasteboard);
            }
        }
        let kind = Kind::Program {
            request,
            contents,
            available,
        };
        self.decide(panes, ClipboardUse { tab, surface, kind }, now)
    }

    /// As [`request`](Self::request), for text that a program in a tmux pane copied.
    pub fn tmux_copy(
        &mut self,
        panes: &impl Panes,
        tab: TabId,
        surface: SurfaceId,
        text: String,
        now: Instant,
    ) -> Option<PromptId> {
        let kind = Kind::TmuxWrite(text);
        self.decide(panes, ClipboardUse { tab, surface, kind }, now)
    }

    /// Whether something that needs permission can get it: from the config, or from a new prompt.
    fn may_allow(&self, action: Action, tab: TabId, surface: SurfaceId, now: Instant) -> bool {
        let is_quiet = self
            .quiet
            .is_some_and(|(t, s, until)| (t, s) == (tab, surface) && now < until);
        match self.policy(action) {
            Access::Allow => true,
            Access::Ask => self.prompt.is_none() && !is_quiet,
            Access::Deny => false,
        }
    }

    fn decide(
        &mut self,
        panes: &impl Panes,
        wanted: ClipboardUse,
        now: Instant,
    ) -> Option<PromptId> {
        let action = wanted.action();
        let allow = Answer::Allow { remember: false };
        if self.policy(action) == Access::Allow || !wanted.needs_permission() {
            // `finish` still refuses if the config says `deny`.
            self.finish(panes, wanted, allow);
        } else if !self.may_allow(action, wanted.tab, wanted.surface, now) {
            self.finish(panes, wanted, Answer::Deny);
        } else if action == Action::Read && wanted.contents().is_empty() {
            // There is nothing to give away. Upstream doesn't ask either.
            self.finish(panes, wanted, allow);
        } else {
            self.last_id += 1;
            let id = PromptId(self.last_id);
            self.prompt = Some(Prompt {
                id,
                wanted,
                deadline: now + PROMPT_TIMEOUT,
            });
            return Some(id);
        }
        None
    }

    /// What a prompt is about, while it is open.
    pub fn prompt(&self, id: PromptId) -> Option<&ClipboardUse> {
        let prompt = self.prompt.as_ref().filter(|prompt| prompt.id == id);
        prompt.map(|prompt| &prompt.wanted)
    }

    /// Whether a prompt should stay open. Call this often while it is. It closes when time is up,
    /// when the program is gone or when the config says `deny`.
    pub fn keep_prompt_open(&mut self, panes: &impl Panes, id: PromptId, now: Instant) -> bool {
        let Some(prompt) = self.prompt.as_ref().filter(|prompt| prompt.id == id) else {
            return false;
        };
        let refused = self.policy(prompt.wanted.action()) == Access::Deny;
        if now < prompt.deadline && !refused && prompt.wanted.is_current(panes) {
            return true;
        }
        self.answer(panes, id, Answer::Deny, now);
        false
    }

    /// Carry out the user's answer. Does nothing if the prompt has closed by now.
    pub fn answer(&mut self, panes: &impl Panes, id: PromptId, answer: Answer, now: Instant) {
        if let Some(prompt) = self.prompt.take_if(|prompt| prompt.id == id) {
            if answer == Answer::Deny {
                let ClipboardUse { tab, surface, .. } = prompt.wanted;
                self.quiet = Some((tab, surface, now + QUIET_TIME));
            }
            self.finish(panes, prompt.wanted, answer);
        }
    }

    /// Do what a program asked, or refuse it, and tell the program.
    fn finish(&self, panes: &impl Panes, wanted: ClipboardUse, answer: Answer) {
        if !wanted.is_current(panes) {
            return;
        }
        let action = wanted.action();
        let answer = match self.policy(action) {
            Access::Deny => Answer::Deny,
            Access::Allow | Access::Ask => answer,
        };
        let written = action == Action::Write
            && answer != Answer::Deny
            && write_data(&self.pasteboard, &wanted.contents());
        let Kind::Program {
            request,
            contents,
            available,
        } = wanted.kind
        else {
            return;
        };
        let Some(mut engine) = panes.engine(wanted.tab, wanted.surface) else {
            return;
        };
        match request {
            ClipboardRequest::Read(read) => {
                let Answer::Allow { remember } = answer else {
                    engine.answer_clipboard_read(read, ReadReply::Denied);
                    return;
                };
                let contents: Vec<_> = contents
                    .iter()
                    .map(|(mime, data)| Content {
                        mime: mime.as_bytes(),
                        data,
                    })
                    .collect();
                let available: Vec<_> = available.iter().map(|mime| mime.as_bytes()).collect();
                let reply = ReadReply::Success {
                    contents: &contents,
                    available: &available,
                    remember,
                };
                engine.answer_clipboard_read(read, reply);
            }
            ClipboardRequest::Write(write) => {
                let reply = match answer {
                    Answer::Deny => WriteReply::Denied,
                    Answer::Allow { remember } if written => WriteReply::Success { remember },
                    Answer::Allow { .. } => WriteReply::IoError,
                };
                engine.answer_clipboard_write(write, reply);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::{PrivatePasteboard, read_text};
    use std::cell::{RefCell, RefMut};
    use std::collections::HashMap;

    const TAB: TabId = TabId(1);
    const OTHER_TAB: TabId = TabId(2);
    const PANE: SurfaceId = SurfaceId(0);
    const ALLOW: Answer = Answer::Allow { remember: false };

    const OSC_52: &str = "\x1b]52;c;?\x07";
    const OSC_5522: &str = "\x1b]5522;type=read;dGV4dC9wbGFpbg==\x1b\\";
    /// OSC 5522 with a password, so that the program can be remembered.
    const NAMED: &str = "\x1b]5522;type=read:pw=cHc=:name=TkFNRQ==;dGV4dC9wbGFpbg==\x1b\\";
    /// OSC 5522 that asks for the list of types.
    const LIST: &str = "\x1b]5522;type=read;Lg==\x1b\\";
    /// The clipboard's text, "secret", in base64.
    const SECRET: &str = "c2VjcmV0";
    const DENIED: &str = "status=EPERM";

    type Engines = HashMap<TabId, RefCell<Engine>>;

    impl Panes for Engines {
        fn engine(&self, tab: TabId, _: SurfaceId) -> Option<impl DerefMut<Target = Engine>> {
            self.get(&tab).map(RefCell::borrow_mut)
        }
    }

    /// Two tabs with a program each, and a pasteboard of its own with "secret".
    struct App {
        clipboard: ProgramClipboard,
        panes: Engines,
        now: Instant,
        board: PrivatePasteboard,
    }

    impl App {
        fn new(config: &str) -> Self {
            let board = PrivatePasteboard::new();
            write_data(&board, &[("text/plain", b"secret")]);
            let config = crate::config::parse(config).unwrap();
            let clipboard = ProgramClipboard::new(board.retained(), &config);
            let panes = [TAB, OTHER_TAB].map(|tab| (tab, RefCell::new(Engine::new(80, 24))));
            let app = Self {
                clipboard,
                panes: panes.into(),
                now: Instant::now(),
                board,
            };
            app.configure_engines();
            app
        }

        fn configure_engines(&self) {
            let (access, limit) = self.clipboard.engine_settings();
            for engine in self.panes.values() {
                engine.borrow_mut().set_clipboard_access(access, limit);
            }
        }

        fn reload(&mut self, config: &str) {
            self.clipboard
                .reload(&crate::config::parse(config).unwrap());
            self.configure_engines();
        }

        fn engine(&self, tab: TabId) -> RefMut<'_, Engine> {
            self.panes[&tab].borrow_mut()
        }

        /// Handle a program's output as a tick does. Returns the prompts to show.
        fn output(&mut self, tab: TabId, output: &str) -> Vec<PromptId> {
            self.engine(tab).write(output.as_bytes());
            let requests = self.engine(tab).take_clipboard_requests();
            requests
                .into_iter()
                .filter_map(|r| self.clipboard.request(&self.panes, tab, PANE, r, self.now))
                .collect()
        }

        /// As [`output`](Self::output), for output that needs one prompt. It comes long enough after
        /// a denial.
        fn prompt(&mut self, tab: TabId, output: &str) -> PromptId {
            self.now += QUIET_TIME;
            let prompts = self.output(tab, output);
            assert_eq!(prompts.len(), 1, "prompts for {output:?}");
            assert!(self.keep_open(prompts[0]));
            assert_eq!(self.replies(tab), "", "sent before the answer");
            prompts[0]
        }

        fn keep_open(&mut self, id: PromptId) -> bool {
            self.clipboard.keep_prompt_open(&self.panes, id, self.now)
        }

        fn answer(&mut self, id: PromptId, answer: Answer) {
            self.clipboard.answer(&self.panes, id, answer, self.now);
        }

        /// What the program was sent since the last call.
        fn replies(&self, tab: TabId) -> String {
            String::from_utf8(self.engine(tab).take_output()).unwrap()
        }

        fn text(&self) -> Option<String> {
            read_text(&self.board)
        }
    }

    #[test]
    fn a_read_asks_by_default() {
        let mut app = App::new("");
        for (request, denied) in [(OSC_52, "\x1b]52;c;\x07"), (OSC_5522, DENIED)] {
            let prompt = app.prompt(TAB, request);
            let wanted = app.clipboard.prompt(prompt).unwrap();
            assert_eq!(wanted.contents(), [("text/plain", &b"secret"[..])]);
            assert_eq!((wanted.tab, wanted.action()), (TAB, Action::Read));
            app.answer(prompt, Answer::Deny);
            let replies = app.replies(TAB);
            assert!(
                replies.contains(denied) && !replies.contains(SECRET),
                "{replies:?}"
            );

            let prompt = app.prompt(TAB, request);
            app.answer(prompt, ALLOW);
            assert!(app.replies(TAB).contains(SECRET), "{request:?}");
        }
    }

    #[test]
    fn an_approval_gives_away_what_the_prompt_showed() {
        let mut app = App::new("");
        let prompt = app.prompt(TAB, OSC_52);
        write_data(&app.board, &[("text/plain", b"newer")]);
        app.answer(prompt, ALLOW);
        assert_eq!(app.replies(TAB), format!("\x1b]52;c;{SECRET}\x07"));
    }

    #[test]
    fn a_second_request_is_denied_while_a_prompt_is_open() {
        let mut app = App::new("");
        let prompt = app.prompt(TAB, OSC_5522);
        for tab in [TAB, OTHER_TAB] {
            assert_eq!(app.output(tab, OSC_5522), []);
            let replies = app.replies(tab);
            assert!(
                replies.contains(DENIED) && !replies.contains(SECRET),
                "{replies:?}"
            );
        }
        // The prompt isn't affected, and the next request gets a new one.
        app.answer(prompt, ALLOW);
        assert!(app.replies(TAB).contains(SECRET));
        app.prompt(OTHER_TAB, OSC_5522);

        // Two at once are the same.
        let mut app = App::new("");
        assert_eq!(app.output(TAB, &OSC_5522.repeat(2)).len(), 1);
        assert_eq!(app.replies(TAB).matches(DENIED).count(), 1);
    }

    #[test]
    fn a_timeout_is_a_denial() {
        let mut app = App::new("");
        let prompt = app.prompt(TAB, OSC_5522);
        app.now += PROMPT_TIMEOUT - Duration::from_millis(1);
        assert!(app.keep_open(prompt));
        assert_eq!(app.replies(TAB), "");
        app.now += Duration::from_millis(1);
        assert!(!app.keep_open(prompt));
        assert!(app.replies(TAB).contains(DENIED));

        // A click that comes too late counts for nothing, also when the next prompt is open.
        app.answer(prompt, ALLOW);
        let next = app.prompt(OTHER_TAB, OSC_5522);
        app.answer(prompt, ALLOW);
        assert!(!app.keep_open(prompt) && app.keep_open(next));
        assert_eq!(app.replies(TAB) + &app.replies(OTHER_TAB), "");
    }

    #[test]
    fn a_denied_program_cannot_ask_again_at_once() {
        let mut app = App::new("");
        let prompt = app.prompt(TAB, OSC_5522);
        app.answer(prompt, Answer::Deny);
        app.replies(TAB);
        app.now += QUIET_TIME - Duration::from_millis(1);
        assert_eq!(app.output(TAB, OSC_5522), []);
        assert!(app.replies(TAB).contains(DENIED));
        // Another pane can ask, and so can this one a moment later.
        let other = app.output(OTHER_TAB, OSC_52);
        assert_eq!(other.len(), 1);
        app.answer(other[0], ALLOW);
        app.now += Duration::from_millis(1);
        assert_eq!(app.output(TAB, OSC_5522).len(), 1);
    }

    #[test]
    fn a_closed_tab_or_a_reset_ends_the_prompt() {
        let mut app = App::new("clipboard-write = \"ask\"");
        let copy = "\x1b]52;c;aGVsbG8=\x07";
        for request in [OSC_5522, copy] {
            // A full reset: whatever reads the reply now might be a shell.
            let prompt = app.prompt(TAB, request);
            app.output(TAB, "\x1bc");
            app.answer(prompt, ALLOW);
            assert_eq!(app.replies(TAB), "");

            let prompt = app.prompt(OTHER_TAB, request);
            let closed = app.panes.remove(&OTHER_TAB).unwrap();
            assert!(!app.keep_open(prompt));
            app.answer(prompt, ALLOW);
            app.panes.insert(OTHER_TAB, closed);
            assert_eq!(app.replies(OTHER_TAB), "");
        }
        assert_eq!(app.text().as_deref(), Some("secret"));
        app.prompt(TAB, OSC_5522);
    }

    #[test]
    fn the_config_allows_or_denies_reads() {
        let mut app = App::new("clipboard-read = \"allow\"");
        assert_eq!(app.output(TAB, OSC_5522), []);
        assert!(app.replies(TAB).contains(SECRET));

        app.reload("clipboard-read = \"deny\"");
        for request in [OSC_52, OSC_5522, NAMED] {
            assert_eq!(app.output(TAB, request), []);
            assert!(!app.replies(TAB).contains(SECRET), "{request:?}");
        }
    }

    #[test]
    fn a_reload_to_deny_wins_over_an_open_prompt() {
        for (request, setting) in [
            (OSC_5522, "clipboard-read"),
            ("\x1b]52;c;aGVsbG8=\x07", "clipboard-write"),
        ] {
            for polled_first in [false, true] {
                let mut app = App::new(&format!("{setting} = \"ask\""));
                let prompt = app.prompt(TAB, request);
                app.reload(&format!("{setting} = \"deny\""));
                assert!(!polled_first || !app.keep_open(prompt));
                app.answer(prompt, ALLOW);
                assert!(!app.replies(TAB).contains(SECRET));
                assert_eq!(app.text().as_deref(), Some("secret"));
            }
        }
    }

    #[test]
    fn a_program_can_be_remembered() {
        let mut app = App::new("");
        let prompt = app.prompt(TAB, OSC_52);
        assert!(!app.clipboard.prompt(prompt).unwrap().can_remember());
        app.answer(prompt, Answer::Deny);
        app.replies(TAB);

        let prompt = app.prompt(TAB, NAMED);
        assert!(app.clipboard.prompt(prompt).unwrap().can_remember());
        app.answer(prompt, Answer::Allow { remember: true });
        app.replies(TAB);
        assert_eq!(app.output(TAB, NAMED), []);
        assert!(app.replies(TAB).contains(SECRET));
        // Not for a program in another tab, nor against the config.
        app.prompt(OTHER_TAB, NAMED);
        app.reload("clipboard-read = \"deny\"");
        assert_eq!(app.output(TAB, NAMED), []);
        assert!(app.replies(TAB).contains(DENIED));
    }

    #[test]
    fn the_list_of_types_and_nothing_need_no_prompt() {
        let mut app = App::new("");
        assert_eq!(app.output(TAB, LIST), []);
        let replies = app.replies(TAB);
        assert!(
            replies.contains("status=OK") && !replies.contains(SECRET),
            "{replies:?}"
        );

        write_data(&app.board, &[]);
        assert_eq!(app.output(TAB, OSC_52), []);
        assert_eq!(app.replies(TAB), "\x1b]52;c;\x07");
    }

    #[test]
    fn macos_has_only_one_clipboard() {
        let mut app = App::new("clipboard-read = \"allow\"");
        let primary = "\x1b]5522;type=read:loc=primary;dGV4dC9wbGFpbg==\x1b\\";
        assert_eq!(app.output(TAB, primary), []);
        assert!(app.replies(TAB).contains("status=ENOSYS"));
        app.output(TAB, "\x1b]52;p;aGVsbG8=\x07");
        assert_eq!(app.text().as_deref(), Some("secret"));
    }

    #[test]
    fn a_write_follows_the_config() {
        let copy = "\x1b]52;c;aGVsbG8=\x07";
        let mut app = App::new("");
        assert_eq!(app.output(TAB, copy), []);
        assert_eq!(app.text().as_deref(), Some("hello"));

        let mut app = App::new("clipboard-write = \"deny\"");
        assert_eq!(app.output(TAB, copy), []);
        assert_eq!(app.text().as_deref(), Some("secret"));

        app.reload("clipboard-write = \"ask\"");
        for (answer, expected) in [(Answer::Deny, "secret"), (ALLOW, "hello")] {
            let prompt = app.prompt(TAB, copy);
            let wanted = app.clipboard.prompt(prompt).unwrap();
            assert_eq!(wanted.contents(), [("text/plain", &b"hello"[..])]);
            assert!(!wanted.is_tmux());
            app.answer(prompt, answer);
            assert_eq!(app.text().as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_kitty_write_has_several_types() {
        // Text, a second text and HTML.
        let write = "\x1b]5522;type=write\x1b\\\
                     \x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;Zm91cg==\x1b\\\
                     \x1b]5522;type=wdata:mime=VVRGOF9TVFJJTkc=;aGlkZGVu\x1b\\\
                     \x1b]5522;type=wdata:mime=dGV4dC9odG1s;PGI+Zm91cjwvYj4=\x1b\\\
                     \x1b]5522;type=wdata\x1b\\";
        let mut app = App::new("clipboard-write = \"ask\"");
        let prompt = app.prompt(TAB, write);
        let shown =
            crate::clipboard_prompt::preview(&app.clipboard.prompt(prompt).unwrap().contents());
        for text in ["four", "hidden", "<b>four</b>"] {
            assert!(shown.contains(text), "{shown:?}");
        }
        app.answer(prompt, Answer::Deny);
        assert!(app.replies(TAB).contains(DENIED));
        assert_eq!(app.text().as_deref(), Some("secret"));

        let prompt = app.prompt(TAB, write);
        app.answer(prompt, ALLOW);
        assert!(app.replies(TAB).contains("status=DONE"));
        assert_eq!(app.text().as_deref(), Some("four"));
        let html = read_data(&app.board, "text/html");
        assert_eq!(html.as_deref(), Some(&b"<b>four</b>"[..]));

        // The limit counts all of it.
        app.reload("clipboard-write-limit-bytes = 8");
        assert_eq!(app.output(TAB, write), []);
        assert!(app.replies(TAB).contains("status=EFBIG"));
    }

    #[test]
    fn a_tmux_pane_can_copy() {
        let mut app = App::new("");
        let now = app.now;
        let copy = |app: &mut App, text: &str| {
            let text = text.to_string();
            app.clipboard.tmux_copy(&app.panes, TAB, PANE, text, now)
        };
        assert_eq!(copy(&mut app, "one"), None);
        assert_eq!(app.text().as_deref(), Some("one"));

        app.reload("clipboard-write = \"ask\"");
        let prompt = copy(&mut app, "two").unwrap();
        assert!(app.clipboard.prompt(prompt).unwrap().is_tmux());
        // Another one is dropped.
        assert_eq!(copy(&mut app, "three"), None);
        app.answer(prompt, ALLOW);
        assert_eq!(app.text().as_deref(), Some("two"));

        app.reload("clipboard-write = \"deny\"");
        assert_eq!(copy(&mut app, "four"), None);
        assert_eq!(app.text().as_deref(), Some("two"));
    }

    #[test]
    fn a_paste_lets_the_program_read_once() {
        let mut app = App::new("");
        assert!(!app.clipboard.paste_event(&mut app.engine(TAB)));
        app.output(TAB, "\x1b[?5522h");
        assert!(app.clipboard.paste_event(&mut app.engine(TAB)));
        let event = app.replies(TAB);
        assert!(!event.contains(SECRET), "{event:?}");
        let (_, password) = event.split_once(":pw=").unwrap();
        let password = password.split('\x1b').next().unwrap();
        let read =
            format!("\x1b]5522;type=read:pw={password}:name=TkFNRQ==;dGV4dC9wbGFpbg==\x1b\\");
        assert_eq!(app.output(TAB, &read), []);
        assert!(app.replies(TAB).contains(SECRET));
        app.prompt(TAB, &read);

        // Without permission to read, a paste is the text itself.
        app.reload("clipboard-read = \"deny\"");
        assert!(!app.clipboard.paste_event(&mut app.engine(TAB)));
    }
}
