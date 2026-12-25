//! Synchronous embedder callbacks, matching stream_terminal.zig's Handler.Effects.
//! A callback observes terminal state at the byte that triggered it, even when
//! a single feed contains multiple complete frames.

use std::any::Any;

use super::{ColorScheme, TerminalHandler};
use crate::clipboard::{ClipboardRead, ClipboardWrite, ReadReply, WriteReply};
use crate::osc;

/// Effects whose presence may change the terminal's reply or behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectKind {
    WritePty,
    Bell,
    DesktopNotification,
    KittyNotification,
    Drop,
    Drag,
    ColorScheme,
    DeviceAttributes,
    Enquiry,
    Size,
    TitleChanged,
    PwdChanged,
    ProgressReport,
    ProgramStatus,
    SemanticPrompt,
    Reset,
    ResizeWindow,
    ClipboardWrite,
    ClipboardRead,
    Xtversion,
    RenderHold,
    UnknownSequence,
    Tmux,
}

/// Reply fields for primary, secondary and tertiary device attributes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Attributes {
    pub conformance_level: u16,
    pub features: Vec<u16>,
    pub device_type: u16,
    pub firmware_version: u16,
    pub rom_cartridge: u16,
    pub unit_id: u32,
}

impl Default for Attributes {
    fn default() -> Self {
        Self {
            conformance_level: 62,
            features: vec![22],
            device_type: 1,
            firmware_version: 0,
            rom_cartridge: 0,
            unit_id: 0,
        }
    }
}

/// Geometry supplied by the embedder for XTWINOPS and mode 2048.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    pub rows: u16,
    pub columns: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

/// A resize request. The embedder decides whether to apply it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResizeWindow {
    /// A zero dimension means to keep that dimension unchanged.
    Grid { rows: u16, columns: u16 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SemanticPromptKind {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd,
}

/// One shell integration event after applying its effect to the screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SemanticPrompt<'a> {
    pub kind: SemanticPromptKind,
    pub prompt_kind: osc::PromptKind,
    pub exit_code: Option<i32>,
    pub command: &'a [u8],
    pub err: &'a [u8],
}

/// A completed, unrecognized sequence. Content excludes the framing bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnknownSequence<'a> {
    Apc {
        content: &'a [u8],
        truncated: bool,
    },
    Osc {
        content: &'a [u8],
        truncated: bool,
        terminator: osc::Terminator,
    },
}

/// Host operations performed synchronously by a [`TerminalHandler`].
///
/// Override [`supports`](Self::supports) for the callbacks you install. The
/// handler never calls the others, and answers the program as if there were no
/// callbacks: replies wait in [`TerminalHandler::take_output`], and queries use
/// the values set on the handler.
///
/// Callbacks can inspect the current frame through `ctx.terminal`. Do not
/// recursively feed the stream. Borrowed data expires on return.
///
/// ```
/// use qwertty_term_vt::stream::{EffectKind, Effects, Stream, TerminalHandler};
/// use qwertty_term_vt::terminal::{Options, Terminal};
///
/// #[derive(Default)]
/// struct Host {
///     bells: usize,
/// }
///
/// impl Effects for Host {
///     fn supports(&self, kind: EffectKind) -> bool {
///         kind == EffectKind::Bell
///     }
///     fn bell(&mut self, _: &mut TerminalHandler) {
///         self.bells += 1;
///     }
/// }
///
/// let terminal = Terminal::new(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
/// let mut stream = Stream::new(TerminalHandler::new(terminal));
/// stream.handler.set_effects(Box::new(Host::default()));
/// stream.feed(b"\x07\x1b[5n");
/// assert_eq!(stream.handler.effect_handler::<Host>().unwrap().bells, 1);
/// assert_eq!(stream.handler.take_output(), b"\x1b[0n");
/// ```
#[allow(unused_variables)]
pub trait Effects: Any {
    /// Which callbacks this handles. The default is none, and then nothing is called.
    fn supports(&self, kind: EffectKind) -> bool {
        false
    }
    fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {}
    /// Native drop registration, acceptance, data request or conclusion.
    fn drop_event(&mut self, ctx: &mut TerminalHandler, event: &crate::dnd::DropEvent) {}
    /// Native drag offer, image, data or cancellation.
    fn drag_event(&mut self, ctx: &mut TerminalHandler, event: &crate::dnd::DragEvent) {}
    fn bell(&mut self, ctx: &mut TerminalHandler) {}
    fn desktop_notification(&mut self, ctx: &mut TerminalHandler, title: &[u8], body: &[u8]) {}
    /// One OSC 99 sequence, as the program sent it.
    ///
    /// The host joins the chunks of a notification, decodes the payload, and
    /// answers queries and reports itself: the engine sends no reply. libghostty
    /// has no such callback; it parses the sequence and drops it.
    fn kitty_notification(
        &mut self,
        ctx: &mut TerminalHandler,
        notification: &osc::KittyDesktopNotification,
    ) {
    }
    fn color_scheme(&mut self, ctx: &mut TerminalHandler) -> Option<ColorScheme> {
        None
    }
    fn device_attributes(&mut self, ctx: &mut TerminalHandler) -> Option<Attributes> {
        None
    }
    fn enquiry(&mut self, ctx: &mut TerminalHandler, out: &mut Vec<u8>) {}
    fn size(&mut self, ctx: &mut TerminalHandler) -> Option<Size> {
        None
    }
    fn title_changed(&mut self, ctx: &mut TerminalHandler) {}
    fn pwd_changed(&mut self, ctx: &mut TerminalHandler) {}
    fn progress_report(&mut self, ctx: &mut TerminalHandler, report: osc::ProgressReport) {}
    fn program_status(&mut self, ctx: &mut TerminalHandler, report: &osc::ProgramStatusReport) {}
    fn semantic_prompt(&mut self, ctx: &mut TerminalHandler, event: &SemanticPrompt<'_>) {}
    fn reset(&mut self, ctx: &mut TerminalHandler) {}
    fn resize_window(&mut self, ctx: &mut TerminalHandler, request: ResizeWindow) {}
    /// Replace the clipboard. `None` means the write was denied.
    fn clipboard_write(
        &mut self,
        ctx: &mut TerminalHandler,
        write: &ClipboardWrite<'_>,
    ) -> Option<WriteReply> {
        None
    }
    /// Read the clipboard and pass the answer to `reply`, which copies what it
    /// needs. Only the first answer counts, and it is sent to the program after
    /// this returns. No answer means the read was denied.
    fn clipboard_read(
        &mut self,
        ctx: &mut TerminalHandler,
        read: &ClipboardRead<'_>,
        reply: &mut dyn FnMut(ReadReply<'_>),
    ) {
    }
    fn xtversion(&mut self, ctx: &mut TerminalHandler, out: &mut Vec<u8>) {}
    /// A hold starts before the next byte is processed. It ends on mode
    /// reset, a full reset, or resize. Repeated sets and resets are silent.
    fn render_hold(&mut self, ctx: &mut TerminalHandler, held: bool) {}
    fn unknown_sequence(&mut self, ctx: &mut TerminalHandler, sequence: &UnknownSequence<'_>) {}
    /// What tmux said in control mode. libghostty has no such callback; its
    /// tmux support is only used by the application.
    fn tmux(&mut self, ctx: &mut TerminalHandler, notification: &crate::tmux::Notification) {}
}

impl TerminalHandler {
    /// Call `effects` for what it [supports](Effects::supports).
    ///
    /// Keep draining [`take_output`](Self::take_output) unless that includes
    /// [`EffectKind::WritePty`]. To have no replies at all, use
    /// [`set_write_pty_enabled`](Self::set_write_pty_enabled).
    pub fn set_effects(&mut self, effects: Box<dyn Effects + Send>) {
        self.effects = Some(effects);
    }

    /// Return to the queue-based interface and return the previous callbacks.
    pub fn take_effects(&mut self) -> Option<Box<dyn Effects + Send>> {
        self.effects.take()
    }

    /// The callbacks that [`set_effects`](Self::set_effects) installed, if they
    /// have the type `E`. `None` while one of them is running.
    pub fn effect_handler<E: Effects>(&self) -> Option<&E> {
        let effects: &dyn Any = self.effects.as_deref()?;
        effects.downcast_ref()
    }

    /// Like [`effect_handler`](Self::effect_handler), to change the state.
    pub fn effect_handler_mut<E: Effects>(&mut self) -> Option<&mut E> {
        let effects: &mut dyn Any = self.effects.as_deref_mut()?;
        effects.downcast_mut()
    }

    pub(super) fn supports(&self, kind: EffectKind) -> bool {
        self.effects.as_ref().is_some_and(|fx| fx.supports(kind))
    }

    /// Move the callbacks out while lending the whole handler to the host.
    pub(super) fn with_effects<R>(
        &mut self,
        f: impl FnOnce(&mut dyn Effects, &mut Self) -> R,
    ) -> Option<R> {
        let mut fx = self.effects.take()?;
        // A host can also serve a drop from a bell or render callback.
        // Drain its replies only once the callback object is available again.
        let defer_dnd = self.terminal.dnd.is_some() && self.dnd_events.is_none();
        if defer_dnd {
            self.dnd_events = Some(Default::default());
        }
        let result = f(&mut *fx, self);
        self.effects.get_or_insert(fx);
        if defer_dnd {
            self.drain_dnd();
        }
        Some(result)
    }

    pub(super) fn render_hold(&mut self, held: bool) {
        if self.supports(EffectKind::RenderHold) {
            self.with_effects(|fx, ctx| fx.render_hold(ctx, held));
        }
    }

    pub(super) fn report_prompt(&mut self, cmd: &osc::SemanticPrompt) {
        use osc::SemanticPromptAction as A;
        if !self.supports(EffectKind::SemanticPrompt) {
            return;
        }
        let mut command = Vec::new();
        let mut event = SemanticPrompt {
            kind: SemanticPromptKind::PromptStart,
            prompt_kind: osc::PromptKind::Initial,
            exit_code: None,
            command: &[],
            err: &[],
        };
        match cmd.action {
            A::FreshLine => return,
            A::FreshLineNewPrompt | A::NewCommand | A::PromptStart => {
                event.prompt_kind = cmd.prompt_kind().unwrap_or(osc::PromptKind::Initial);
            }
            A::EndPromptStartInput | A::EndPromptStartInputTerminateEol => {
                event.kind = SemanticPromptKind::InputStart;
            }
            A::EndInputStartOutput => {
                event.kind = SemanticPromptKind::OutputStart;
                if cmd.write_command_line_bytes(&mut command).is_ok() {
                    event.command = &command;
                }
            }
            A::EndCommand => {
                event.kind = SemanticPromptKind::CommandEnd;
                event.exit_code = cmd.exit_code();
                event.err = cmd.err().unwrap_or_default();
            }
        }
        self.with_effects(|fx, ctx| fx.semantic_prompt(ctx, &event));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};

    /// Callbacks for nothing but the bell.
    #[derive(Default)]
    struct Bells(usize);

    impl Effects for Bells {
        fn supports(&self, kind: EffectKind) -> bool {
            kind == EffectKind::Bell
        }

        fn bell(&mut self, _: &mut TerminalHandler) {
            self.0 += 1;
        }
    }

    #[test]
    fn unhandled_replies_are_the_same_as_without_callbacks() {
        let reply = |effects: Option<Bells>, query: &[u8]| {
            let mut handler = TerminalHandler::new(Terminal::new(Default::default()).unwrap());
            handler.set_cell_size(8, 16);
            handler.set_color_scheme(ColorScheme::Dark);
            handler.set_enquiry_response(b"answer");
            if let Some(effects) = effects {
                handler.set_effects(Box::new(effects));
            }
            let mut stream = Stream::new(handler);
            stream.feed(query);
            stream.handler.take_output()
        };
        for query in [
            &b"\x1b[5n"[..], // status
            b"\x1b[6n",      // cursor position
            b"\x1b[c",       // device attributes
            b"\x1b[>c",
            b"\x1b[=c",
            b"\x05",         // enquiry
            b"\x1b[>q",      // version
            b"\x1b[14t",     // size in pixels
            b"\x1b[?2048h",  // size reports
            b"\x1b[?996n",   // color scheme
            b"\x1b[?2026$p", // mode
        ] {
            let expected = reply(None, query);
            let name = query.escape_ascii();
            assert!(!expected.is_empty(), "{name}");
            assert_eq!(reply(Some(Bells(0)), query), expected, "{name}");
        }
    }

    #[test]
    fn state_can_be_read_back() {
        let mut stream = Stream::new(TerminalHandler::new(
            Terminal::new(Default::default()).unwrap(),
        ));
        assert!(stream.handler.effect_handler::<Bells>().is_none());
        stream.handler.set_effects(Box::new(Bells(0)));
        stream.feed(b"\x07\x07");
        assert_eq!(stream.handler.effect_handler::<Bells>().unwrap().0, 2);
        stream.handler.effect_handler_mut::<Bells>().unwrap().0 = 0;
        stream.feed(b"\x07");
        assert_eq!(stream.handler.effect_handler::<Bells>().unwrap().0, 1);
        assert!(stream.handler.effect_handler::<Capture>().is_none());
    }

    use super::*;
    use crate::modes::Mode;
    use crate::stream::{Handler, Stream};
    use crate::terminal::Terminal;

    #[derive(Debug, Eq, PartialEq)]
    enum Event {
        Hold(bool, String),
        Title(Vec<u8>),
        Pwd(Vec<u8>),
        Bell,
        Notification(Vec<u8>, Vec<u8>),
        Progress(osc::ProgressState, Option<u8>),
        Reset,
        Grid(u16, u16),
        Prompt(osc::PromptKind, u16),
        Input,
        Output(Vec<u8>),
        End(Option<i32>, Vec<u8>),
    }

    struct Capture(Sender<Event>);

    impl Effects for Capture {
        fn supports(&self, _: EffectKind) -> bool {
            true
        }

        fn render_hold(&mut self, ctx: &mut TerminalHandler, held: bool) {
            assert_eq!(ctx.terminal.modes.get(Mode::SynchronizedOutput), held);
            let frame = ctx.terminal.snapshot();
            let row: String = frame.all_rows[frame.active_start]
                .cells
                .iter()
                .map(|c| c.ch)
                .collect();
            self.0
                .send(Event::Hold(held, row.trim_end().to_owned()))
                .unwrap();
        }

        fn bell(&mut self, _: &mut TerminalHandler) {
            self.0.send(Event::Bell).unwrap();
        }

        fn title_changed(&mut self, ctx: &mut TerminalHandler) {
            self.0
                .send(Event::Title(
                    ctx.terminal.get_title().unwrap_or_default().to_vec(),
                ))
                .unwrap();
        }

        fn pwd_changed(&mut self, ctx: &mut TerminalHandler) {
            self.0
                .send(Event::Pwd(
                    ctx.terminal.get_pwd().unwrap_or_default().to_vec(),
                ))
                .unwrap();
        }

        fn desktop_notification(&mut self, _: &mut TerminalHandler, title: &[u8], body: &[u8]) {
            self.0
                .send(Event::Notification(title.to_vec(), body.to_vec()))
                .unwrap();
        }

        fn progress_report(&mut self, _: &mut TerminalHandler, report: osc::ProgressReport) {
            self.0
                .send(Event::Progress(report.state, report.progress))
                .unwrap();
        }

        fn reset(&mut self, ctx: &mut TerminalHandler) {
            assert_eq!(ctx.terminal.get_title(), None);
            assert_eq!(ctx.terminal.get_pwd(), None);
            assert_eq!(ctx.terminal.screen().cursor.x, 0);
            self.0.send(Event::Reset).unwrap();
        }

        fn resize_window(&mut self, _: &mut TerminalHandler, request: ResizeWindow) {
            let ResizeWindow::Grid { rows, columns } = request;
            self.0.send(Event::Grid(rows, columns)).unwrap();
        }

        fn semantic_prompt(&mut self, ctx: &mut TerminalHandler, event: &SemanticPrompt<'_>) {
            let observed = match event.kind {
                SemanticPromptKind::PromptStart => {
                    Event::Prompt(event.prompt_kind, ctx.terminal.screen().cursor.x)
                }
                SemanticPromptKind::InputStart => Event::Input,
                SemanticPromptKind::OutputStart => Event::Output(event.command.to_vec()),
                SemanticPromptKind::CommandEnd => Event::End(event.exit_code, event.err.to_vec()),
            };
            self.0.send(observed).unwrap();
        }
    }

    fn capture() -> (Stream<TerminalHandler>, Receiver<Event>) {
        let (send, receive) = mpsc::channel();
        let mut handler = TerminalHandler::new(Terminal::new(Default::default()).unwrap());
        handler.set_effects(Box::new(Capture(send)));
        (Stream::new(handler), receive)
    }

    #[test]
    fn render_hold_transitions_capture_completed_frames() {
        use Event::Hold;
        let (mut s, events) = capture();
        s.feed(b"\x1b[?2026lAB\x1b[?2026h\x1b[HXY\x1b[?2026h");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [Hold(true, "AB".into())]
        );
        s.feed(b"Z\x1b[?2026l\x1b[?2026l\x1b[?2026h\x1b[H123");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [Hold(false, "XYZ".into()), Hold(true, "XYZ".into())]
        );
        s.feed(b"\x1b[?2026l\x1b[?2026s\x1b[?2026h\x1b[?2026r\x1b[?2026r");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                Hold(false, "123".into()),
                Hold(true, "123".into()),
                Hold(false, "123".into())
            ]
        );
    }

    #[test]
    fn full_reset_releases_hold_then_clears_progress_before_callback() {
        use Event::*;
        let (mut s, events) = capture();
        s.feed(b"\x1b]2;build\x07\x1b]7;file:///tmp\x07\x1b]9;4;1;25\x07ab\x1b[?2026h\x1bc\x1bc");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                Title(b"build".to_vec()),
                Pwd(b"file:///tmp".to_vec()),
                Progress(osc::ProgressState::Set, Some(25)),
                Hold(true, "ab".into()),
                Hold(false, String::new()),
                Progress(osc::ProgressState::Remove, None),
                Reset,
                Progress(osc::ProgressState::Remove, None),
                Reset,
            ]
        );
        assert_eq!(s.handler.take_progress_report(), None);
    }

    #[test]
    fn effects_deliver_notifications_and_bells_without_queueing() {
        use Event::*;
        let (mut s, events) = capture();
        s.feed(b"\x07\x07\x1b]9;Build ");
        assert_eq!(events.try_iter().collect::<Vec<_>>(), [Bell, Bell]);
        s.feed(b"complete\x1b\\\x1b]777;notify;App;Attention\x07");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                Notification(vec![], b"Build complete".to_vec()),
                Notification(b"App".to_vec(), b"Attention".to_vec())
            ]
        );
        assert!(!s.handler.take_bell());
        assert!(s.handler.take_notification().is_none());
        s.handler.take_effects();
        s.feed(b"\x07");
        assert!(s.handler.take_bell());
    }

    #[test]
    fn title_and_pwd_callbacks_observe_byte_limits_and_empty_title() {
        use Event::*;
        let (mut s, events) = capture();
        let title = format!("{}é", "x".repeat(1023));
        let url = format!("{}é", "x".repeat(4095));
        s.handler.window_title(&title);
        s.handler.report_pwd(url.as_bytes());
        s.feed(b"\x1b]2;\x07");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                Title(title.as_bytes()[..1024].to_vec()),
                Pwd(url.as_bytes()[..4096].to_vec()),
                Title(vec![])
            ]
        );
    }

    #[test]
    fn resize_window_requests_preserve_dimensions() {
        use Event::Grid;
        let (mut s, events) = capture();
        s.feed(b"\x1b[8;30;100t\x1b[8;;120t\x1b[8;42t\x1b[8t\x1b[8;1;2;3t\x1b[?8t");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [Grid(30, 100), Grid(0, 120), Grid(42, 0), Grid(0, 0)]
        );
        s.handler.take_effects();
        s.feed(b"\x1b[8;30;100t\x1b[8;;120t");
        assert_eq!((s.handler.terminal.rows, s.handler.terminal.cols), (24, 80));
        // Without effects, the embedder asks for it.
        let (rows, columns) = (30, 120);
        let request = s.handler.take_resize_window();
        assert_eq!(request, Some(ResizeWindow::Grid { rows, columns }));
        assert_eq!(s.handler.take_resize_window(), None);
        assert!(s.handler.take_output().is_empty());
    }

    #[test]
    fn semantic_prompt_effect_observes_applied_state_and_decoded_options() {
        use Event::*;
        use osc::PromptKind::*;
        let (mut s, events) = capture();
        s.feed(b"abc\x1b]133;A\x07\x1b]133;P;k=r\x07\x1b]133;N;k=c\x07\x1b]133;A;k=s\x07");
        s.feed(b"\x1b]133;B\x07\x1b]133;I\x07\x1b]133;C;cmdline_url=%FF\x07\x1b]133;C;cmdline_url=ls%20-la\x07");
        s.feed(b"\x1b]133;C;cmdline='echo hi'\x07\x1b]133;C;cmdline='bad\x07\x1b]133;C\x07");
        s.feed(b"\x1b]133;D;-2;err=boom\x07\x1b]133;D\x07\x1b]133;L\x07\x1b]133;Z\x07");
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                Prompt(Initial, 0),
                Prompt(Right, 0),
                Prompt(Continuation, 0),
                Prompt(Secondary, 0),
                Input,
                Input,
                Output(vec![0xff]),
                Output(b"ls -la".to_vec()),
                Output(b"echo hi".to_vec()),
                Output(vec![]),
                Output(vec![]),
                End(Some(-2), b"boom".to_vec()),
                End(None, vec![])
            ]
        );
        assert!(s.handler.take_command_boundaries().is_empty());
    }

    #[test]
    fn semantic_prompt_marks_update_cursor_and_input_lifetime() {
        use crate::page::SemanticContent::{Input, Output, Prompt};
        let mut s = Stream::new(TerminalHandler::new(
            Terminal::new(Default::default()).unwrap(),
        ));
        let position = |s: &Stream<TerminalHandler>| {
            let cursor = &s.handler.terminal.screen().cursor;
            (cursor.x, cursor.y, cursor.semantic_content)
        };
        s.feed(b"Hello\x1b]133;L\x07");
        assert_eq!(position(&s), (0, 1, Output));
        s.feed(b"Hello\x1b]133;A;redraw=1\x07");
        assert_eq!(position(&s), (0, 2, Prompt));
        assert_eq!(
            s.handler.terminal.flags.shell_redraws_prompt,
            osc::Redraw::True
        );
        s.feed(b"$ \x1b]133;B\x07");
        assert_eq!(position(&s), (2, 2, Input));
        s.feed(b"\x1b]133;C\x07");
        assert_eq!(position(&s), (2, 2, Output));
        s.feed(b"\x1b]133;P\x07");
        assert_eq!(position(&s), (2, 2, Prompt));
        s.feed(b"\x1b]133;N\x07");
        assert_eq!(position(&s), (0, 3, Prompt));
        s.feed(b"\x1b]133;N\x07");
        assert_eq!(position(&s), (0, 3, Prompt));
        s.feed(b"\x1b]133;I\x07");
        assert_eq!(position(&s), (0, 3, Input));
        s.feed(b"\n");
        assert_eq!(position(&s), (0, 4, Output));
    }

    #[test]
    fn disabled_callbacks_keep_terminal_state_without_pending_events() {
        struct Readonly;
        impl Effects for Readonly {}
        let mut handler = TerminalHandler::new(Terminal::new(Default::default()).unwrap());
        handler.set_effects(Box::new(Readonly));
        let mut s = Stream::new(handler);
        s.feed(b"\x07\x1b]2;title\x07\x1b]9;ignored\x07\x1b]133;C\x07\x1b]133;D\x07ok");
        assert_eq!(s.handler.terminal.get_title(), Some(b"title".as_slice()));
        assert_eq!(s.handler.terminal.plain_string(), "ok");
        assert!(!s.handler.take_bell());
        assert!(s.handler.take_notification().is_none());
        assert!(s.handler.take_command_boundaries().is_empty());
    }
}
