//! Copy, paste, what programs ask of the clipboard, and links.

use super::*;
use crate::config::CopyOnSelect;
use objc2_app_kit::NSPasteboard;

/// What programs asked of the clipboard in one tick.
#[derive(Default)]
pub(super) struct ClipboardEvents {
    pub(super) requests: Vec<(TabId, SurfaceId, ClipboardRequest)>,
    /// The surface that runs `tmux -CC`, the pane's surface and the request.
    pub(super) tmux_requests: Vec<((TabId, SurfaceId), SurfaceId, ClipboardRequest)>,
}

/// Whether the user is looking at a tab: it is the selected one in the window with the focus.
fn is_in_front(tabs: &HashMap<TabId, Tab>, tab: TabId) -> bool {
    tabs.get(&tab).is_some_and(|tab| tab.window.isKeyWindow())
}

impl Panes for HashMap<TabId, Tab> {
    fn is_open(&self, tab: TabId, surface: SurfaceId) -> bool {
        self.get(&tab)
            .and_then(|tab| tab.surfaces.get(&surface))
            .is_some_and(|surface| !surface.is_dead())
    }

    fn is_current(&self, tab: TabId, surface: SurfaceId, request: &ClipboardRequest) -> bool {
        let Some(pane) = self.get(&tab).and_then(|tab| tab.surfaces.get(&surface)) else {
            return false;
        };
        match pane.display_source() {
            Some(source) => tmux_session_of(self, source)
                .is_some_and(|s| s.is_clipboard_request_current(surface, request)),
            None => pane.engine().is_clipboard_request_current(request) && !pane.is_dead(),
        }
    }

    fn answer_read(
        &mut self,
        tab: TabId,
        surface: SurfaceId,
        request: ReadRequest,
        reply: ReadReply<'_>,
    ) {
        let Some(pane) = self.get(&tab).and_then(|tab| tab.surfaces.get(&surface)) else {
            return;
        };
        let Some(source) = pane.display_source() else {
            pane.engine().answer_clipboard_read(request, reply);
            return;
        };
        let control = self
            .get_mut(&source.control_tab)
            .and_then(|tab| tab.surfaces.get_mut(&source.control_surface));
        if let Some(control) = control
            && let Some(session) = &mut control.tmux
        {
            for command in session.answer_clipboard_read(surface, request, reply) {
                control.send_pty(&command);
            }
        }
    }

    fn answer_write(
        &mut self,
        tab: TabId,
        surface: SurfaceId,
        request: WriteRequest,
        reply: WriteReply,
    ) {
        let pane = self.get(&tab).and_then(|tab| tab.surfaces.get(&surface));
        // tmux panes only have OSC 52, which has no reply to a write.
        if let Some(pane) = pane.filter(|pane| pane.display_source().is_none()) {
            pane.engine().answer_clipboard_write(request, reply);
        }
    }

    fn title(&self, tab: TabId, surface: SurfaceId) -> Option<String> {
        let pane = self.get(&tab)?.surfaces.get(&surface)?;
        let Some(source) = pane.display_source() else {
            return pane.engine().title();
        };
        let terminal = tmux_session_of(self, source)?.pane_terminal(surface)?;
        Some(String::from_utf8_lossy(terminal.get_title()?).into_owned())
    }

    fn focused(&self, tab: TabId) -> Option<(SurfaceId, String)> {
        let tab = self.get(&tab)?;
        Some((tab.tree.focused(), tab.last_title.borrow().clone()))
    }
}

impl ControllerState {
    /// Where the clipboard prompt says that a program runs.
    fn clipboard_place(&self, tab: TabId) -> Option<Place> {
        if tab == QUICK_TERMINAL_TAB {
            return Some(Place::QuickTerminal);
        }
        let tab = self.tabs.get(&tab)?;
        let number = tab
            .window
            .tabbedWindows()
            .filter(|windows| windows.count() > 1)
            .and_then(|windows| windows.iter().position(|window| window == tab.window))
            .map(|index| index + 1);
        Some(Place::Tab(number))
    }
}

/// The URL at column `col` of `rows[row]` (R7 slice 3): the OSC8
/// hyperlink URI if the cell carries one, otherwise a URL found in the text,
/// which can go on over wrapped rows. `None` if the cell isn't over a link.
/// Without `osc8`, the OSC 8 hyperlink is ignored.
pub(super) fn url_at_cell(
    rows: &[qwertty_term_vt::snapshot::SnapshotRow],
    col: usize,
    row: usize,
    osc8: bool,
) -> Option<String> {
    use qwertty_term_vt::page::hyperlink::LinkKey;
    let cell = rows.get(row)?.cells.get(col)?;
    // OSC8 link: the cell carries the URI directly (via its `LinkKey`).
    if let Some(key) = cell.link.as_ref().filter(|_| osc8) {
        let uri = match key {
            LinkKey::Implicit(_, uri) | LinkKey::Explicit(_, uri) => uri,
        };
        return Some(String::from_utf8_lossy(uri).into_owned());
    }
    let url = qwertty_term_renderer::link::url_at(
        rows.len(),
        |y| &rows[y].cells,
        |y| rows[y].wrapped,
        col,
        row,
    )?;
    Some(url.text)
}

/// What `copy-on-select` does with selected text.
#[derive(Debug, Clone, Copy)]
pub(super) struct SelectionCopy {
    to: CopyOnSelect,
    /// Whether to leave out trailing spaces (`clipboard-trim-trailing-spaces`).
    trim: bool,
}

impl SelectionCopy {
    /// Copy the text that `selected` returns, given whether to trim it. Port of
    /// `setSelectionAndCopy` (`Surface.zig:2517` at `44d45fd82`).
    pub(super) fn copy(self, selected: impl FnOnce(bool) -> Option<String>) {
        use crate::clipboard::{pasteboard, selection_pasteboard};
        self.copy_to(selected, &pasteboard(), &selection_pasteboard());
    }

    fn copy_to(
        self,
        selected: impl FnOnce(bool) -> Option<String>,
        clipboard: &NSPasteboard,
        selection: &NSPasteboard,
    ) {
        if self.to == CopyOnSelect::None {
            return;
        }
        let Some(text) = selected(self.trim) else {
            return;
        };
        if matches!(self.to, CopyOnSelect::Clipboard | CopyOnSelect::Both) {
            crate::clipboard::write_text(clipboard, &text);
        }
        if matches!(self.to, CopyOnSelect::Primary | CopyOnSelect::Both) {
            crate::clipboard::write_text(selection, &text);
        }
    }
}

impl ControllerState {
    pub(super) fn selection_copy(&self) -> SelectionCopy {
        SelectionCopy {
            to: self.copy_on_select,
            trim: self.clipboard_trim_trailing_spaces,
        }
    }
}

impl Controller {
    /// Override the unsafe-paste confirmation answer (smoke/test): `Some(true)`
    /// = confirm, `Some(false)` = decline, `None` = show the real modal.
    pub fn set_paste_confirm_hook(&self, answer: Option<bool>) {
        self.0.borrow_mut().paste_confirm_hook = answer;
    }

    /// Whether pasting `text` into `surface` would be gated as unsafe under the
    /// current `clipboard-paste-protection` config (smoke/test): folds in the
    /// pane's live bracketed-paste mode.
    pub fn paste_is_unsafe(&self, tab: TabId, surface: SurfaceId, text: &str) -> bool {
        let bracketed = self.pane_bracketed_paste(tab, surface).unwrap_or(false);
        crate::paste::is_unsafe(text, bracketed, self.0.borrow().paste_protection)
    }

    /// Whether the program in a pane has bracketed paste on, or `None` if there is no such pane.
    fn pane_bracketed_paste(&self, tab: TabId, surface: SurfaceId) -> Option<bool> {
        let state = self.0.borrow();
        let s = state.tabs.get(&tab)?.surfaces.get(&surface)?;
        Some(match s.display_source() {
            // The engine of a tmux pane's surface is empty, so ask the session.
            Some(source) => tmux_session_of(&state.tabs, source)
                .is_some_and(|session| session.bracketed_paste(surface)),
            None => s.engine().bracketed_paste(),
        })
    }

    /// Paste `text` into `surface` through the full hardened paste path
    /// (bracketed detection + `clipboard-paste-protection` + confirm hook),
    /// without going through `NSPasteboard`. Shared by the clipboard-smoke hook
    /// and the middle-click primary paste.
    pub(super) fn paste_text(&self, tab: TabId, surface: SurfaceId, text: &str) {
        // Like upstream, an empty paste sends nothing, not even the bracketed paste markers.
        if text.is_empty() {
            return;
        }
        let Some(bracketed) = self.pane_bracketed_paste(tab, surface) else {
            return;
        };
        let protection = self.0.borrow().paste_protection;
        if crate::paste::is_unsafe(text, bracketed, protection) && !self.confirm_unsafe_paste(text)
        {
            return;
        }
        self.write_paste(tab, surface, text, bracketed);
    }

    /// Smoke/test hook: record clicked link targets instead of opening them.
    pub fn set_link_recording(&self) {
        self.0.borrow_mut().recorded_links = Some(Vec::new());
    }

    /// The link targets clicked since [`Self::set_link_recording`].
    pub fn recorded_links(&self) -> Vec<String> {
        self.0.borrow().recorded_links.clone().unwrap_or_default()
    }

    /// Paste `text` into `surface` as if from the clipboard (smoke/test).
    pub fn paste_text_for_test(&self, tab: TabId, surface: SurfaceId, text: &str) {
        self.paste_text(tab, surface, text);
    }

    /// Copy `surface`'s selection to the system clipboard (no-op without one),
    /// honoring `clipboard-trim-trailing-spaces`.
    pub(super) fn copy_surface_selection(&self, tab: TabId, surface: SurfaceId) {
        let (trim, clear_on_copy) = {
            let state = self.0.borrow();
            (
                state.clipboard_trim_trailing_spaces,
                state.selection_clear_on_copy,
            )
        };
        let state = self.0.borrow();
        let Some(s) = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface)) else {
            return;
        };
        // Read + copy under a scoped engine lock, then release it before the
        // clear (`engine()` returns a `MutexGuard` — re-locking it while the
        // first guard is live would deadlock).
        let copied = {
            if let Some(text) = s.engine().selection_string_opt(trim) {
                crate::clipboard::write(&text);
                true
            } else {
                false
            }
        };
        // `selection-clear-on-copy`: drop the selection after an explicit copy
        // (this path is the `copy_to_clipboard` action only, never
        // copy-on-select — that goes through `selection_release`).
        if copied && clear_on_copy {
            s.engine().clear_selection();
        }
    }

    /// Paste the system clipboard into `surface`'s pty (bracketed if the
    /// program enabled bracketed paste). Honors `clipboard-paste-protection`:
    /// an unsafe paste (newline / bracketed-end sequence) prompts for
    /// confirmation first (a modal alert), and only proceeds if the user
    /// confirms.
    ///
    /// A program that set mode 5522 hears which types there are instead, and then reads the one it
    /// wants.
    pub(super) fn paste_into_surface(&self, tab: TabId, surface: SurfaceId) {
        if self.send_paste_event(tab, surface) {
            return;
        }
        let Some(text) = crate::clipboard::read() else {
            return;
        };
        self.paste_text(tab, surface, &text);
    }

    /// Paste the selection clipboard into `surface`, with the same checks as any other paste.
    /// Returns whether there was something to paste.
    ///
    /// A program that set mode 5522 gets the text too, and not a list of types to choose from.
    /// It would have to read them from a primary selection, which macOS doesn't have.
    pub(super) fn paste_selection_into_surface(&self, tab: TabId, surface: SurfaceId) -> bool {
        let text = crate::clipboard::read_text(&crate::clipboard::selection_pasteboard());
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return false;
        };
        self.paste_text(tab, surface, &text);
        true
    }

    /// Write `text` to `surface`'s pty as a paste (bracketed if `bracketed`).
    /// Split out so the confirmed and direct paths share the encoding.
    fn write_paste(&self, tab: TabId, surface: SurfaceId, text: &str, bracketed: bool) {
        let payload = crate::paste::encode(text, bracketed);
        // A display-only tmux pane has no pty, so `send_pty` would silently drop
        // the paste; route it to tmux as `send-keys`, exactly like keyboard input.
        let src = {
            let state = self.0.borrow();
            match state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface)) {
                Some(s) => s.display_source(),
                None => return,
            }
        };
        let mut state = self.0.borrow_mut();
        match src {
            Some(src) => self.route_keys_to_tmux(&mut state, src, surface, &payload),
            None => {
                if let Some(s) = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface)) {
                    s.send_pty(&payload);
                }
            }
        }
    }

    /// Tell the program in `surface` about a paste, if it wants that. Returns whether it did.
    fn send_paste_event(&self, tab: TabId, surface: SurfaceId) -> bool {
        let state = self.0.borrow();
        let surface = state.tabs.get(&tab).and_then(|t| t.surfaces.get(&surface));
        surface.is_some_and(|s| state.program_clipboard.paste_event(&mut s.engine()))
    }

    /// Handle what programs asked of the clipboard in a tick.
    pub(super) fn handle_clipboard_events(&self, events: ClipboardEvents) {
        let now = std::time::Instant::now();
        let ready = {
            let state = &mut *self.0.borrow_mut();
            let tabs = &state.tabs;
            let clipboard = &mut state.program_clipboard;
            clipboard.take_ready(tabs, |tab| is_in_front(tabs, tab))
        };
        let own = events.requests.into_iter();
        let own = own.map(|(tab, surface, request)| PaneRequest {
            tab,
            surface,
            source: (tab, surface),
            request,
        });
        let tmux = events.tmux_requests.into_iter();
        let tmux = tmux.filter_map(|(control, pane, request)| {
            let tab = self.tab_of_tmux_pane(control, pane)?;
            Some(PaneRequest {
                tab,
                surface: pane,
                source: control,
                request,
            })
        });
        for request in ready.into_iter().chain(own).chain(tmux) {
            let tab = request.tab;
            let outcome = {
                let state = &mut *self.0.borrow_mut();
                let in_front = is_in_front(&state.tabs, tab);
                let clipboard = &mut state.program_clipboard;
                clipboard.request(&mut state.tabs, request, in_front, now)
            };
            match outcome {
                Outcome::Done => {}
                Outcome::Prompt(id) => self.open_clipboard_prompt(id),
                Outcome::Waiting => self.mark_waiting_tab(tab),
            }
        }
    }

    /// Point the user to a tab whose program waits for them: a mark on the tab like that of the bell,
    /// and one bounce in the Dock if they are in another app.
    fn mark_waiting_tab(&self, tab: TabId) {
        let state = self.0.borrow();
        if let Some(tab) = state.tabs.get(&tab) {
            tab.bell_ringing.set(true);
        }
        let app = NSApplication::sharedApplication(state.mtm);
        drop(state);
        app.requestUserAttention(objc2_app_kit::NSRequestUserAttentionType::InformationalRequest);
    }

    /// Show a clipboard prompt from the run loop. An alert blocks its caller, which here is the
    /// tick that serves all panes.
    fn open_clipboard_prompt(&self, id: PromptId) {
        let controller = self.clone();
        let block = block2::RcBlock::new(move |_timer| controller.run_clipboard_prompt(id));
        // SAFETY: the timer runs on the main run loop, so the block stays on this thread.
        unsafe {
            objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(
                0.0, false, &block,
            );
        }
    }

    /// Show a clipboard prompt and carry out the answer. No controller borrow is held while the
    /// alert is open, and the panes are still served: other programs hear that they are denied, and
    /// the alert closes when the program's tab does.
    fn run_clipboard_prompt(&self, id: PromptId) {
        if !self.keep_clipboard_prompt_open(id) {
            return;
        }
        let alert = {
            let state = self.0.borrow();
            state.program_clipboard.prompt(id).and_then(|wanted| {
                let place = state.clipboard_place(wanted.tab)?;
                let pane = wanted.pane(&state.tabs)?;
                Some((clipboard_alert(state.mtm, wanted, place, &pane), state.mtm))
            })
        };
        let Some((alert, mtm)) = alert else {
            // An open prompt would keep all others from opening.
            self.answer_clipboard_prompt(id, Answer::Deny);
            return;
        };

        let controller = self.clone();
        let window = alert.window();
        let block = block2::RcBlock::new(move |_timer| {
            controller.tick_service();
            let app = NSApplication::sharedApplication(mtm);
            // Leave an alert alone that something else opened on top.
            if !controller.keep_clipboard_prompt_open(id)
                && app.modalWindow().as_ref() == Some(&window)
            {
                app.abortModal();
            }
        });
        // SAFETY: the timer runs on the main run loop, so the block stays on this thread. The mode
        // is a constant string that AppKit always provides.
        let timer = unsafe {
            let timer = objc2_foundation::NSTimer::timerWithTimeInterval_repeats_block(
                1.0 / 60.0,
                true,
                &block,
            );
            NSRunLoop::currentRunLoop()
                .addTimer_forMode(&timer, objc2_app_kit::NSModalPanelRunLoopMode);
            timer
        };
        let response = alert.runModal();
        timer.invalidate();
        alert.window().orderOut(None);

        let is_checked = alert
            .suppressionButton()
            .is_some_and(|b| b.state() == objc2_app_kit::NSControlStateValueOn);
        let answer = clipboard_prompt::answer(response, alert.showsSuppressionButton(), is_checked);
        self.answer_clipboard_prompt(id, answer);
    }

    fn answer_clipboard_prompt(&self, id: PromptId, answer: Answer) {
        let state = &mut *self.0.borrow_mut();
        let now = std::time::Instant::now();
        let clipboard = &mut state.program_clipboard;
        clipboard.answer(&mut state.tabs, id, answer, now);
    }

    fn keep_clipboard_prompt_open(&self, id: PromptId) -> bool {
        let state = &mut *self.0.borrow_mut();
        let now = std::time::Instant::now();
        let clipboard = &mut state.program_clipboard;
        clipboard.keep_prompt_open(&mut state.tabs, id, now)
    }

    /// The tab that shows a tmux pane.
    fn tab_of_tmux_pane(&self, control: (TabId, SurfaceId), pane: SurfaceId) -> Option<TabId> {
        let state = self.0.borrow();
        state.tabs.iter().find_map(|(id, tab)| {
            let source = tab.surfaces.get(&pane)?.display_source()?;
            ((source.control_tab, source.control_surface) == control).then_some(*id)
        })
    }

    /// Open a link found in terminal output, after the checks in [`crate::links`].
    pub(super) fn open_link(&self, target: &str, mtm: MainThreadMarker) {
        if let Some(links) = &mut self.0.borrow_mut().recorded_links {
            links.push(target.to_string());
            return;
        }
        crate::links::open_untrusted(target, &mut crate::links::WorkspaceHost { mtm });
    }

    /// Show a modal confirmation for an unsafe paste; returns whether the user
    /// chose to paste anyway. No controller borrow is held across the modal
    /// (`runModal` spins its own run loop, which can re-enter the controller).
    fn confirm_unsafe_paste(&self, text: &str) -> bool {
        let mtm = self.0.borrow().mtm;
        // The smoke can't drive a modal; a test hook lets it answer
        // deterministically (see `set_paste_confirm_hook`).
        if let Some(answer) = self.0.borrow().paste_confirm_hook {
            return answer;
        }
        let alert = objc2_app_kit::NSAlert::new(mtm);
        let lines = text.lines().count().max(1);
        alert.setMessageText(&NSString::from_str("Paste multiple lines?"));
        alert.setInformativeText(&NSString::from_str(&format!(
            "The clipboard contains {lines} lines of text. Pasting it may run \
             commands. Paste anyway?"
        )));
        alert.addButtonWithTitle(&NSString::from_str("Paste"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        // NSAlertFirstButtonReturn == 1000 ("Paste").
        let response = alert.runModal();
        response == objc2_app_kit::NSAlertFirstButtonReturn
    }
}

/// The clipboard prompt. "Allow" is its second button.
fn clipboard_alert(
    mtm: MainThreadMarker,
    wanted: &ClipboardUse,
    place: Place,
    pane: &Pane,
) -> Retained<objc2_app_kit::NSAlert> {
    let action = wanted.action();
    let contents = wanted.contents();

    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(match action {
        Action::Read => "Allow a program to read the clipboard?",
        Action::Write => "Allow a program to replace the clipboard?",
    }));
    let message = clipboard_prompt::message(action, place, pane);
    alert.setInformativeText(&NSString::from_str(&message));
    let image = clipboard_prompt::image(action, &contents).map(|image| {
        // An empty size means the image's own.
        let size = NSSize::new(0.0, 0.0);
        let new = objc2_app_kit::NSImage::alloc();
        objc2_app_kit::NSImage::initWithCGImage_size(new, &image, size)
    });
    let preview = clipboard_prompt::preview(&contents);
    let view = clipboard_preview_view(mtm, &preview, image.as_deref());
    alert.setAccessoryView(Some(&view));
    for title in clipboard_prompt::BUTTONS {
        alert.addButtonWithTitle(&NSString::from_str(title));
    }
    let deny = alert.buttons().objectAtIndex(0);
    view.addSubview(&escape_button(mtm, &deny));
    if wanted.can_remember() {
        alert.setShowsSuppressionButton(true);
        if let Some(button) = alert.suppressionButton() {
            button.setTitle(&NSString::from_str(
                "Don’t ask again for this program in this tab",
            ));
        }
    }
    // The focus starts on the last button, where the space bar would press "Allow". The user may be
    // typing when the prompt opens. Only a finished layout keeps this.
    alert.layout();
    alert.window().setInitialFirstResponder(Some(&deny));
    alert
}

/// An invisible button that makes Escape press `button`, which has another key already. AppKit
/// itself gives Escape only to a button titled "Cancel".
fn escape_button(
    mtm: MainThreadMarker,
    button: &objc2_app_kit::NSButton,
) -> Retained<objc2_app_kit::NSButton> {
    let escape = objc2_app_kit::NSButton::initWithFrame(
        objc2_app_kit::NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
    );
    escape.setTitle(&NSString::new());
    objc2_app_kit::NSAccessibility::setAccessibilityElement(&*escape, false);
    escape.setTransparent(true);
    escape.setRefusesFirstResponder(true);
    escape.setKeyEquivalent(&NSString::from_str("\u{1b}"));
    // SAFETY: the target is a button, which has this method with a sender as its argument. The
    // alert keeps both buttons.
    unsafe {
        escape.setTarget(Some(button));
        escape.setAction(Some(sel!(performClick:)));
    }
    escape
}

define_class!(
    // SAFETY: NSTextView has no subclassing requirements that this breaks; no Drop.
    #[unsafe(super(objc2_app_kit::NSTextView))]
    #[name = "QwerttyTermPreviewText"]
    #[thread_kind = MainThreadOnly]
    /// Text that leaves Return and Escape to the buttons of its window, also after a click on it.
    /// Other keys still scroll it.
    struct PreviewText;

    impl PreviewText {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &objc2_app_kit::NSEvent) {
            let window = self.window();
            if !window.is_some_and(|window| window.performKeyEquivalent(event)) {
                // SAFETY: this is the method that is overridden here.
                unsafe { msg_send![super(self), keyDown: event] }
            }
        }
    }
);

impl PreviewText {
    pub(super) fn new(mtm: MainThreadMarker, size: NSSize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
        // SAFETY: `initWithFrame:` is a designated initializer of NSTextView.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

/// The part of the clipboard prompt that shows the data: the text, below the image if there is one.
fn clipboard_preview_view(
    mtm: MainThreadMarker,
    text: &str,
    image: Option<&objc2_app_kit::NSImage>,
) -> Retained<NSView> {
    const WIDTH: f64 = 420.0;
    const TEXT_HEIGHT: f64 = 120.0;
    const IMAGE_HEIGHT: f64 = 160.0;
    const GAP: f64 = 8.0;
    let rect = |y, height| NSRect::new(NSPoint::new(0.0, y), NSSize::new(WIDTH, height));
    let height = TEXT_HEIGHT + image.map_or(0.0, |_| GAP + IMAGE_HEIGHT);
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, height));

    // A program may have chosen the text, so a frame sets it apart from the app's own words. The
    // scroller stays visible while there is more to see.
    let scroll = objc2_app_kit::NSScrollView::initWithFrame(
        objc2_app_kit::NSScrollView::alloc(mtm),
        rect(0.0, TEXT_HEIGHT),
    );
    scroll.setHasVerticalScroller(true);
    scroll.setBorderType(objc2_app_kit::NSBorderType::BezelBorder);
    scroll.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Legacy);
    scroll.setAutohidesScrollers(true);
    let label = PreviewText::new(mtm, scroll.contentSize());
    // The text gets narrower when the scroller appears.
    label.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
    label.setEditable(false);
    label.setFont(Some(&objc2_app_kit::NSFont::systemFontOfSize(12.0)));
    label.setString(&NSString::from_str(text));
    scroll.setDocumentView(Some(&label));
    view.addSubview(&scroll);

    if let Some(image) = image {
        let image_view = objc2_app_kit::NSImageView::initWithFrame(
            objc2_app_kit::NSImageView::alloc(mtm),
            rect(TEXT_HEIGHT + GAP, IMAGE_HEIGHT),
        );
        image_view.setImage(Some(image));
        view.addSubview(&image_view);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::{PrivatePasteboard, read_text, write_text};

    #[test]
    fn selected_text_goes_where_the_setting_says() {
        const OLD: &str = "old";
        const NEW: &str = "new";
        for (to, in_clipboard, in_selection) in [
            (CopyOnSelect::None, OLD, OLD),
            (CopyOnSelect::Primary, OLD, NEW),
            (CopyOnSelect::Clipboard, NEW, OLD),
            (CopyOnSelect::Both, NEW, NEW),
        ] {
            let (clipboard, selection) = (PrivatePasteboard::new(), PrivatePasteboard::new());
            write_text(&clipboard, OLD);
            write_text(&selection, OLD);
            let copy = SelectionCopy { to, trim: true };
            let contents = || {
                (
                    read_text(&clipboard).unwrap(),
                    read_text(&selection).unwrap(),
                )
            };

            // Without a selection, the clipboards stay as they are.
            copy.copy_to(|_| None, &clipboard, &selection);
            assert_eq!(contents(), (OLD.into(), OLD.into()), "{to:?}");

            let selected = |trim: bool| {
                assert!(trim);
                Some(NEW.to_string())
            };
            copy.copy_to(selected, &clipboard, &selection);
            assert_eq!(
                contents(),
                (in_clipboard.into(), in_selection.into()),
                "{to:?}"
            );
        }
    }
}
