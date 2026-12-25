//! The pure-Rust `qwertty-term-vt` terminal as an [`Oracle`].
//!
//! This is the Phase-1 in-tree oracle: it drives the ported stream dispatch
//! layer ([`qwertty_term_vt::stream::Stream`] over a
//! [`qwertty_term_vt::stream::TerminalHandler`]) and reports observable state
//! (screen text + cursor) the same way [`crate::ReferenceTerminal`] does for
//! the Zig library, so the two can be diffed byte-for-byte.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use qwertty_term_vt::compress::CompressionMode;
use qwertty_term_vt::inspect::InspectCell;
use qwertty_term_vt::log::Log;
use qwertty_term_vt::osc::Redraw;
use qwertty_term_vt::render::{ImageProtocol, KittyPlacementKind, Overscan, RenderState};
use qwertty_term_vt::screen::selection::Selection;
use qwertty_term_vt::snapshot_format::{
    DecodeOptions, LiveDecoder, LiveProgress, State as Snapshot,
};
use qwertty_term_vt::stream::{EffectKind, Effects, Stream, TerminalHandler};
use qwertty_term_vt::terminal::{CellSize, Options, Terminal, TerminalResize};

use crate::case::{Case, Engine, Restore, Step, WriteStop};
use crate::format::{self, Call, Emit, Select};
use crate::oracle::{CursorPos, Oracle, normalize_screen_text};
use crate::render::{Drawing, Update, UpdateLog, row_text};
use crate::setting::{Key, Setting};
use crate::state::{
    Aspect, CELL_SIZE, CellText, ImageText, PlacementText, State, StyleColor, colors_text,
    image_ids, images_text, modes_text, reply_text, style_text, write_row,
};
use crate::view::{self, Act, Scroll};

/// The Rust `qwertty-term-vt` terminal, used as the in-tree oracle in differential
/// tests (the counterpart to [`crate::ReferenceTerminal`]).
pub struct RustTerminal {
    stream: Stream<TerminalHandler>,
    /// What the callbacks were told, when [`Engine::run`] installs them.
    heard: Arc<Mutex<Heard>>,
    image_ids: Vec<u32>,
    /// A live restore, and where it is in the snapshot.
    restoring: Option<(LiveDecoder, Arc<[u8]>, usize)>,
}

#[derive(Default)]
struct Heard {
    replies: Vec<u8>,
    events: String,
}

/// Callbacks that take notes. Matches those that `ReferenceTerminal` installs.
struct Listener(Arc<Mutex<Heard>>);

impl Listener {
    fn note(&self, event: &str) {
        let mut heard = self.0.lock().expect("no panic while noting");
        heard.events.push_str(event);
        heard.events.push('\n');
    }
}

impl Effects for Listener {
    fn supports(&self, kind: EffectKind) -> bool {
        // As the libghostty-rs compatible crate answers. The rest reply with their defaults.
        !matches!(
            kind,
            EffectKind::UnknownSequence
                | EffectKind::ProgramStatus
                | EffectKind::ClipboardRead
                | EffectKind::ClipboardWrite
                | EffectKind::Drop
                | EffectKind::Drag
        )
    }
    fn write_pty(&mut self, _: &mut TerminalHandler, bytes: &[u8]) {
        let mut heard = self.0.lock().expect("no panic while noting");
        heard.replies.extend_from_slice(bytes);
    }
    fn bell(&mut self, _: &mut TerminalHandler) {
        self.note("bell");
    }
    fn title_changed(&mut self, ctx: &mut TerminalHandler) {
        let title = ctx.terminal.get_title().unwrap_or_default();
        self.note(&format!("title {}", crate::encode_escaped_stream(title)));
    }
    fn pwd_changed(&mut self, ctx: &mut TerminalHandler) {
        let pwd = ctx.terminal.get_pwd().unwrap_or_default();
        self.note(&format!("pwd {}", crate::encode_escaped_stream(pwd)));
    }
    fn reset(&mut self, _: &mut TerminalHandler) {
        self.note("reset");
    }
    fn render_hold(&mut self, _: &mut TerminalHandler, held: bool) {
        self.note(&format!("hold {held}"));
    }
}

thread_local! {
    static LOG: RefCell<Log> = RefCell::default();
}

/// Give this log to every [`RustTerminal`] that this thread makes from now on.
pub fn set_log(log: Log) {
    LOG.set(log);
}

fn current_log() -> Log {
    LOG.with_borrow(Log::clone)
}

impl RustTerminal {
    /// Create a terminal with the given grid size and no scrollback.
    ///
    /// Zero scrollback keeps the plain-text dump identical to the visible
    /// grid — the comparison space of the harness — matching
    /// [`ReferenceTerminal::new`](crate::ReferenceTerminal::new).
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_scrollback(cols, rows, 0)
    }

    /// Create a terminal with the given grid size and scrollback capacity
    /// (in bytes, matching the reference's budget semantics closely enough
    /// for the harness's zero-scrollback comparisons).
    pub fn with_scrollback(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        assert!(cols > 0 && rows > 0, "grid dimensions must be non-zero");
        let mut terminal = Terminal::new(Options {
            cols,
            rows,
            max_scrollback_bytes: Some(max_scrollback),
            colors: Default::default(),
            ..Options::default()
        });
        // The C constructor turns this off, because an embedder may not have
        // Ghostty's shell integration. A reset turns it on in both.
        terminal.flags.shell_redraws_prompt = Redraw::False;
        terminal.set_log(current_log());
        let mut handler = TerminalHandler::new(terminal);
        handler.set_title_reporting(true);
        Self {
            stream: Stream::new(handler),
            heard: Arc::default(),
            image_ids: Vec::new(),
            restoring: None,
        }
    }

    fn note(&self, event: &str) {
        Listener(self.heard.clone()).note(event);
    }

    /// Replace the terminal with one restored from a snapshot. A snapshot has no embedder options.
    fn restore(&mut self, restore: &Restore) {
        const MAX: usize = 64 << 20;
        self.restoring = None;
        let restored = if restore.live {
            let options = DecodeOptions {
                max_continuation_bytes: MAX,
                compress_history: restore.compress,
                ..DecodeOptions::default()
            };
            let mut rest = &restore.bytes[..];
            LiveDecoder::ready(&mut rest, options).map(|(decoder, terminal, unfinished)| {
                let at = restore.bytes.len() - rest.len();
                self.restoring = Some((decoder, restore.bytes.clone(), at));
                let mut stream = Stream::new(TerminalHandler::new(terminal));
                stream.set_continuation_max_bytes(MAX);
                stream.feed(&unfinished);
                stream
            })
        } else {
            Snapshot::decode(&restore.bytes).and_then(|state| state.resume(MAX))
        };
        let Ok(stream) = restored else {
            return self.note("restore failed");
        };
        self.stream = stream;
        self.stream.handler.terminal.set_log(current_log());
        self.stream.handler.set_title_reporting(true);
        let listener = Listener(self.heard.clone());
        self.stream.handler.set_effects(Box::new(listener));
    }

    /// Read more of a live restore, noting what came.
    fn advance(&mut self, count: u32) {
        for _ in 0..count {
            let Some((decoder, bytes, at)) = &mut self.restoring else {
                return;
            };
            let mut rest = &bytes[*at..];
            let progress = decoder.advance(&mut rest, &mut self.stream.handler.terminal);
            *at = bytes.len() - rest.len();
            let line = match progress {
                Ok(Some(LiveProgress::Page {
                    key,
                    rows,
                    remaining,
                })) => format!("page {key} rows {rows} remaining {remaining}"),
                Ok(Some(LiveProgress::Image {
                    key,
                    image_id,
                    frame,
                    bytes,
                })) => format!("image {key} {image_id} frame {frame} bytes {bytes}"),
                Ok(None) => "restored".to_string(),
                Err(_) => "restore failed".to_string(),
            };
            if line.starts_with("restore") {
                self.restoring = None;
            }
            self.note(&line);
        }
    }

    fn compress(&mut self, full: bool) {
        let mode = if full {
            CompressionMode::Full
        } else {
            CompressionMode::Incremental
        };
        let result = self.stream.handler.terminal.compress(mode);
        self.note(&format!("compress {result:?}").to_lowercase());
    }

    /// Resize the grid.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.stream.handler.terminal.resize(cols, rows);
    }

    /// Feed bytes up to the first one that reaches a boundary in `boundaries`.
    pub fn feed_until(&mut self, bytes: &[u8], boundaries: u32) -> WriteStop {
        use qwertty_term_vt::stream::{Boundaries, EndReason, Introducer};
        let wanted = Boundaries::from_bits(boundaries).expect("known boundaries");
        let Some(stop) = self.stream.feed_until(bytes, wanted) else {
            return WriteStop {
                consumed: bytes.len(),
                ..WriteStop::default()
            };
        };
        let mut out = WriteStop {
            consumed: stop.consumed,
            reached: stop.reached.bits(),
            ..WriteStop::default()
        };
        if let Some(start) = stop.start {
            out.kind = start.kind as u32;
            out.introducer = match start.introducer {
                Introducer::Esc => 0,
                Introducer::C1 => 1,
            };
            out.byte = start.byte;
        }
        // A byte that ends one string and starts another reports the kind that ended.
        if let Some(end) = stop.end {
            out.kind = end.kind as u32;
            out.end = match end.reason {
                EndReason::StEsc => 0,
                EndReason::StC1 => 1,
                EndReason::Cancelled => 2,
                EndReason::Aborted => 3,
                EndReason::Bel => 4,
            };
            out.byte = end.byte;
        }
        out
    }

    /// Access the accumulated reply bytes (DSR/DA/CPR/DECRQSS), in order.
    pub fn output(&self) -> &[u8] {
        &self.stream.handler.output
    }

    fn terminal(&self) -> &Terminal {
        &self.stream.handler.terminal
    }

    fn selection(&self, select: Select) -> Selection {
        use qwertty_term_vt::point::{Coordinate, Point, Tag};
        let pin = |(x, y): (usize, usize)| {
            let at = Point::new(Tag::Screen, Coordinate::new(x as u16, y as u32));
            let pages = &self.terminal().screen().pages;
            pages.pin(at).expect("a cell on the screen")
        };
        Selection::init(pin(select.start), pin(select.end), select.rectangle)
    }

    /// Run the formatter and return its exact output, which need not be UTF-8.
    fn format(&self, call: &Call) -> Vec<u8> {
        use qwertty_term_vt::formatter::{
            Content, Format, FormatOpt, Options, Output, TerminalExtra, TerminalFormatter,
        };
        let opts = Options {
            emit: FormatOpt(match call.emit {
                Emit::Plain => Format::Plain,
                Emit::Vt => Format::Vt,
                Emit::Html => Format::Html,
            }),
            trim: call.trim,
            unwrap: call.unwrap,
            ..Options::default()
        };
        let mut out = Output::new();
        let mut formatter = TerminalFormatter::new(self.terminal(), &opts);
        formatter.extra = if call.extras {
            TerminalExtra::all()
        } else {
            TerminalExtra::none()
        };
        if let Some(select) = call.select {
            formatter.content = Content::Selection(self.selection(select));
        }
        formatter.format(&mut out);
        out.into_bytes()
    }

    /// Plain-text dump produced by the **ported formatter**
    /// ([`qwertty_term_vt::formatter`]) with `trim = true`, whole active screen —
    /// the Rust mirror of [`ReferenceTerminal::raw_text`](crate::ReferenceTerminal::raw_text)
    /// (`ghostty_formatter_terminal_*`, PLAIN). Used by the formatter
    /// differential test.
    pub fn formatter_raw_text(&self) -> String {
        use qwertty_term_vt::formatter::{Options, TerminalExtra};
        self.terminal()
            .format(&Options::plain(), &TerminalExtra::none())
    }

    /// Styled dump via the ported **VT** formatter (`Options::vt`) — re-emits the
    /// screen as VT sequences INCLUDING SGR attributes, the Rust mirror of
    /// [`ReferenceTerminal::raw_text_vt`](crate::ReferenceTerminal::raw_text_vt).
    /// Used by the differential oracle to compare cell attributes, which the
    /// plain-text dump discards.
    pub fn formatter_vt_text(&self) -> String {
        use qwertty_term_vt::formatter::{Options, TerminalExtra};
        self.terminal()
            .format(&Options::vt(), &TerminalExtra::none())
    }
}

impl Oracle for RustTerminal {
    fn feed(&mut self, bytes: &[u8]) {
        self.stream.feed(bytes);
    }

    fn text(&self) -> String {
        // Mirror `ReferenceTerminal::text` exactly: dump through the (ported)
        // plain-text formatter over the whole screen, INCLUDING scrollback —
        // not the viewport-only `plain_string`. The trait contract says `text`
        // includes retained scrollback, and the reference side does; using the
        // viewport here made the oracle blind to scrolled-off content (it could
        // not observe divergences above the active area).
        normalize_screen_text(&self.formatter_raw_text())
    }

    fn styled_text(&self) -> String {
        self.formatter_vt_text()
    }

    fn cursor(&self) -> CursorPos {
        let cursor = &self.terminal().screen().cursor;
        CursorPos {
            row: cursor.y,
            col: cursor.x,
        }
    }

    fn term_state(&self) -> crate::TermState {
        use qwertty_term_vt::modes::Mode;
        use qwertty_term_vt::terminal::ScreenKey;
        let t = self.terminal();
        let pages = &t.screen().pages;
        crate::TermState {
            pending_wrap: t.screen().cursor.pending_wrap,
            alt_screen: t.screens.active_key() == ScreenKey::Alternate,
            cursor_visible: t.modes.get(Mode::CursorVisible),
            // Mirror ghostty MOUSE_TRACKING: it reports whether any of the mouse
            // DEC private *mode flags* is set — NOT the derived `mouse_event`
            // enum. The two can disagree: disabling one mode (e.g. `?1003l`)
            // resets the `mouse_event` enum to none while a different mode's flag
            // (e.g. X10) stays set, so tracking is still "on" by the flags.
            mouse_tracking: t.modes.get(Mode::MouseEventX10)
                || t.modes.get(Mode::MouseEventNormal)
                || t.modes.get(Mode::MouseEventButton)
                || t.modes.get(Mode::MouseEventAny),
            // "total rows minus the viewport" — mirror of ghostty SCROLLBACK_ROWS.
            scrollback_rows: pages.total_rows().saturating_sub(pages.rows() as usize),
        }
    }
}

impl RustTerminal {
    /// Run every step, updating a render state after each.
    fn steps(case: &Case) -> (Self, RustRender) {
        let mut terminal = Self::with_scrollback(case.cols, case.rows, case.scrollback);
        terminal.image_ids = image_ids(case);
        terminal.stream.set_continuation_max_bytes(64 << 20);
        let listener = Listener(terminal.heard.clone());
        terminal.stream.handler.set_effects(Box::new(listener));
        terminal.resize_with_cells(case.cols, case.rows);
        let mut render = RustRender::default();
        render.update(&mut terminal);
        for step in &case.steps {
            match step {
                Step::Feed(bytes) => terminal.feed(bytes),
                Step::Resize(cols, rows) => {
                    terminal.resize_with_cells(*cols, *rows);
                }
                Step::Set(setting) => terminal.set(*setting),
                Step::Restore(restore) => {
                    terminal.restore(restore);
                    render = RustRender {
                        log: render.log,
                        ..RustRender::default()
                    };
                }
                Step::Advance(count) => terminal.advance(*count),
                Step::Compress { full } => terminal.compress(*full),
            }
            render.update(&mut terminal);
        }
        (terminal, render)
    }
}

impl Engine for RustTerminal {
    fn replay(case: &Case) {
        Self::steps(case);
    }

    fn save(case: &Case) -> Vec<u8> {
        let terminal = Self::steps(case).0;
        let state = Snapshot::capture_stream(&terminal.stream).expect("unfinished input is kept");
        state.encode().expect("a terminal can be saved")
    }

    fn run(case: &Case) -> State {
        let (mut terminal, mut render) = Self::steps(case);
        let mut state = terminal.state();
        let snapshot = Snapshot::capture(terminal.terminal());
        crate::hidden::record(snapshot, &mut state);
        state.set(Aspect::Render, render.drawing().text());
        render.log.finish(&mut state);
        let cursor = terminal.cursor();
        let total = terminal.terminal().screen().pages.total_rows();
        let size = render.drawing().size;
        view::capture(
            &mut state,
            size,
            total,
            (usize::from(cursor.col), usize::from(cursor.row)),
            |act| {
                render.act(&mut terminal, act);
                render.update(&mut terminal);
                (render.log.take_dirty(), render.drawing())
            },
        );
        state
    }
}

impl RustTerminal {
    /// Change an option as `ghostty_terminal_set` does in the compatible crate.
    fn set(&mut self, Setting { key, value }: Setting) {
        use qwertty_term_vt::color::Rgb;
        use qwertty_term_vt::modes;
        use qwertty_term_vt::screen::cursor::CursorStyle;
        use qwertty_term_vt::terminal::ScreenKey;
        let size = value.map(|v| v as usize);
        let on = value.map(|v| v != 0);
        if let Key::KittyMaxBytes | Key::ApcMaxBytes = key {
            use qwertty_term_vt::apc::Protocol;
            self.stream.set_apc_max_bytes(Protocol::Kitty, size);
            if key == Key::ApcMaxBytes {
                self.stream.set_apc_max_bytes(Protocol::Glyph, size);
            }
            return;
        }
        if key == Key::GlyphProtocol {
            return self.stream.set_glyph_protocol(on.unwrap_or(false));
        }
        if key == Key::ChecksumReport {
            let handler = &mut self.stream.handler;
            return handler.set_xt_checksum_reporting(on.unwrap_or(false));
        }
        let t = &mut self.stream.handler.terminal;
        let color = value.map(|v| {
            let [_, r, g, b] = (v as u32).to_be_bytes();
            Rgb { r, g, b }
        });
        match key {
            Key::Foreground | Key::Background | Key::CursorColor => {
                let colors = &mut t.colors;
                let which = match key {
                    Key::Foreground => &mut colors.foreground,
                    Key::Background => &mut colors.background,
                    _ => &mut colors.cursor,
                };
                which.default = color;
                t.flags.dirty.palette = true;
            }
            Key::ImageLimit => t.set_kitty_graphics_size_limit(size.unwrap_or(10_000_000)),
            Key::CursorStyle => t.set_default_cursor_style(match value {
                Some(0) => CursorStyle::Bar,
                Some(2) => CursorStyle::Underline,
                Some(3) => CursorStyle::BlockHollow,
                _ => CursorStyle::Block,
            }),
            Key::CursorBlink => t.set_default_cursor_blink(Some(on.unwrap_or(false))),
            Key::ScrollbackBytes | Key::ScrollbackLines => {
                let primary = t.screens.get_mut(ScreenKey::Primary).expect("primary");
                if key == Key::ScrollbackLines {
                    primary.pages.set_max_lines(size);
                } else {
                    let max = size.unwrap_or(10_000);
                    primary.pages.set_max_bytes(Some(max));
                    primary.no_scrollback = max == 0;
                    if max == 0 {
                        primary.erase_history(None);
                    }
                }
                primary.kitty_images.mark_dirty();
            }
            Key::DefaultModeOn | Key::DefaultModeOff | Key::ModeOn | Key::ModeOff => {
                let mode = value.and_then(|v| modes::mode_from_int(v as u16, false));
                let Some(mode) = mode else { return };
                match key {
                    Key::ModeOn => t.modes.set(mode, true),
                    Key::ModeOff => t.modes.set(mode, false),
                    _ if modes::default_configurable(mode) => {
                        t.modes.set_default(mode, key == Key::DefaultModeOn);
                    }
                    _ => {}
                }
            }
            Key::PullScrollback => t.flags.resize_pull_scrollback = on.unwrap_or(true),
            Key::ChecksumExtension => {
                let bits = value.unwrap_or(0);
                if bits < 32 {
                    t.set_default_xt_checksum(bits as u8);
                }
            }
            Key::ApcMaxBytes | Key::KittyMaxBytes | Key::GlyphProtocol | Key::ChecksumReport => {
                unreachable!("handled above")
            }
        }
    }

    /// Resize as an embedder does, which also reports the size if mode 2048 is set.
    fn resize_with_cells(&mut self, cols: u16, rows: u16) {
        let (width, height) = CELL_SIZE;
        self.stream
            .handler
            .resize(TerminalResize {
                cols,
                rows,
                cell_size_px: Some(CellSize { width, height }),
            })
            .expect("the grid size is valid");
    }

    /// Capture every aspect of the terminal's state.
    pub fn state(&mut self) -> State {
        use qwertty_term_vt::inspect::screen_rows;
        use qwertty_term_vt::modes::mode_from_int;
        use qwertty_term_vt::terminal::ScreenKey;

        let mut state = State::default();
        let scrollbar = self.stream.handler.terminal.screen_mut().pages.scrollbar();
        let t = self.terminal();
        let screen = t.screen();

        let mut cells = String::new();
        let mut rows = String::new();
        for (y, row) in screen_rows(&screen.pages).iter().enumerate() {
            let start = cells.len();
            for (x, cell) in row.cells.iter().enumerate() {
                cell_text(cell).write(x, &mut cells);
            }
            if cells.len() > start {
                cells.insert_str(start, &format!("{y}"));
                cells.push('\n');
            }
            write_row(
                y,
                row.wrap,
                row.wrap_continuation,
                row.semantic_prompt as u32,
                row.kitty_virtual_placeholder,
                &mut rows,
            );
        }
        state.set(Aspect::Cells, cells);
        state.set(Aspect::Rows, rows);
        let cursor = &screen.cursor;
        state.set(
            Aspect::Cursor,
            format!(
                "row {} col {} wrap {}",
                cursor.y, cursor.x, cursor.pending_wrap
            ),
        );
        state.set(Aspect::Pen, rust_style(&cursor.style));
        let alternate = t.screens.active_key() == ScreenKey::Alternate;
        state.set(
            Aspect::Screen,
            if alternate { "alternate" } else { "primary" },
        );
        let total = screen.pages.total_rows();
        state.set(
            Aspect::Scrollback,
            format!(
                "total {total} scrollback {} scrollbar {}+{}/{}",
                total.saturating_sub(screen.pages.rows() as usize),
                scrollbar.offset,
                scrollbar.len,
                scrollbar.total
            ),
        );
        state.set(
            Aspect::Modes,
            modes_text(|value, ansi| mode_from_int(value, ansi).map(|mode| t.modes.get(mode))),
        );
        state.set(
            Aspect::Input,
            format!(
                "kitty {} mouse {} shape {}{}",
                screen.kitty_keyboard.current().int(),
                self.term_state().mouse_tracking,
                t.mouse_shape as u32,
                crate::input::rust_text(t)
            ),
        );
        let rgb = |c: qwertty_term_vt::color::Rgb| (c.r, c.g, c.b);
        state.set(
            Aspect::Colors,
            colors_text(
                [
                    t.colors.foreground.get().map(rgb),
                    t.colors.background.get().map(rgb),
                    t.colors.cursor.get().map(rgb),
                ],
                t.colors.palette.current.iter().map(|c| rgb(*c)),
            ),
        );
        state.set(
            Aspect::Metadata,
            format!(
                "title {}\npwd {}",
                crate::encode_escaped_stream(t.get_title().unwrap_or_default()),
                crate::encode_escaped_stream(t.get_pwd().unwrap_or_default())
            ),
        );
        let heard = self.heard.lock().expect("no panic while noting");
        state.set(Aspect::Reply, reply_text(&heard.replies));
        state.set(Aspect::Events, heard.events.as_str());
        state.set(Aspect::Images, self.images_text());
        let cursor = self.cursor();
        format::capture(
            &mut state,
            (usize::from(t.cols), t.screen().pages.total_rows()),
            (usize::from(cursor.col), usize::from(cursor.row)),
            |call| self.format(call),
        );
        state
    }

    fn images_text(&self) -> String {
        use qwertty_term_vt::kitty::storage::Location;
        use qwertty_term_vt::kitty::{TerminalGeometry, command};
        use qwertty_term_vt::point::Tag;

        let t = self.terminal();
        let pages = &t.screen().pages;
        let storage = &t.screen().kitty_images;
        let geometry = TerminalGeometry::new(t.cols, t.rows, t.width_px, t.height_px);
        let images = self
            .image_ids
            .iter()
            .copied()
            .chain(storage.placements.keys().map(|key| key.image_id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|id| storage.image_by_id(id))
            .map(|image| ImageText {
                id: image.id,
                number: image.number,
                size: (image.width, image.height),
                format: match image.format {
                    command::Format::Rgb => 0,
                    command::Format::Rgba => 1,
                    command::Format::Png => 2,
                    command::Format::GrayAlpha => 3,
                    command::Format::Gray => 4,
                },
                data: image.render_data().unwrap_or_default().to_vec(),
            })
            .collect();
        let placements = storage
            .placements
            .iter()
            .map(|(key, p)| {
                let image = storage.image_by_id(key.image_id);
                let position = image
                    .and_then(|img| p.rect(pages, img, &geometry))
                    .and_then(|rect| pages.point_from_pin(Tag::Screen, rect.top_left))
                    .map(|pt| (i64::from(pt.coord().x), i64::from(pt.coord().y)));
                PlacementText {
                    image: key.image_id,
                    placement: key.placement_id.id,
                    is_virtual: matches!(p.location, Location::Virtual),
                    offset: (p.x_offset, p.y_offset),
                    source: [p.source_x, p.source_y, p.source_width, p.source_height],
                    grid: (p.columns, p.rows),
                    z: p.z,
                    position,
                    pixels: image.map(|image| p.pixel_size(image, &geometry)),
                    cells: image.map(|image| p.grid_size(image, &geometry)),
                }
            })
            .collect();
        images_text(images, placements)
    }
}

fn cell_text(inspect: &qwertty_term_vt::inspect::InspectCell) -> CellText {
    use qwertty_term_vt::page::ContentTag;
    use qwertty_term_vt::page::hyperlink::LinkKey;
    let cell = inspect.cell;
    let value = match cell.content_tag() {
        ContentTag::Codepoint | ContentTag::CodepointGrapheme => {
            let mut value = vec![cell.codepoint()];
            value.extend(&inspect.extra_codepoints);
            value
        }
        ContentTag::BgColorPalette => vec![u32::from(cell.color_palette())],
        ContentTag::BgColorRgb => {
            let (r, g, b) = cell.color_rgb();
            vec![u32::from(r), u32::from(g), u32::from(b)]
        }
    };
    CellText {
        content: cell.content_tag() as u32,
        value,
        wide: cell.wide() as u32,
        protected: cell.protected(),
        semantic: cell.semantic_content() as u32,
        style: rust_style(&inspect.style),
        link: inspect.link.as_ref().map(|link| match link {
            LinkKey::Implicit(_, uri) | LinkKey::Explicit(_, uri) => uri.clone(),
        }),
    }
}

fn rust_style(style: &qwertty_term_vt::page::style::Style) -> String {
    use qwertty_term_vt::page::style::Color;
    let color = |c: Color| match c {
        Color::None => StyleColor::None,
        Color::Palette(i) => StyleColor::Palette(i),
        Color::Rgb(c) => StyleColor::Rgb(c.r, c.g, c.b),
    };
    let f = style.flags;
    let flags = [
        f.bold,
        f.italic,
        f.faint,
        f.blink,
        f.inverse,
        f.invisible,
        f.strikethrough,
        f.overline,
    ]
    .iter()
    .enumerate()
    .fold((f.underline as u16) << 8, |flags, (i, on)| {
        flags | (u16::from(*on) << i)
    });
    style_text(
        color(style.fg_color),
        color(style.bg_color),
        color(style.underline_color),
        flags,
    )
}

/// The Rust render state, updated by [`RustTerminal::run`] after every step.
#[derive(Default)]
struct RustRender {
    state: RenderState,
    log: UpdateLog,
}

impl RustRender {
    fn update(&mut self, terminal: &mut RustTerminal) {
        self.state.update(&mut terminal.stream.handler.terminal);
        self.log.push(Update {
            dirty: self.state.dirty as u32,
            rows: self.state.row_data[self.state.row_data_range()]
                .iter()
                .map(|row| (row.dirty, [row.id().serial, u64::from(row.id().y)]))
                .collect(),
            images: self.state.image_placements_generation(),
        });
        self.state.clean();
    }

    fn act(&mut self, terminal: &mut RustTerminal, act: Act) {
        use qwertty_term_vt::screen::Scroll as To;
        let selection = match act {
            Act::Select(Some(select)) => Some(terminal.selection(select)),
            _ => None,
        };
        let screen = terminal.stream.handler.terminal.screen_mut();
        match act {
            Act::Overscan(above, below) => self.state.overscan_request = Overscan { above, below },
            Act::Select(_) => screen.select(selection),
            Act::Scroll(scroll) => screen.scroll(match scroll {
                Scroll::Top => To::Top,
                Scroll::Bottom => To::Active,
                Scroll::Delta(n) => To::DeltaRow(n),
                Scroll::Row(n) => To::Row(n),
                Scroll::Prompt(n) => To::DeltaPrompt(n),
            }),
            Act::Feed(bytes) => terminal.feed(bytes),
            Act::Resize(cols, rows) => terminal.resize_with_cells(cols, rows),
        }
    }

    fn drawing(&self) -> Drawing {
        let state = &self.state;
        let mut rows = String::new();
        for y in state.row_data_range() {
            let row = &state.row_data[y];
            let mut cells = String::new();
            for (x, cell) in row.cells().iter().enumerate() {
                let mut text = cell_text(&InspectCell {
                    cell: *cell,
                    extra_codepoints: row.grapheme(x).to_vec(),
                    style: row.style(x),
                    link: None,
                });
                text.link = cell.hyperlink().then(Vec::new);
                text.write(x, &mut cells);
            }
            rows.push_str(&row_text(
                state.viewport_y(y) as i32,
                &cells,
                row.selection.map(|[start, end]| (start, end)),
            ));
        }
        let rgb = |c: qwertty_term_vt::color::Rgb| (c.r, c.g, c.b);
        let cursor = &state.cursor;
        let images = state.image_placement_iterator().map(|p| {
            let ImageProtocol::Kitty { kind, placement_id } = p.protocol;
            let kind = match kind {
                KittyPlacementKind::Virtual => 0,
                KittyPlacementKind::Relative => 1,
                KittyPlacementKind::Fixed => 2,
            };
            let values = [
                p.layer as i64,
                p.z.into(),
                p.x.into(),
                p.y.into(),
                p.cols.into(),
                p.rows.into(),
                p.offset_x.into(),
                p.offset_y.into(),
                p.width.into(),
                p.height.into(),
                p.source_x.into(),
                p.source_y.into(),
                p.source_width.into(),
                p.source_height.into(),
                placement_id.into(),
                kind,
            ];
            (p.image_id, values)
        });
        Drawing {
            size: (state.cols, state.rows),
            overscan: (state.overscan.above, state.overscan.below),
            cursor: cursor.viewport.map(|v| (v.x, v.y, v.wide_tail)),
            cursor_look: (
                cursor.visual_style as u32,
                cursor.visible,
                cursor.blinking,
                cursor.password_input,
            ),
            foreground: rgb(state.colors.foreground),
            background: rgb(state.colors.background),
            cursor_color: state.colors.cursor.map(rgb),
            rows,
            images: images.collect(),
        }
    }
}
