//! Headless tmux control mode viewer. Port of `terminal/tmux/viewer.zig` (Ghostty 1.1.0), extended
//! with the commands that an app needs (ADR 004 and ADR 006).
//!
//! A [`Viewer`] is a tmux control mode client. It consumes [`Notification`]s, keeps the session's
//! windows and panes with a [`Terminal`] for each pane, and returns [`Action`]s that say what to do
//! next. It has no UI: read the windows and panes from [`Viewer::windows`], [`Viewer::pane`] and
//! [`Viewer::pane_rects`].
//!
//! Create one on [`Notification::Enter`], pass every notification to [`Viewer::next`], and drop it
//! after [`Action::Exit`].
//!
//! ## Differences from upstream
//!
//! - It resizes the terminals of existing panes when the layout changes, declares the client's
//!   size, tracks the active pane, and sends input and window commands.
//! - It decodes the escapes in `%output`. Upstream passes them to the terminal as they are.
//! - For a pane on its alternate screen, tmux's plain `capture-pane` returns the alternate screen,
//!   and `-a` returns the primary one. Upstream has them the other way around.
//! - For a pane without history, tmux returns the first visible line as history. That line is
//!   dropped.
//! - It starts every captured line in the first column. tmux separates them with only a line feed,
//!   which upstream passes on, so each line starts where the previous one ended.
//! - It asks for the state of the panes in every window. Upstream only gets the current window's.
//! - A pane whose state can't be parsed keeps its content. Upstream ends the session.

use std::collections::VecDeque;
use std::fmt;

use crate::clipboard::{
    ClipboardAccess, ClipboardRequest, ReadProtocol, ReadReply, ReadRequest, WriteData,
};
use crate::csi::EraseDisplay;
use crate::kitty::image::decode_png;
use crate::modes::Mode;
use crate::page::size::CellCountInt;
use crate::screen::cursor::CursorStyle;
use crate::stream::{Stream, TerminalHandler};
use crate::terminal::{
    CellSize, Colors, MouseEvent, MouseFormat, Options, ScreenKey, Terminal, TerminalResize,
};
use crate::tmux::control::{Notification, unescape_output};
use crate::tmux::layout::{Content, Layout};
use crate::tmux::output::{self, Value, Variable};

#[cfg(test)]
mod tests;

/// The variables requested by `list-windows -F`, in order. Port of upstream
/// `Format.list_windows.vars`.
const LIST_WINDOWS_VARS: &[Variable] = &[
    Variable::SessionId,
    Variable::WindowId,
    Variable::WindowWidth,
    Variable::WindowHeight,
    Variable::WindowLayout,
];

/// The delimiter for the `list-windows` format (a space — none of the requested
/// values contain one).
const LIST_WINDOWS_DELIM: u8 = b' ';

/// The variables requested by `list-panes -F`, in order. Port of upstream
/// `Format.list_panes.vars`. The delimiter is `;`.
const LIST_PANES_VARS: &[Variable] = &[
    Variable::PaneId,
    Variable::CursorX,
    Variable::CursorY,
    Variable::CursorFlag,
    Variable::CursorShape,
    Variable::CursorColour,
    Variable::CursorBlinking,
    Variable::AlternateOn,
    Variable::AlternateSavedX,
    Variable::AlternateSavedY,
    Variable::InsertFlag,
    Variable::WrapFlag,
    Variable::KeypadFlag,
    Variable::KeypadCursorFlag,
    Variable::OriginFlag,
    Variable::MouseAllFlag,
    Variable::MouseButtonFlag,
    Variable::MouseStandardFlag,
    Variable::MouseUtf8Flag,
    Variable::MouseSgrFlag,
    Variable::FocusFlag,
    Variable::BracketedPaste,
    Variable::ScrollRegionUpper,
    Variable::ScrollRegionLower,
    Variable::PaneTabs,
];

const LIST_PANES_DELIM: u8 = b';';

/// The variables requested by `display-message -p` for the tmux version.
const TMUX_VERSION_VARS: &[Variable] = &[Variable::Version];
const TMUX_VERSION_DELIM: u8 = b' ';

/// What a command with several responses prints last.
const ALL_SENT: &str = "all-sent";
/// The most bytes in one `send-keys`. tmux rejects a command with some thousands of arguments, and a
/// short one costs it no more per byte.
const MAX_KEYS: usize = 256;
/// The most input that is sent to tmux before other commands get their turn.
const MAX_INPUT: usize = 32 * MAX_KEYS;
/// The most clipboard reads that wait at a time. Later ones get no answer.
const MAX_CLIPBOARD_READS: usize = 16;

/// An action the caller (native layer / termio) must perform as a result of
/// feeding a notification. Port of `viewer.zig`'s `Action` union.
///
/// Upstream's `windows` action carries a `[]const Window` slice; because this
/// model is queryable, [`Action::WindowsChanged`] is a *signal* and the caller
/// reads the current tree via [`Viewer::windows`] / [`Viewer::pane_rects`].
/// This avoids threading borrowed slices through the reducer's return value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// tmux closed the control-mode connection (or the Viewer became defunct).
    /// The caller should tear down the native surfaces for this Viewer.
    Exit,

    /// Send these bytes to tmux verbatim (they already include the trailing
    /// newline). Port of `Action.command`.
    Command(Vec<u8>),

    /// The window/pane tree changed (windows added/removed, panes
    /// added/removed, or a layout changed). The caller diffs the new tree
    /// (via [`Viewer::windows`]) against its native surfaces. Window IDs are
    /// stable for a Viewer's lifetime, matching tmux. Port of `Action.windows`.
    WindowsChanged,

    /// The session's current window changed, for example by `select-window` in another client. The
    /// window may not be in [`Viewer::windows`] yet. Port of `Action.active_window`.
    ActiveWindow(usize),
}

/// A command the Viewer has sent to tmux and is waiting for a `%begin`/`%end`
/// block response for. Port of `viewer.zig`'s `Command` union. Only one command
/// is in flight at a time (the head of the queue), so responses correlate
/// unambiguously.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    /// `list-windows`: refresh the whole window list + layouts.
    ListWindows,
    /// `capture-pane` history (scrollback) for a pane, on the given screen.
    PaneHistory { id: usize, alternate: bool },
    /// `capture-pane` visible area for a pane, on the given screen.
    PaneVisible { id: usize, alternate: bool },
    /// `list-panes`: capture cursor/mode state for all panes.
    PaneState,
    /// `display-message`: fetch the tmux server version.
    TmuxVersion,
    /// `send-keys`: deliver keyboard input to a pane (ADR 006 slice 5d), byte
    /// for byte. Unlike the other commands this is a *write*: its
    /// `%begin`/`%end` response carries no data we consume, it only advances
    /// the command queue. Input longer than [`MAX_KEYS`] takes several
    /// `send-keys`, so it ends with [`ALL_SENT`].
    SendKeys { pane_id: usize, input: Private },
    /// `split-window`: split a tmux pane (ADR 006 slice 5e — tmux-aware native
    /// actions). A native Cmd-D / split keybind targeting a tmux-managed tab is
    /// redirected here instead of mutating the native `SplitTree`; the resulting
    /// `%layout-change` reconcile creates+renders the new pane. `horizontal`
    /// selects a left/right split (`-h`) vs a top/bottom split (`-v`); `before`
    /// (`-b`) places the new pane before (left/above) the target. A *write*
    /// command: its `%begin`/`%end` reply carries nothing, it only advances the
    /// queue.
    SplitWindow {
        pane_id: usize,
        horizontal: bool,
        before: bool,
    },
    /// `new-window`: create a new tmux window (ADR 006 slice 5e). A native
    /// Cmd-T / new-tab while focus is in a tmux window is redirected here
    /// (Josh's iTerm2-style choice): tmux emits `%window-add`, the reconcile
    /// spawns a fresh native tab in the same session. A *write* command.
    NewWindow,
    /// `kill-pane`: close a tmux pane (ADR 006 slice 5e). A native Cmd-W /
    /// close-surface on a tmux pane is redirected here instead of mutating the
    /// native tree; tmux's `%layout-change` (or `%window-close` for the last
    /// pane) reconcile removes the native surface/tab. A *write* command.
    KillPane { pane_id: usize },
    /// `kill-window`: close a whole tmux window (ADR 006 slice 5e — the
    /// close-tab redirect). A native tab close (the tab's red button / close
    /// button) on a tmux-managed tab is redirected here instead of closing the
    /// native tab directly (I3); tmux removes the window and the native tab is
    /// dropped by the follow-up `list-windows` refresh (see
    /// [`Viewer::received_command_output`]). A *write* command.
    KillWindow { window_id: usize },
    /// `select-pane`: make a tmux pane the window's active pane (ADR 006 slice
    /// 5e — focus sync). Sent when the app's keyboard focus moves to a tmux pane
    /// so bare `split-window`, the active-pane indicator, and any no-`-t` command
    /// operate on the pane the user is actually in. A *write* command.
    SelectPane { pane_id: usize },
    /// `detach-client`: detach *this* `tmux -CC` client so the control process
    /// exits and the control surface returns to a plain shell (I1). Sent when a
    /// reconcile leaves the session with zero windows (the user closed every
    /// tmux tab): with `detach-on-destroy off` tmux would otherwise keep the
    /// client attached, orphaning `tmux -CC`. Leaves the server/other sessions
    /// alive. tmux answers with `%exit`. A *write* command.
    DetachClient,
    /// `resize-pane -t %<id> -x <w> / -y <h>`: set a pane's size in cells (ADR
    /// 006 — native divider drag). A drag on a native split divider in a tmux
    /// tab is redirected here instead of mutating the native tree (I3); tmux
    /// re-lays-out and the follow-up `%layout-change` reflows the panes. `width`
    /// and/or `height` are the target cell extents (at least one is `Some`). A
    /// *write* command.
    ResizePane {
        pane_id: usize,
        width: Option<usize>,
        height: Option<usize>,
    },
    /// `refresh-client -C <w>x<h>`: declare this **control client's** size in
    /// cells. A control-mode client's size comes from this command, not from the
    /// pty winsize, so without it tmux lays windows/panes out at the *session's*
    /// size and every pane terminal ends up sized to a grid the UI never draws
    /// at — the garbled-pane bug. Sent once during startup (before the first
    /// `list-windows`, so the very first layout is already at our grid) and again
    /// whenever the native window's grid changes. A *write* command.
    RefreshClient { width: usize, height: usize },
    /// `list-clients`: find out whether anything else could answer the oldest of
    /// [`Viewer::unchecked_reads`].
    ClipboardClients,
    /// Give a pane the reply to its clipboard read, unless that would go anywhere else. tmux copies
    /// keys to the other panes if `synchronize-panes` is on, and takes them for commands in copy
    /// mode. tmux itself checks this right before it sends them.
    ///
    /// This has one response for each command that tmux runs, so it ends with [`ALL_SENT`].
    ClipboardReply { pane_id: usize, reply: Private },
}

/// Input for a pane, such as a password or the clipboard. `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
struct Private(Vec<u8>);

impl fmt::Debug for Private {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Private({} bytes)", self.0.len())
    }
}

impl Command {
    /// Whether tmux may respond more than once. The last response is [`ALL_SENT`].
    fn has_many_responses(&self) -> bool {
        match self {
            Command::ClipboardReply { .. } => true,
            Command::SendKeys { input, .. } => input.0.len() > MAX_KEYS,
            _ => false,
        }
    }

    /// Format this command into the exact bytes to send to tmux, including the
    /// trailing newline. Port of `Command.formatCommand`.
    fn to_bytes(&self) -> Vec<u8> {
        match self {
            Command::ListWindows => {
                let mut cmd = b"list-windows -F '".to_vec();
                cmd.extend_from_slice(&output::format(LIST_WINDOWS_VARS, LIST_WINDOWS_DELIM));
                cmd.extend_from_slice(b"'\n");
                cmd
            }
            // -p stdout, -e SGR escapes, -q quiet, -a alternate, -S -/-E -1 = full history.
            Command::PaneHistory { id, alternate } => {
                let alt = if *alternate { "-a " } else { "" };
                format!("capture-pane -p -e -q {alt}-S - -E -1 -t %{id}\n").into_bytes()
            }
            // Same, without -S/-E = visible area only.
            Command::PaneVisible { id, alternate } => {
                let alt = if *alternate { "-a " } else { "" };
                format!("capture-pane -p -e -q {alt}-t %{id}\n").into_bytes()
            }
            Command::PaneState => {
                let mut cmd = b"list-panes -s -F '".to_vec();
                cmd.extend_from_slice(&output::format(LIST_PANES_VARS, LIST_PANES_DELIM));
                cmd.extend_from_slice(b"'\n");
                cmd
            }
            Command::TmuxVersion => {
                let mut cmd = b"display-message -p '".to_vec();
                cmd.extend_from_slice(&output::format(TMUX_VERSION_VARS, TMUX_VERSION_DELIM));
                cmd.extend_from_slice(b"'\n");
                cmd
            }
            // `send-keys -t %<id> -H <hex bytes…>`: tmux writes each byte to the
            // pane as it is, so it needs neither key names nor valid UTF-8.
            Command::SendKeys { pane_id, input } => {
                let mut cmd = String::new();
                for keys in input.0.chunks(MAX_KEYS) {
                    cmd.push_str(&format!("send-keys -t %{pane_id} -H"));
                    for key in keys {
                        cmd.push_str(&format!(" {key:x}"));
                    }
                    cmd.push('\n');
                }
                if self.has_many_responses() {
                    cmd.push_str(&format!("display-message -p {ALL_SENT}\n"));
                }
                cmd.into_bytes()
            }
            // `split-window -t %<id> -h|-v [-b]`: split the target pane. `-h` is
            // a left/right split, `-v` a top/bottom one; `-b` puts the new pane
            // before (left/above) the target.
            Command::SplitWindow {
                pane_id,
                horizontal,
                before,
            } => {
                let orient = if *horizontal { "-h" } else { "-v" };
                let b = if *before { " -b" } else { "" };
                format!("split-window -t %{pane_id} {orient}{b}\n").into_bytes()
            }
            // `new-window`: create a new window in the attached session (the one
            // control mode is attached to). tmux picks the target session, so no
            // `-t` is needed.
            Command::NewWindow => b"new-window\n".to_vec(),
            // `kill-pane -t %<id>`: close the target pane.
            Command::KillPane { pane_id } => format!("kill-pane -t %{pane_id}\n").into_bytes(),
            // `kill-window -t @<id>`: close the target window (and all its panes).
            Command::KillWindow { window_id } => {
                format!("kill-window -t @{window_id}\n").into_bytes()
            }
            // `select-pane -t %<id>`: make the target pane the active pane.
            Command::SelectPane { pane_id } => format!("select-pane -t %{pane_id}\n").into_bytes(),
            // `detach-client`: detach this control client (no `-t`, so the
            // current client) → `tmux -CC` exits, control pty returns to the shell.
            Command::DetachClient => b"detach-client\n".to_vec(),
            // `refresh-client -C <w>x<h>`: declare the control client's cell size.
            Command::RefreshClient { width, height } => {
                format!("refresh-client -C {width}x{height}\n").into_bytes()
            }
            Command::ClipboardClients => b"list-clients -F \
                '#{client_control_mode} #{set-clipboard} #{get-clipboard}'\n"
                .to_vec(),
            Command::ClipboardReply { pane_id, reply } => {
                // The data is base64, which needs no quotes. `-l` takes it as it is, which is much
                // shorter than a number for each byte.
                let is_data = |b: &u8| b.is_ascii_alphanumeric() || b"+/=".contains(b);
                let mut keys = Vec::new();
                for run in reply.0.chunk_by(|a, b| is_data(a) == is_data(b)) {
                    if is_data(&run[0]) {
                        keys.push(format!(
                            "send-keys -t %{pane_id} -l {}",
                            String::from_utf8_lossy(run)
                        ));
                    } else {
                        let hex: String = run.iter().map(|b| format!(" {b:x}")).collect();
                        keys.push(format!("send-keys -t %{pane_id} -H{hex}"));
                    }
                }
                format!(
                    "if-shell -F -t %{pane_id} '#{{||:#{{pane_in_mode}},#{{pane_synchronized}}}}' \
                     '' '{}'\ndisplay-message -p {ALL_SENT}\n",
                    keys.join(" ; ")
                )
                .into_bytes()
            }
            // `resize-pane -t %<id> [-x <w>] [-y <h>]`: set the pane's cell size.
            Command::ResizePane {
                pane_id,
                width,
                height,
            } => {
                let mut cmd = format!("resize-pane -t %{pane_id}");
                if let Some(w) = width {
                    cmd.push_str(&format!(" -x {w}"));
                }
                if let Some(h) = height {
                    cmd.push_str(&format!(" -y {h}"));
                }
                cmd.push('\n');
                cmd.into_bytes()
            }
        }
    }
}

/// A tmux window in the current session. Port of `viewer.zig`'s `Window`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// Stable tmux window id (`@<n>`).
    pub id: usize,
    /// Window width/height in cells (from `list-windows`).
    pub width: usize,
    pub height: usize,
    /// The parsed layout tree (pane geometry).
    pub layout: Layout,
}

/// The geometry of one pane within a window, in cells, derived from the layout
/// tree. This is what the native layer (slice 5b) turns into split ratios.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneRect {
    pub pane_id: usize,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// What `list-panes` last said about a pane. The rest of its state is only in the pane's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaneState {
    pub cursor_x: usize,
    pub cursor_y: usize,
    /// Cursor visibility (`cursor_flag`).
    pub cursor_visible: bool,
    /// Cursor shape as reported by tmux (`block`/`underline`/`bar`/`default`).
    pub cursor_shape: String,
    /// Whether the pane is on its alternate screen.
    pub alternate_on: bool,
}

/// A tmux pane: an owned engine terminal fed by that pane's `%output`. Port of
/// `viewer.zig`'s `Pane`.
pub struct Pane {
    /// Stable tmux pane id (`%<n>`).
    id: usize,
    /// The engine stream + terminal this pane's bytes drive.
    stream: Stream<TerminalHandler>,
    /// The most recent parsed `list-panes` state, if any.
    state: Option<PaneState>,
    /// What was captured of a new pane, until its state arrives.
    capture: Option<Capture>,
    /// A cell in pixels, if the host has set it. Images need it.
    cell_size: Option<CellSize>,
}

/// The captured contents of a pane, kept until we know which screen they belong to.
#[derive(Default)]
struct Capture {
    history: Vec<u8>,
    /// The screen in use.
    visible: Vec<u8>,
    /// The primary screen, if the pane is on its alternate screen.
    saved: Vec<u8>,
    /// The output after `visible`.
    output: Vec<u8>,
}

impl Pane {
    fn new(id: usize, cols: CellCountInt, rows: CellCountInt, colors: &Colors) -> Pane {
        // The app's palette, so that tmux panes look like any other.
        let mut handler = TerminalHandler::new(new_terminal(cols, rows, colors));
        // tmux answers the program's queries.
        handler.set_write_pty_enabled(false);
        // Except for the clipboard. The host decides what is allowed.
        handler.set_clipboard_queue(Some(ClipboardAccess {
            read: true,
            write: true,
        }));
        Pane {
            id,
            stream: Stream::new(handler),
            state: None,
            capture: Some(Capture::default()),
            cell_size: None,
        }
    }

    /// Set the size of a cell in pixels, for a pane that isn't drawn at the size given to
    /// [`Viewer::set_cell_size`]. Upstream's viewer has no cell size, so it draws no images.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        let cell_size = Some(CellSize { width, height });
        if self.cell_size != cell_size {
            self.cell_size = cell_size;
            let t = self.stream.terminal_mut();
            t.width_px = u32::from(t.cols).saturating_mul(width);
            t.height_px = u32::from(t.rows).saturating_mul(height);
        }
    }

    /// Handle output that is no longer escaped. Returns what the program asked of the clipboard.
    fn write(&mut self, data: &[u8]) -> Vec<ClipboardRequest> {
        self.stream.feed(data);
        if let Some(capture) = &mut self.capture {
            capture.output.extend_from_slice(data);
        }
        self.stream.handler.take_clipboard_requests()
    }

    /// Port of `receivedPaneHistory`.
    fn captured_history(&mut self, content: &[u8]) {
        restore_history(&mut self.stream, content);
        if let Some(capture) = &mut self.capture {
            capture.history = content.to_vec();
        }
    }

    /// Port of `receivedPaneVisible`.
    fn captured_visible(&mut self, content: &[u8]) {
        if let Some(capture) = &mut self.capture {
            // tmux returns the first visible line as the history of a pane without any.
            let first = content.split(|&b| b == b'\n').next().unwrap_or_default();
            if !capture.history.is_empty() && capture.history == trim_ascii_ws(first) {
                capture.history.clear();
                clear_terminal(&mut self.stream);
            }
            capture.visible = content.to_vec();
            capture.output.clear();
        }
        restore_screen(&mut self.stream, ScreenKey::Primary, content);
    }

    fn captured_saved(&mut self, content: &[u8]) {
        if let Some(capture) = &mut self.capture {
            capture.saved = content.to_vec();
        }
    }

    /// Apply a line of `list-panes` output. Port of the loop body of `receivedPaneState`.
    fn restore_state(&mut self, values: &[Value]) {
        let state = PaneState {
            cursor_x: usize_at(values, 1),
            cursor_y: usize_at(values, 2),
            cursor_visible: bool_at(values, 3),
            cursor_shape: str_at(values, 4),
            alternate_on: bool_at(values, 7),
        };
        // For a new pane on its alternate screen, that is what was captured as visible.
        if let Some(capture) = self.capture.take()
            && state.alternate_on
        {
            let stream = &mut self.stream;
            clear_terminal(stream);
            restore_history(stream, &capture.history);
            restore_screen(stream, ScreenKey::Primary, &capture.saved);
            // The program restores this cursor when it leaves the alternate screen.
            let t = stream.terminal_mut();
            set_cursor(t, usize_at(values, 8), usize_at(values, 9));
            t.save_cursor();
            restore_screen(stream, ScreenKey::Alternate, &capture.visible);
            stream.feed_separate(&capture.output);
            // `write` already returned what this output asked.
            stream.handler.take_clipboard_requests();
        }

        let t = self.stream.terminal_mut();
        t.switch_screen(if state.alternate_on {
            ScreenKey::Alternate
        } else {
            ScreenKey::Primary
        });
        set_cursor(t, state.cursor_x, state.cursor_y);
        let style = &mut t.screen_mut().cursor.cursor_style;
        match state.cursor_shape.as_str() {
            "block" => *style = CursorStyle::Block,
            "underline" => *style = CursorStyle::Underline,
            "bar" => *style = CursorStyle::Bar,
            // "default", or unknown.
            _ => {}
        }

        for (index, mode) in [
            (3, Mode::CursorVisible),
            (6, Mode::CursorBlinking),
            (10, Mode::Insert),
            (11, Mode::Wraparound),
            (12, Mode::KeypadKeys),
            (13, Mode::CursorKeys),
            (14, Mode::Origin),
            (15, Mode::MouseEventAny),
            (16, Mode::MouseEventButton),
            (17, Mode::MouseEventNormal),
            (18, Mode::MouseFormatUtf8),
            (19, Mode::MouseFormatSgr),
            (20, Mode::FocusEvent),
            (21, Mode::BracketedPaste),
        ] {
            t.modes.set(mode, bool_at(values, index));
        }
        // Mouse events are encoded by these. tmux has at most one of the event modes on. Not
        // upstream, whose panes are not connected to an application yet.
        t.flags.mouse_event = if bool_at(values, 15) {
            MouseEvent::Any
        } else if bool_at(values, 16) {
            MouseEvent::Button
        } else if bool_at(values, 17) {
            MouseEvent::Normal
        } else {
            MouseEvent::None
        };
        t.flags.mouse_format = if bool_at(values, 19) {
            MouseFormat::Sgr
        } else if bool_at(values, 18) {
            MouseFormat::Utf8
        } else {
            MouseFormat::X10
        };

        let cells = |i| CellCountInt::try_from(usize_at(values, i));
        if let (Ok(top), Ok(bottom)) = (cells(22), cells(23))
            && top < bottom
            && bottom < t.rows
        {
            t.scrolling_region.top = top;
            t.scrolling_region.bottom = bottom;
        }

        t.tabstops.reset(0);
        for tab in str_at(values, 24).split(',') {
            if let Ok(col) = tab.parse::<usize>()
                && col < usize::from(t.cols)
            {
                t.tabstops.set(col);
            }
        }
        self.state = Some(state);
    }

    /// The engine terminal for this pane (for the renderer / snapshotting).
    pub fn terminal(&self) -> &Terminal {
        self.stream.terminal()
    }

    /// See [`TerminalHandler::synchronized_output_starts`].
    pub fn synchronized_output_starts(&self) -> u64 {
        self.stream.handler.synchronized_output_starts()
    }

    /// Mutable access to the pane terminal (for driving mouse selection on a
    /// display pane — ADR 006 slice 5d).
    pub fn terminal_mut(&mut self) -> &mut Terminal {
        self.stream.terminal_mut()
    }

    /// Resize the pane terminal to a new layout size (cells). tmux reports each
    /// pane's WxH in the `%layout-change` layout string; when a split, close, or
    /// window resize changes it, the terminal must follow so its content reflows
    /// to the new geometry — otherwise it stays frozen at its create-time size
    /// (the "contents don't resize" bug). No-op if unchanged.
    fn resize(&mut self, cols: CellCountInt, rows: CellCountInt) {
        let t = self.stream.terminal_mut();
        if (t.cols, t.rows) != (cols, rows) {
            // tmux never sends a zero dimension. Without enough memory, the size stays.
            let _ = t.resize_with(TerminalResize {
                cols,
                rows,
                cell_size_px: self.cell_size,
            });
        }
    }

    /// The most recent parsed `list-panes` state, if captured.
    pub fn state(&self) -> Option<&PaneState> {
        self.state.as_ref()
    }
}

/// The Viewer state machine's phase. Port of `viewer.zig`'s `State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Just entered control mode; waiting for the initial `%begin`/`%end` block.
    StartupBlock,
    /// Got the initial block; waiting for `%session-changed` for the session id.
    StartupSession,
    /// Steady state: process command responses + live notifications.
    CommandQueue,
    /// tmux closed the connection; ignore everything.
    Defunct,
}

/// A headless tmux control-mode Viewer. See the module docs. Port of
/// `viewer.zig`'s `Viewer` (pure core).
pub struct Viewer {
    state: State,
    session_id: usize,
    tmux_version: Vec<u8>,
    /// Commands sent and awaiting a block response, in FIFO order. Only the
    /// head is in flight. Port of `command_queue` (a `CircBuf`).
    command_queue: VecDeque<Command>,
    /// The windows in the current session. Order matches `list-windows`.
    windows: Vec<Window>,
    /// The panes in the current session, keyed by pane id. A `Vec` (not a map)
    /// to preserve insertion order deterministically — pane counts are tiny and
    /// this mirrors upstream's insertion-ordered `AutoArrayHashMap`.
    panes: Vec<Pane>,
    /// The app's configured palette/theme, applied to every pane `Terminal` on
    /// creation so tmux panes honour the user's colors (ADR 006 theme fix).
    /// Retained across a `%session-changed` reset.
    colors: Colors,
    /// The tmux pane id tmux currently considers **active** (ADR 006 slice 5e —
    /// focus sync). Updated from `%window-pane-changed` (and set optimistically
    /// when the app sends a `select-pane`). Upstream ignores this and drives its
    /// own focus (`viewer.zig:508-510`, TODO `viewer.zig:23`); we track it so the
    /// app's keyboard focus and tmux's active pane stay in sync both ways.
    active_pane: Option<usize>,
    /// The native window's grid in cells, if the app has told us. Declared to
    /// tmux via `refresh-client -C` so tmux lays out at the size the UI actually
    /// draws at. `last_refresh` is the last size pushed, so repeats are dropped
    /// (avoids redundant traffic and a resize<->%layout-change loop).
    client_size: Option<(usize, usize)>,
    last_refresh: Option<(usize, usize)>,
    /// A cell in pixels, for new panes.
    cell_size: Option<CellSize>,
    /// What programs asked of the clipboard with OSC 52, by pane.
    clipboard_requests: Vec<(usize, ClipboardRequest)>,
    /// Reads that something else might answer, oldest first. Each has a
    /// [`Command::ClipboardClients`] in the queue.
    unchecked_reads: VecDeque<(usize, ReadRequest)>,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new(Colors::default())
    }
}

impl Viewer {
    /// Create a fresh Viewer in the `StartupBlock` state. Call this when the
    /// engine reports [`Notification::Enter`]. Port of `Viewer.init`. `colors`
    /// is the app's configured palette, seeded into every pane `Terminal`.
    pub fn new(colors: Colors) -> Viewer {
        Viewer {
            state: State::StartupBlock,
            session_id: 0,
            tmux_version: Vec::new(),
            command_queue: VecDeque::new(),
            windows: Vec::new(),
            panes: Vec::new(),
            colors,
            active_pane: None,
            client_size: None,
            last_refresh: None,
            cell_size: None,
            clipboard_requests: Vec::new(),
            unchecked_reads: VecDeque::new(),
        }
    }

    /// The tmux pane id tmux currently considers active, if known (ADR 006 slice
    /// 5e). The native layer resolves this to a `SurfaceId` to sync keyboard
    /// focus after a tmux-initiated active-pane change (e.g. a fresh split makes
    /// its new pane active).
    pub fn active_pane(&self) -> Option<usize> {
        self.active_pane
    }

    // ---- query API (the native layer / slice 5b reads through these) -------

    /// The windows in the current session, in `list-windows` order.
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    /// The current tmux session id (`$<n>`), or 0 before the first
    /// `%session-changed`.
    pub fn session_id(&self) -> usize {
        self.session_id
    }

    /// The tmux server version string (e.g. `3.5a`), empty until captured.
    pub fn tmux_version(&self) -> &[u8] {
        &self.tmux_version
    }

    /// The pane with the given id, if tracked.
    pub fn pane(&self, id: usize) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    /// Tell the Viewer the native window's grid in cells. Set before startup so
    /// the size is declared to tmux (`refresh-client -C`) ahead of the first
    /// `list-windows`; afterwards, call [`refresh_client`](Self::refresh_client)
    /// to push a change.
    pub fn set_client_size(&mut self, width: usize, height: usize) {
        self.client_size = Some((width, height));
    }

    /// Set the size of a cell in pixels, for every pane and for those still to come.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        self.cell_size = Some(CellSize { width, height });
        for pane in &mut self.panes {
            pane.set_cell_size(width, height);
        }
    }

    /// Take what programs asked of the clipboard with OSC 52 since the last call, with their panes'
    /// ids. Upstream's viewer ignores it.
    ///
    /// A read is only here if nothing else answers it. OSC 5522 isn't supported: tmux tells
    /// programs so, and doesn't pass on that they turned on its paste events.
    pub fn take_clipboard_requests(&mut self) -> Vec<(usize, ClipboardRequest)> {
        std::mem::take(&mut self.clipboard_requests)
    }

    /// Whether an answer would still reach the program that asked.
    pub fn is_clipboard_request_current(&self, pane_id: usize, request: &ClipboardRequest) -> bool {
        self.pane(pane_id)
            .is_some_and(|pane| pane.stream.handler.is_clipboard_request_current(request))
    }

    /// Reply to a read, and return the command to send now. The reply doesn't arrive if the pane is
    /// gone, in copy mode or synchronized with others by then.
    ///
    /// This doesn't check that the user gave permission.
    pub fn answer_clipboard_read(
        &mut self,
        pane_id: usize,
        request: ReadRequest,
        reply: ReadReply<'_>,
    ) -> Vec<Action> {
        if self.state != State::CommandQueue {
            return Vec::new();
        }
        let Some(pane) = self.pane_mut(pane_id) else {
            return Vec::new();
        };
        let handler = &mut pane.stream.handler;
        handler.set_write_pty_enabled(true);
        handler.answer_clipboard_read(request, reply);
        let reply = handler.take_output();
        handler.set_write_pty_enabled(false);
        if reply.is_empty() {
            return Vec::new();
        }
        let reply = Private(reply);
        self.enqueue_write(Command::ClipboardReply { pane_id, reply })
    }

    /// Push a new control-client size to tmux (`refresh-client -C`). Returns the
    /// command to send now (empty when not in steady state, the size is zero, or
    /// it is unchanged since the last push — the dedup that keeps a resize from
    /// ping-ponging with the `%layout-change` it provokes).
    pub fn refresh_client(&mut self, width: usize, height: usize) -> Vec<Action> {
        self.client_size = Some((width, height));
        if self.state != State::CommandQueue
            || width == 0
            || height == 0
            || self.last_refresh == Some((width, height))
        {
            return Vec::new();
        }
        self.last_refresh = Some((width, height));
        self.enqueue_write(Command::RefreshClient { width, height })
    }

    /// Mutable access to the pane with the given id (for display-pane selection).
    pub fn pane_mut(&mut self, id: usize) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    /// Re-apply the app's palette/theme to every pane terminal (config reload).
    /// A display pane renders these terminals, not the surface's own (empty)
    /// engine, so a theme reload must reach here or tmux panes keep their
    /// create-time colors. Mirrors `Engine::set_colors` per pane.
    pub fn recolor_panes(&mut self, colors: &Colors) {
        for pane in &mut self.panes {
            let t = pane.terminal_mut();
            t.colors = colors.clone();
            t.screen_mut().pages.mark_all_dirty();
        }
    }

    /// The number of tracked panes.
    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    /// Whether the Viewer has become defunct (tmux exited). Once defunct it
    /// ignores all further input and should be dropped.
    pub fn is_defunct(&self) -> bool {
        self.state == State::Defunct
    }

    /// The geometry of every pane in the given window, flattened from its
    /// layout tree (each leaf carries its own x/y/width/height in cells). The
    /// native layer turns these rects into split ratios. Returns an empty vec
    /// for an unknown window id.
    pub fn pane_rects(&self, window_id: usize) -> Vec<PaneRect> {
        let mut out = Vec::new();
        if let Some(w) = self.windows.iter().find(|w| w.id == window_id) {
            collect_pane_rects(&w.layout, &mut out);
        }
        out
    }

    // ---- reducer -----------------------------------------------------------

    /// Feed one decoded tmux notification and return the actions to apply
    /// before the next input. Never fails: unrecoverable states transition to
    /// defunct and emit [`Action::Exit`]. Port of `Viewer.next` / `nextTmux`.
    pub fn next(&mut self, n: Notification) -> Vec<Action> {
        match self.state {
            State::Defunct => Vec::new(),
            State::StartupBlock => self.next_startup_block(n),
            State::StartupSession => self.next_startup_session(n),
            State::CommandQueue => self.next_command(n),
        }
    }

    fn next_startup_block(&mut self, n: Notification) -> Vec<Action> {
        match n {
            // Enter is only emitted by the DCS seam before a Viewer exists.
            Notification::Enter => Vec::new(),
            Notification::Exit => self.defunct(),
            // Any initial block (even an error) advances us; now we wait for
            // %session-changed for the initial session id.
            Notification::BlockEnd(_) | Notification::BlockErr(_) => {
                self.state = State::StartupSession;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn next_startup_session(&mut self, n: Notification) -> Vec<Action> {
        match n {
            Notification::Enter => Vec::new(),
            Notification::Exit => self.defunct(),
            Notification::SessionChanged { id, .. } => {
                self.session_id = id;
                // Queue the startup commands and send the first one.
                // Declare our client size *before* `list-windows`, so tmux
                // re-lays-out first and the very first layout we parse is
                // already at the native window's grid (control clients size via
                // `refresh-client`, not the pty winsize).
                match self.client_size {
                    Some((width, height)) => {
                        self.last_refresh = Some((width, height));
                        self.enter_command_queue(&[
                            Command::TmuxVersion,
                            Command::RefreshClient { width, height },
                            Command::ListWindows,
                        ])
                    }
                    None => self.enter_command_queue(&[Command::TmuxVersion, Command::ListWindows]),
                }
            }
            _ => Vec::new(),
        }
    }

    fn next_command(&mut self, n: Notification) -> Vec<Action> {
        debug_assert_eq!(self.state, State::CommandQueue);

        let mut actions: Vec<Action> = Vec::new();
        // A command slot is available if nothing is in flight, or once the
        // in-flight command completes / the queue is reset below.
        let mut command_consumed = self.command_queue.is_empty();

        match n {
            Notification::Enter => {}
            Notification::Exit => return self.defunct(),

            Notification::BlockEnd(content) | Notification::BlockErr(content) => {
                let command = self.command_queue.front();
                if command.is_some_and(Command::has_many_responses)
                    && trim_ascii_ws(&content) != ALL_SENT.as_bytes()
                {
                    // More responses follow.
                    return actions;
                }
                if self
                    .received_command_output(&mut actions, &content)
                    .is_err()
                {
                    return self.defunct();
                }
                command_consumed = true;
            }

            Notification::Output { pane_id, data } => {
                self.received_output(pane_id, &data);
            }

            Notification::SessionChanged { id, .. } => {
                self.session_changed(&mut actions, id);
                command_consumed = true;
            }

            Notification::LayoutChange {
                window_id, layout, ..
            } => {
                if self
                    .layout_changed(&mut actions, window_id, &layout)
                    .is_err()
                {
                    return self.defunct();
                }
            }

            Notification::WindowAdd { .. } => {
                // Refresh the whole window list to pick up the new window.
                self.command_queue.push_back(Command::ListWindows);
            }

            Notification::WindowClose { .. } => {
                // A window closed (incl. a non-active window's last pane being
                // Ctrl-D'd → `%unlinked-window-close`). Refresh the window list
                // so the reconcile drops the vanished window's tab (I3 / gap 3).
                self.command_queue.push_back(Command::ListWindows);
            }

            // tmux tells every client about every session.
            Notification::SessionWindowChanged {
                session_id,
                window_id,
            } => {
                if session_id == self.session_id {
                    actions.push(Action::ActiveWindow(window_id));
                }
            }

            // The active pane changed (ADR 006 slice 5e — focus sync). Unlike
            // upstream (which ignores this and drives its own focus,
            // `viewer.zig:508-510`), we record tmux's active pane so the native
            // layer can move the app's keyboard focus to match — e.g. a fresh
            // `split-window` makes its new pane active and tmux reports it here.
            Notification::WindowPaneChanged { pane_id, .. } => {
                self.active_pane = Some(pane_id);
            }
            // A session was created/destroyed elsewhere: we'll get exit or
            // session_changed for our own; ignore otherwise.
            Notification::SessionsChanged => {}
            // We don't use window names yet.
            Notification::WindowRenamed { .. } => {}
            // Other clients; nothing to do.
            Notification::ClientDetached { .. } | Notification::ClientSessionChanged { .. } => {}
        }

        // Send the next queued command, but only if the in-flight slot is free.
        if self.state == State::CommandQueue
            && command_consumed
            && let Some(cmd) = self.command_queue.front()
        {
            actions.push(Action::Command(cmd.to_bytes()));
        }

        actions
    }

    /// Queue keyboard input for a pane and return the command(s) to send now.
    /// ADR 006 slice 5d: control mode has no pane pty, so input is delivered as
    /// a `send-keys` control command on the same control pty.
    ///
    /// The pane gets `bytes` unchanged and in order, whether or not they are
    /// UTF-8. Long input becomes several commands. Each command is threaded
    /// through the same in-flight command queue as every other control command
    /// so its `%begin`/`%end` reply correlates correctly (a stray reply would
    /// otherwise be mis-attributed to whatever command was in flight). When the
    /// queue is idle the command is emitted immediately; otherwise it is emitted
    /// once the in-flight command completes.
    ///
    /// Returns an empty vec (no action) when not in steady state, the pane is
    /// unknown, or `bytes` is empty.
    pub fn send_keys(&mut self, pane_id: usize, bytes: &[u8]) -> Vec<Action> {
        if self.state != State::CommandQueue {
            return Vec::new();
        }
        if !self.panes.iter().any(|p| p.id == pane_id) {
            return Vec::new();
        }
        bytes
            .chunks(MAX_INPUT)
            .flat_map(|input| {
                let input = Private(input.to_vec());
                self.enqueue_write(Command::SendKeys { pane_id, input })
            })
            .collect()
    }

    /// Split the tmux pane a native surface renders, in the given orientation
    /// (ADR 006 slice 5e). `horizontal` picks a left/right (`-h`) vs top/bottom
    /// (`-v`) split; `before` (`-b`) places the new pane before the target.
    /// Returns the control command(s) to send now (empty when not in steady
    /// state or the pane is unknown). The new pane materialises via the
    /// subsequent `%layout-change` reconcile, not by mutating any native tree.
    pub fn split_window(&mut self, pane_id: usize, horizontal: bool, before: bool) -> Vec<Action> {
        if self.state != State::CommandQueue || !self.panes.iter().any(|p| p.id == pane_id) {
            return Vec::new();
        }
        self.enqueue_write(Command::SplitWindow {
            pane_id,
            horizontal,
            before,
        })
    }

    /// Create a new tmux window in the attached session (ADR 006 slice 5e — the
    /// Cmd-T redirect). Returns the control command to send now (empty when not
    /// in steady state). The new window materialises via the `%window-add`
    /// reconcile as a fresh native tab.
    pub fn new_window(&mut self) -> Vec<Action> {
        if self.state != State::CommandQueue {
            return Vec::new();
        }
        self.enqueue_write(Command::NewWindow)
    }

    /// Resize a tmux pane to a target cell size (ADR 006 — native divider drag).
    /// `width`/`height` are cell extents; at least one should be `Some`. Returns
    /// the control command to send now (empty when not in steady state, the pane
    /// is unknown, or neither dimension is given). tmux re-lays-out and the
    /// follow-up `%layout-change` reflows the panes — the caller must NOT mutate
    /// the native split tree directly (I3).
    pub fn resize_pane(
        &mut self,
        pane_id: usize,
        width: Option<usize>,
        height: Option<usize>,
    ) -> Vec<Action> {
        if self.state != State::CommandQueue
            || (width.is_none() && height.is_none())
            || !self.panes.iter().any(|p| p.id == pane_id)
        {
            return Vec::new();
        }
        self.enqueue_write(Command::ResizePane {
            pane_id,
            width,
            height,
        })
    }

    /// Kill the tmux pane a native surface renders (ADR 006 slice 5e — the
    /// Cmd-W redirect). Returns the control command to send now (empty when not
    /// in steady state or the pane is unknown). The native surface/tab is torn
    /// down by the subsequent `%layout-change` / `%window-close` reconcile.
    pub fn kill_pane(&mut self, pane_id: usize) -> Vec<Action> {
        if self.state != State::CommandQueue || !self.panes.iter().any(|p| p.id == pane_id) {
            return Vec::new();
        }
        self.enqueue_write(Command::KillPane { pane_id })
    }

    /// Kill the tmux window a native tab mirrors (ADR 006 slice 5e — the
    /// close-tab redirect / gap 1). Returns the control command(s) to send now
    /// (empty when not in steady state or the window is unknown). The window
    /// (and all its panes) is removed by tmux; the native tab is torn down by
    /// the follow-up `list-windows` refresh queued in
    /// [`received_command_output`](Self::received_command_output) — the caller
    /// must NOT close the native tab directly (I3).
    pub fn kill_window(&mut self, window_id: usize) -> Vec<Action> {
        if self.state != State::CommandQueue || !self.windows.iter().any(|w| w.id == window_id) {
            return Vec::new();
        }
        self.enqueue_write(Command::KillWindow { window_id })
    }

    /// Make a tmux pane the active pane (ADR 006 slice 5e — app→tmux focus sync).
    /// Called when the app's keyboard focus moves to a tmux pane so bare
    /// `split-window` and the active-pane indicator operate on the pane the user
    /// is in. Sets [`active_pane`](Self::active_pane) optimistically so tmux's
    /// echoing `%window-pane-changed` is a no-op (no focus bounce), and returns
    /// the control command to send now (empty when not in steady state, the pane
    /// is unknown, or it is already active — nothing to do).
    pub fn select_pane(&mut self, pane_id: usize) -> Vec<Action> {
        if self.state != State::CommandQueue
            || self.active_pane == Some(pane_id)
            || !self.panes.iter().any(|p| p.id == pane_id)
        {
            return Vec::new();
        }
        self.active_pane = Some(pane_id);
        self.enqueue_write(Command::SelectPane { pane_id })
    }

    /// Detach this `tmux -CC` client (ADR 006 slice 5e — orphan teardown /
    /// invariant I1). Issued when a reconcile leaves the session with zero
    /// windows (the user closed every tmux tab): with `detach-on-destroy off`
    /// tmux keeps the client attached to another session instead of exiting, so
    /// `tmux -CC` would linger and the restored control surface would show a
    /// still-attached client rather than a plain shell. `detach-client` makes
    /// tmux answer `%exit` and the client process exit. Returns the command to
    /// send now (empty outside steady state). Idempotent enough: a redundant
    /// detach on an already-exiting client hits a dead pty harmlessly.
    pub fn detach_client(&mut self) -> Vec<Action> {
        if self.state != State::CommandQueue {
            return Vec::new();
        }
        self.enqueue_write(Command::DetachClient)
    }

    /// Queue a *write* control command (send-keys / split-window / new-window /
    /// kill-pane) onto the in-flight command queue and return the action to send
    /// it now, if the queue was idle. Threading writes through the same queue as
    /// reads keeps each `%begin`/`%end` reply correlated with the command that
    /// triggered it (a stray reply would otherwise be mis-attributed). When a
    /// command is already in flight the write is emitted by `next_command` once
    /// that completes. Precondition: caller has verified `State::CommandQueue`.
    fn enqueue_write(&mut self, cmd: Command) -> Vec<Action> {
        debug_assert_eq!(self.state, State::CommandQueue);
        let was_idle = self.command_queue.is_empty();
        self.command_queue.push_back(cmd);
        if was_idle {
            // Nothing in flight: emit now; its %begin/%end will pop it.
            vec![Action::Command(
                self.command_queue.front().expect("just pushed").to_bytes(),
            )]
        } else {
            // A command is in flight; next_command emits this once it completes.
            Vec::new()
        }
    }

    // ---- command responses -------------------------------------------------

    fn received_command_output(
        &mut self,
        actions: &mut Vec<Action>,
        content: &[u8],
    ) -> Result<(), InvalidLayout> {
        let Some(command) = self.command_queue.pop_front() else {
            // Unexpected block output with no pending command; ignore.
            return Ok(());
        };

        match command {
            Command::ListWindows => self.received_list_windows(actions, content)?,
            Command::PaneState => self.received_pane_state(content),
            Command::PaneHistory { id, alternate } => {
                self.received_pane_history(id, alternate, content)
            }
            Command::PaneVisible { id, alternate } => {
                self.received_pane_visible(id, alternate, content)
            }
            Command::TmuxVersion => self.received_tmux_version(content),
            // A `send-keys` write: tmux's reply carries nothing to apply; the
            // pop above already advanced the queue. The pane's echo (if any)
            // arrives separately as `%output`.
            Command::SendKeys { .. } => {}
            // Structural writes (split/new-window/select): the reply carries
            // nothing to apply either. The pop advanced the queue; the layout
            // effect arrives later as a `%layout-change` / `%window-add` that
            // drives the reconcile (ADR 006 slice 5e).
            Command::SplitWindow { .. }
            | Command::NewWindow
            | Command::SelectPane { .. }
            | Command::ResizePane { .. }
            | Command::RefreshClient { .. }
            | Command::ClipboardReply { .. } => {}
            Command::ClipboardClients => {
                if let Some((id, read)) = self.unchecked_reads.pop_front()
                    && only_we_answer(content)
                {
                    let request = ClipboardRequest::Read(read);
                    self.clipboard_requests.push((id, request));
                }
            }
            // tmux also reports a closed window, which refreshes the list too. Asking for it here
            // doesn't depend on that, and changes nothing if the pane wasn't the window's last.
            Command::KillPane { .. } | Command::KillWindow { .. } => {
                self.command_queue.push_back(Command::ListWindows);
            }
            // `detach-client`: tmux answers this block, then emits `%exit` as it
            // tears the client down. Nothing to apply from the reply — the
            // `%exit` drives teardown (`Notification::Exit`).
            Command::DetachClient => {}
        }
        Ok(())
    }

    fn received_tmux_version(&mut self, content: &[u8]) {
        let line = trim_ascii_ws(content);
        if line.is_empty() {
            return;
        }
        match output::parse_format(TMUX_VERSION_VARS, line, TMUX_VERSION_DELIM) {
            Ok(values) => {
                if let Some(Value::Str(v)) = values.into_iter().next() {
                    self.tmux_version = v;
                }
            }
            Err(_) => { /* leave version unset; non-fatal */ }
        }
    }

    fn received_list_windows(
        &mut self,
        actions: &mut Vec<Action>,
        content: &[u8],
    ) -> Result<(), InvalidLayout> {
        let mut windows: Vec<Window> = Vec::new();
        for line_raw in content.split(|&b| b == b'\n') {
            let line = trim_ascii_ws(line_raw);
            if line.is_empty() {
                continue;
            }
            let values = output::parse_format(LIST_WINDOWS_VARS, line, LIST_WINDOWS_DELIM)
                .map_err(|_| InvalidLayout)?;
            let [
                _,
                Value::Usize(id),
                Value::Usize(width),
                Value::Usize(height),
                Value::Str(layout),
            ] = &values[..]
            else {
                return Err(InvalidLayout);
            };
            windows.push(Window {
                id: *id,
                width: *width,
                height: *height,
                layout: Layout::parse_with_checksum(layout).map_err(|_| InvalidLayout)?,
            });
        }
        self.sync_layouts(windows)?;
        actions.push(Action::WindowsChanged);
        Ok(())
    }

    fn received_pane_state(&mut self, content: &[u8]) {
        for line in content.split(|&b| b == b'\n').map(trim_ascii_ws) {
            if let Ok(values) = output::parse_format(LIST_PANES_VARS, line, LIST_PANES_DELIM)
                && let Some(pane) = self.pane_mut(usize_at(&values, 0))
            {
                pane.restore_state(&values);
            }
        }
        // This was the last command for every pane captured so far. If one is missing, then it
        // keeps what was applied already.
        for pane in &mut self.panes {
            pane.capture = None;
        }
    }

    fn received_pane_history(&mut self, id: usize, alternate: bool, content: &[u8]) {
        // The alternate screen has no history.
        if !alternate && let Some(pane) = self.pane_mut(id) {
            pane.captured_history(content);
        }
    }

    fn received_pane_visible(&mut self, id: usize, alternate: bool, content: &[u8]) {
        if let Some(pane) = self.pane_mut(id) {
            if alternate {
                pane.captured_saved(content);
            } else {
                pane.captured_visible(content);
            }
        }
    }

    fn received_output(&mut self, id: usize, data: &[u8]) {
        let Some(pane) = self.pane_mut(id) else {
            return;
        };
        for request in pane.write(&unescape_output(data)) {
            match request {
                ClipboardRequest::Read(read) => {
                    let waiting = self.unchecked_reads.len() + self.clipboard_requests.len();
                    if matches!(read.ticket.protocol, ReadProtocol::Osc52(_))
                        && waiting < MAX_CLIPBOARD_READS
                    {
                        self.unchecked_reads.push_back((id, read));
                        self.command_queue.push_back(Command::ClipboardClients);
                    }
                }
                ClipboardRequest::Write(write) => {
                    if matches!(write.data, WriteData::Osc52(..)) {
                        // Only the last copy counts.
                        self.clipboard_requests
                            .retain(|(_, request)| matches!(request, ClipboardRequest::Read(_)));
                        let request = ClipboardRequest::Write(write);
                        self.clipboard_requests.push((id, request));
                    }
                }
            }
        }
    }

    // ---- layout / pane syncing ---------------------------------------------

    fn layout_changed(
        &mut self,
        actions: &mut Vec<Action>,
        window_id: usize,
        layout: &[u8],
    ) -> Result<(), InvalidLayout> {
        let mut windows = self.windows.clone();
        let Some(window) = windows.iter_mut().find(|w| w.id == window_id) else {
            // Layout change for a window we don't know about; ignore.
            return Ok(());
        };
        window.layout = Layout::parse_with_checksum(layout).map_err(|_| InvalidLayout)?;
        self.sync_layouts(windows)?;
        actions.push(Action::WindowsChanged);
        Ok(())
    }

    /// Rebuild the pane set from the given windows' layouts: reuse existing
    /// panes (preserving their terminals), create panes for new ids, drop
    /// removed ones, and queue capture commands for the additions. Port of
    /// `syncLayouts` + `initLayout`.
    ///
    /// Any program in the terminal can send a layout, so a pane may have a size that no terminal
    /// can have. That is an error, and ends the session.
    fn sync_layouts(&mut self, windows: Vec<Window>) -> Result<(), InvalidLayout> {
        // Collect the (id, width, height) of every pane leaf across all windows,
        // in layout order, de-duplicated (first occurrence wins).
        let mut leaves = Vec::new();
        for w in &windows {
            collect_leaves(&w.layout, &mut leaves)?;
        }

        // Which ids are new (not currently tracked)?
        let added: Vec<usize> = leaves
            .iter()
            .filter(|(id, _, _)| !self.panes.iter().any(|p| p.id == *id))
            .map(|(id, _, _)| *id)
            .collect();

        // Rebuild the pane list in new-layout order: move existing panes over,
        // create fresh ones for new ids. Anything left in `old` is dropped
        // (removed panes), freeing their terminals.
        let mut old: Vec<Pane> = std::mem::take(&mut self.panes);
        let mut rebuilt: Vec<Pane> = Vec::with_capacity(leaves.len());
        for (id, width, height) in &leaves {
            if let Some(pos) = old.iter().position(|p| p.id == *id) {
                // Existing pane: follow its new layout size so a split/close/
                // window-resize actually reflows its content (not just new panes).
                let mut pane = old.remove(pos);
                pane.resize(*width, *height);
                rebuilt.push(pane);
            } else {
                let mut pane = Pane::new(*id, *width, *height, &self.colors);
                if let Some(cell) = self.cell_size {
                    pane.set_cell_size(cell.width, cell.height);
                }
                rebuilt.push(pane);
            }
        }
        self.panes = rebuilt;

        // Queue capture commands for each added pane (primary + alternate,
        // history + visible), then a single pane_state if anything was added.
        for id in &added {
            self.command_queue.push_back(Command::PaneHistory {
                id: *id,
                alternate: false,
            });
            self.command_queue.push_back(Command::PaneVisible {
                id: *id,
                alternate: false,
            });
            self.command_queue.push_back(Command::PaneHistory {
                id: *id,
                alternate: true,
            });
            self.command_queue.push_back(Command::PaneVisible {
                id: *id,
                alternate: true,
            });
        }
        if !added.is_empty() {
            self.command_queue.push_back(Command::PaneState);
        }

        self.windows = windows;
        Ok(())
    }

    /// Handle `%session-changed` in steady state: completely reset, emit an
    /// empty-windows signal, and restart the `list-windows` flow. Port of
    /// `sessionChanged`.
    fn session_changed(&mut self, actions: &mut Vec<Action>, session_id: usize) {
        let version = std::mem::take(&mut self.tmux_version);
        let colors = self.colors.clone();
        *self = Viewer::new(colors);
        self.tmux_version = version;
        self.session_id = session_id;
        self.state = State::CommandQueue;

        // Signal callers to clear all surfaces, then restart the window listing.
        actions.push(Action::WindowsChanged);
        self.command_queue.push_back(Command::ListWindows);
    }

    // ---- helpers -----------------------------------------------------------

    /// Queue `commands` and return the action to send the first. Precondition:
    /// not already in the command-queue state. Port of `enterCommandQueue`.
    fn enter_command_queue(&mut self, commands: &[Command]) -> Vec<Action> {
        debug_assert_ne!(self.state, State::CommandQueue);
        debug_assert!(!commands.is_empty());
        let first = commands[0].to_bytes();
        for cmd in commands {
            self.command_queue.push_back(cmd.clone());
        }
        self.state = State::CommandQueue;
        vec![Action::Command(first)]
    }

    fn defunct(&mut self) -> Vec<Action> {
        self.state = State::Defunct;
        vec![Action::Exit]
    }
}

/// tmux sent windows that can't be parsed, or a pane that doesn't fit a terminal.
struct InvalidLayout;

/// A pane's ID, width and height.
type Leaf = (usize, CellCountInt, CellCountInt);

/// Collect every pane once. Port of the recursion in `initLayout`.
fn collect_leaves(layout: &Layout, out: &mut Vec<Leaf>) -> Result<(), InvalidLayout> {
    match &layout.content {
        Content::Pane(id) => {
            // Parsing already rejected zero.
            let cells = |n| CellCountInt::try_from(n).map_err(|_| InvalidLayout);
            let leaf = (*id, cells(layout.width)?, cells(layout.height)?);
            if !out.iter().any(|(existing, ..)| existing == id) {
                out.push(leaf);
            }
        }
        Content::Horizontal(children) | Content::Vertical(children) => {
            for child in children {
                collect_leaves(child, out)?;
            }
        }
    }
    Ok(())
}

/// Recursively collect every pane leaf's absolute rect.
fn collect_pane_rects(layout: &Layout, out: &mut Vec<PaneRect>) {
    match &layout.content {
        Content::Pane(id) => out.push(PaneRect {
            pane_id: *id,
            x: layout.x,
            y: layout.y,
            width: layout.width,
            height: layout.height,
        }),
        Content::Horizontal(children) | Content::Vertical(children) => {
            for child in children {
                collect_pane_rects(child, out);
            }
        }
    }
}

/// Whether we are the only ones to answer a program that reads the clipboard, by the response to
/// [`Command::ClipboardClients`]. If that isn't certain, the program gets no answer from us, because
/// two would be worse: it would take the second one for input.
///
/// tmux ignores such a read unless `set-clipboard` is `on`. Then it depends on `get-clipboard`, which
/// only exists since 3.7. Another client in control mode gets the same output, so it might answer.
fn only_we_answer(clients: &[u8]) -> bool {
    let clients = String::from_utf8_lossy(clients);
    let clients: Vec<Vec<&str>> = clients.lines().map(|l| l.split(' ').collect()).collect();
    let control_clients = clients.iter().filter(|c| c[0] == "1").count();
    let is_tmux_silent = clients
        .iter()
        .all(|client| matches!(client[1..], ["off" | "external", ..] | ["on", "off"]));
    control_clients == 1 && is_tmux_silent
}

/// Start over with an empty terminal.
fn clear_terminal(stream: &mut Stream<TerminalHandler>) {
    let t = stream.terminal_mut();
    let (width_px, height_px) = (t.width_px, t.height_px);
    *t = new_terminal(t.cols, t.rows, &t.colors);
    t.width_px = width_px;
    t.height_px = height_px;
}

fn new_terminal(cols: CellCountInt, rows: CellCountInt, colors: &Colors) -> Terminal {
    let mut t = Terminal::new(Options {
        cols,
        rows,
        colors: colors.clone(),
        ..Default::default()
    })
    .unwrap();
    // Images from files and shared memory stay off: tmux can be running on another machine.
    t.screen_mut().kitty_images.png_decoder = Some(decode_png);
    t
}

/// Write lines into the scrollback, leaving the primary screen empty.
fn restore_history(stream: &mut Stream<TerminalHandler>, content: &[u8]) {
    stream.terminal_mut().switch_screen(ScreenKey::Primary);
    feed_capture(stream, content);
    let t = stream.terminal_mut();
    if !content.is_empty() {
        t.carriage_return();
        for _ in 0..t.rows {
            t.index();
        }
    }
    t.set_cursor_pos(1, 1);
}

/// Switch to a screen and replace its contents.
fn restore_screen(stream: &mut Stream<TerminalHandler>, key: ScreenKey, content: &[u8]) {
    let t = stream.terminal_mut();
    t.switch_screen(key);
    t.erase_display(EraseDisplay::Complete, false);
    t.set_cursor_pos(1, 1);
    feed_capture(stream, content);
}

/// Write captured lines at the cursor, and don't leave their colors set. tmux separates them with
/// a line feed only, which on its own doesn't go back to the first column.
fn feed_capture(stream: &mut Stream<TerminalHandler>, content: &[u8]) {
    let mut lines = Vec::with_capacity(content.len());
    for &byte in content {
        if byte == b'\n' {
            lines.push(b'\r');
        }
        lines.push(byte);
    }
    lines.extend_from_slice(b"\x1b[m");
    stream.feed_separate(&lines);
}

/// Move the cursor, if tmux gave a position on the screen. It sends the largest `u32` if there is
/// none, and the number of columns if the next character wraps.
fn set_cursor(t: &mut Terminal, x: usize, y: usize) {
    let (cols, rows) = (usize::from(t.cols), usize::from(t.rows));
    if x <= cols && y < rows {
        let screen = t.screen_mut();
        screen.cursor_absolute(x.min(cols - 1) as CellCountInt, y as CellCountInt);
        screen.cursor.pending_wrap = x == cols;
    }
}

/// Trim leading/trailing ASCII whitespace (space, tab, CR, LF) — mirrors
/// upstream's `std.mem.trim(u8, …, " \t\r\n")`.
fn trim_ascii_ws(s: &[u8]) -> &[u8] {
    let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
    let start = s.iter().position(|&b| !is_ws(b)).unwrap_or(s.len());
    let end = s.iter().rposition(|&b| !is_ws(b)).map_or(start, |i| i + 1);
    &s[start..end]
}

fn usize_at(values: &[Value], i: usize) -> usize {
    match values.get(i) {
        Some(Value::Usize(v)) => *v,
        _ => 0,
    }
}

fn bool_at(values: &[Value], i: usize) -> bool {
    matches!(values.get(i), Some(Value::Bool(true)))
}

fn str_at(values: &[Value], i: usize) -> String {
    match values.get(i) {
        Some(Value::Str(v)) => String::from_utf8_lossy(v).into_owned(),
        _ => String::new(),
    }
}
