//! The embedder's callbacks for replies, bells, titles and other events.
//!
//! Ports `Effects` in `src/terminal/c/terminal.zig` at `vt-1.1.0`.

use super::terminal::Wrapper;
use super::*;
use core::cell::Cell;
use core::ffi::c_void;
use qwertty_term_vt::clipboard::{ClipboardRead, ClipboardWrite, ReadReply, WriteReply};
use qwertty_term_vt::osc::{self, ProgramState, ProgressState, PromptKind, Terminator};
use qwertty_term_vt::stream::{
    Attributes, ColorScheme as EngineScheme, EffectKind, Effects, ResizeWindow, SemanticPrompt,
    SemanticPromptKind as EnginePromptKind, Size, TerminalHandler, UnknownSequence,
};

/// The callbacks that are set. A callback may change them while it runs.
#[derive(Default)]
pub(super) struct Callbacks {
    pub(super) userdata: Cell<Userdata>,
    write_pty: Cell<TerminalWritePtyFn>,
    bell: Cell<TerminalBellFn>,
    color_scheme: Cell<TerminalColorSchemeFn>,
    desktop_notification: Cell<TerminalDesktopNotificationFn>,
    device_attributes: Cell<TerminalDeviceAttributesFn>,
    enquiry: Cell<TerminalEnquiryFn>,
    xtversion: Cell<TerminalXtversionFn>,
    title_changed: Cell<TerminalTitleChangedFn>,
    pwd_changed: Cell<TerminalPwdChangedFn>,
    progress_report: Cell<TerminalProgressReportFn>,
    semantic_prompt: Cell<TerminalSemanticPromptFn>,
    reset: Cell<TerminalResetFn>,
    size: Cell<TerminalSizeFn>,
    render_hold: Cell<TerminalRenderHoldFn>,
    resize_window: Cell<TerminalResizeWindowFn>,
    unknown_sequence: Cell<TerminalUnknownSequenceFn>,
    program_status: Cell<TerminalProgramStatusFn>,
    clipboard_read: Cell<TerminalClipboardReadFn>,
    clipboard_write: Cell<TerminalClipboardWriteFn>,
}

#[derive(Clone, Copy)]
pub(super) struct Userdata(pub(super) *mut c_void);

impl Default for Userdata {
    fn default() -> Self {
        Self(core::ptr::null_mut())
    }
}

impl Callbacks {
    pub(super) fn can_write_pty(&self) -> bool {
        self.write_pty.get().is_some()
    }

    /// Set the callback an option names, or return false if the option is not a callback here.
    ///
    /// # Safety
    ///
    /// `value` must be null or the function type that the option documents.
    pub(super) unsafe fn set(&self, option: TerminalOption::Type, value: *const c_void) -> bool {
        use TerminalOption as O;
        /// # Safety
        ///
        /// As above, with `F` the nullable function type.
        unsafe fn store<F: Copy>(slot: &Cell<F>, value: *const c_void) {
            const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
            // SAFETY: An `Option` of a function pointer is a nullable pointer.
            slot.set(unsafe { core::mem::transmute_copy(&value) });
        }
        // SAFETY: Upheld by the caller.
        unsafe {
            match option {
                O::USERDATA => self.userdata.set(Userdata(value.cast_mut())),
                O::WRITE_PTY => store(&self.write_pty, value),
                O::BELL => store(&self.bell, value),
                O::COLOR_SCHEME => store(&self.color_scheme, value),
                O::DESKTOP_NOTIFICATION => store(&self.desktop_notification, value),
                O::DEVICE_ATTRIBUTES => store(&self.device_attributes, value),
                O::ENQUIRY => store(&self.enquiry, value),
                O::XTVERSION => store(&self.xtversion, value),
                O::TITLE_CHANGED => store(&self.title_changed, value),
                O::PWD_CHANGED => store(&self.pwd_changed, value),
                O::PROGRESS_REPORT => store(&self.progress_report, value),
                O::SEMANTIC_PROMPT => store(&self.semantic_prompt, value),
                O::RESET => store(&self.reset, value),
                O::SIZE => store(&self.size, value),
                O::RENDER_HOLD => store(&self.render_hold, value),
                O::RESIZE_WINDOW => store(&self.resize_window, value),
                O::UNKNOWN_SEQUENCE => store(&self.unknown_sequence, value),
                O::PROGRAM_STATUS => store(&self.program_status, value),
                O::CLIPBOARD_READ => store(&self.clipboard_read, value),
                O::CLIPBOARD_WRITE => store(&self.clipboard_write, value),
                _ => return false,
            }
        }
        true
    }
}

/// Passes the engine's events to the callbacks of the terminal that owns it.
pub(super) struct Bridge(pub(super) *const Wrapper);

// SAFETY: The bridge lives inside the terminal it points to and is only used while that is
// written to, so it moves between threads exactly when the terminal handle does.
unsafe impl Send for Bridge {}

impl Bridge {
    /// Run a callback, if it is set, with the terminal reachable through its handle.
    fn call<F, R>(
        &self,
        ctx: &mut TerminalHandler,
        slot: impl FnOnce(&Callbacks) -> &Cell<Option<F>>,
        run: impl FnOnce(F, Terminal, *mut c_void) -> R,
    ) -> Option<R>
    where
        Option<F>: Copy,
    {
        // SAFETY: The wrapper owns the handler that owns this bridge, and is only ever shared.
        let w = unsafe { &*self.0 };
        let f = slot(&w.callbacks).get()?;
        let userdata = w.callbacks.userdata.get().0;
        Some(w.lend(ctx, || run(f, self.0.cast_mut().cast(), userdata)))
    }

    /// Append the text that a callback returns.
    fn text<F>(
        &self,
        ctx: &mut TerminalHandler,
        out: &mut Vec<u8>,
        slot: impl FnOnce(&Callbacks) -> &Cell<Option<F>>,
        run: impl FnOnce(F, Terminal, *mut c_void) -> String,
    ) where
        Option<F>: Copy,
    {
        self.call(ctx, slot, |f, t, u| {
            let text = run(f, t, u);
            // SAFETY: The callback returns a string that is valid until it is next called.
            out.extend_from_slice(unsafe { text.to_bytes() });
        });
    }
}

// SAFETY, for every call to a callback below: it has the type that its option documents, and its
// arguments live until it returns.
impl Effects for Bridge {
    fn supports(&self, kind: EffectKind) -> bool {
        match kind {
            // The engine only collects these, or tells programs that they are supported, when
            // something handles them.
            // SAFETY: As in `Bridge::call`.
            EffectKind::UnknownSequence => unsafe { &*self.0 }
                .callbacks
                .unknown_sequence
                .get()
                .is_some(),
            // SAFETY: As in `Bridge::call`.
            EffectKind::ProgramStatus => {
                unsafe { &*self.0 }.callbacks.program_status.get().is_some()
            }
            // SAFETY: As in `Bridge::call`.
            EffectKind::ClipboardRead => {
                unsafe { &*self.0 }.callbacks.clipboard_read.get().is_some()
            }
            // SAFETY: As in `Bridge::call`.
            EffectKind::ClipboardWrite => unsafe { &*self.0 }
                .callbacks
                .clipboard_write
                .get()
                .is_some(),
            // SAFETY: As in `Bridge::call`.
            #[cfg(feature = "extra")]
            EffectKind::Drop => unsafe { &*self.0 }.extras.drops.get(),
            // SAFETY: As in `Bridge::call`.
            #[cfg(feature = "extra")]
            EffectKind::Drag => unsafe { &*self.0 }.extras.drags.get(),
            // SAFETY: As in `Bridge::call`.
            #[cfg(feature = "extra")]
            EffectKind::Tmux => unsafe { &*self.0 }.extras.tmux.get(),
            // SAFETY: As in `Bridge::call`.
            #[cfg(feature = "extra")]
            EffectKind::KittyNotification => unsafe { &*self.0 }.extras.notifications.get(),
            #[cfg(not(feature = "extra"))]
            EffectKind::Drop
            | EffectKind::Drag
            | EffectKind::Tmux
            | EffectKind::KittyNotification => false,
            _ => true,
        }
    }

    fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {
        self.call(
            ctx,
            |c| &c.write_pty,
            |f, t, u| unsafe { f(t, u, bytes.as_ptr(), bytes.len()) },
        );
    }

    #[cfg(feature = "extra")]
    fn drop_event(&mut self, _ctx: &mut TerminalHandler, event: &qwertty_term_vt::dnd::DropEvent) {
        // SAFETY: As in `Bridge::call`.
        let events = unsafe { &(*self.0).extras.drop_events };
        events.borrow_mut().push(event.clone());
    }

    #[cfg(feature = "extra")]
    fn drag_event(&mut self, _ctx: &mut TerminalHandler, event: &qwertty_term_vt::dnd::DragEvent) {
        // SAFETY: As in `Bridge::call`.
        let events = unsafe { &(*self.0).extras.drag_events };
        events.borrow_mut().push(event.clone());
    }

    #[cfg(feature = "extra")]
    fn kitty_notification(
        &mut self,
        _ctx: &mut TerminalHandler,
        notification: &qwertty_term_vt::osc::KittyDesktopNotification,
    ) {
        // SAFETY: As in `Bridge::call`.
        let events = unsafe { &(*self.0).extras.notification_events };
        events.borrow_mut().push(notification.clone());
    }

    #[cfg(feature = "extra")]
    fn tmux(
        &mut self,
        _ctx: &mut TerminalHandler,
        notification: &qwertty_term_vt::tmux::Notification,
    ) {
        // SAFETY: As in `Bridge::call`.
        let events = unsafe { &(*self.0).extras.tmux_events };
        events.borrow_mut().push(notification.clone());
    }

    fn clipboard_write(
        &mut self,
        ctx: &mut TerminalHandler,
        write: &ClipboardWrite<'_>,
    ) -> Option<WriteReply> {
        self.call(
            ctx,
            |c| &c.clipboard_write,
            |f, t, u| clipboard::with_write(write, |request| unsafe { f(t, u, request) }),
        )?
    }

    fn clipboard_read(
        &mut self,
        ctx: &mut TerminalHandler,
        read: &ClipboardRead<'_>,
        reply: &mut dyn FnMut(ReadReply<'_>),
    ) {
        self.call(
            ctx,
            |c| &c.clipboard_read,
            |f, t, u| clipboard::with_read(read, reply, |request| unsafe { f(t, u, request) }),
        );
    }

    fn bell(&mut self, ctx: &mut TerminalHandler) {
        self.call(ctx, |c| &c.bell, |f, t, u| unsafe { f(t, u) });
    }

    fn desktop_notification(&mut self, ctx: &mut TerminalHandler, title: &[u8], body: &[u8]) {
        let notification = TerminalDesktopNotification {
            title: title.into(),
            body: body.into(),
        };
        self.call(
            ctx,
            |c| &c.desktop_notification,
            |f, t, u| unsafe { f(t, u, &notification) },
        );
    }

    fn color_scheme(&mut self, ctx: &mut TerminalHandler) -> Option<EngineScheme> {
        let mut scheme = ColorScheme::LIGHT;
        let answered = self.call(
            ctx,
            |c| &c.color_scheme,
            |f, t, u| unsafe { f(t, u, &mut scheme) },
        )?;
        match scheme {
            ColorScheme::LIGHT if answered => Some(EngineScheme::Light),
            ColorScheme::DARK if answered => Some(EngineScheme::Dark),
            _ => None,
        }
    }

    fn device_attributes(&mut self, ctx: &mut TerminalHandler) -> Option<Attributes> {
        let mut attributes = DeviceAttributes::default();
        let answered = self.call(
            ctx,
            |c| &c.device_attributes,
            |f, t, u| unsafe { f(t, u, &mut attributes) },
        )?;
        // Without an answer the engine reports its default attributes.
        let primary = &attributes.primary;
        let count = primary.num_features.min(primary.features.len());
        answered.then(|| Attributes {
            conformance_level: primary.conformance_level,
            features: primary.features[..count].to_vec(),
            device_type: attributes.secondary.device_type,
            firmware_version: attributes.secondary.firmware_version,
            rom_cartridge: attributes.secondary.rom_cartridge,
            unit_id: attributes.tertiary.unit_id,
        })
    }

    fn enquiry(&mut self, ctx: &mut TerminalHandler, out: &mut Vec<u8>) {
        self.text(ctx, out, |c| &c.enquiry, |f, t, u| unsafe { f(t, u) });
    }

    fn xtversion(&mut self, ctx: &mut TerminalHandler, out: &mut Vec<u8>) {
        self.text(ctx, out, |c| &c.xtversion, |f, t, u| unsafe { f(t, u) });
    }

    fn size(&mut self, ctx: &mut TerminalHandler) -> Option<Size> {
        let mut size = SizeReportSize::default();
        let answered = self.call(ctx, |c| &c.size, |f, t, u| unsafe { f(t, u, &mut size) })?;
        answered.then_some(Size {
            rows: size.rows,
            columns: size.columns,
            cell_width: size.cell_width,
            cell_height: size.cell_height,
        })
    }

    fn title_changed(&mut self, ctx: &mut TerminalHandler) {
        self.call(ctx, |c| &c.title_changed, |f, t, u| unsafe { f(t, u) });
    }

    fn pwd_changed(&mut self, ctx: &mut TerminalHandler) {
        self.call(ctx, |c| &c.pwd_changed, |f, t, u| unsafe { f(t, u) });
    }

    fn progress_report(&mut self, ctx: &mut TerminalHandler, report: osc::ProgressReport) {
        let report = TerminalProgressReport {
            state: match report.state {
                ProgressState::Remove => TerminalProgressState::REMOVE,
                ProgressState::Set => TerminalProgressState::SET,
                ProgressState::Error => TerminalProgressState::ERROR,
                ProgressState::Indeterminate => TerminalProgressState::INDETERMINATE,
                ProgressState::Pause => TerminalProgressState::PAUSE,
            },
            // A percentage, so it always fits.
            progress: report
                .progress
                .map_or(-1, |p| i8::try_from(p).unwrap_or(i8::MAX)),
        };
        self.call(
            ctx,
            |c| &c.progress_report,
            |f, t, u| unsafe { f(t, u, &report) },
        );
    }

    fn program_status(&mut self, ctx: &mut TerminalHandler, report: &osc::ProgramStatusReport) {
        let (title, message) = (
            report.title().unwrap_or_default(),
            report.msg().unwrap_or_default(),
        );
        let text = |text: Option<&str>| String::from(text.unwrap_or_default().as_bytes());
        let report = TerminalProgramStatus {
            state: match report.state {
                ProgramState::Idle => ProgramStatusState::IDLE,
                ProgramState::Working => ProgramStatusState::WORKING,
                ProgramState::Done => ProgramStatusState::DONE,
                ProgramState::Blocked => ProgramStatusState::BLOCKED,
                ProgramState::Error => ProgramStatusState::ERROR,
                ProgramState::Clear => ProgramStatusState::CLEAR,
            },
            kind: match report.kind() {
                None => ProgramStatusKind::NONE,
                Some(osc::ProgramStatusKind::Permission) => ProgramStatusKind::PERMISSION,
                Some(osc::ProgramStatusKind::Question) => ProgramStatusKind::QUESTION,
                Some(osc::ProgramStatusKind::Auth) => ProgramStatusKind::AUTH,
            },
            // A percentage, so it always fits.
            progress: report
                .progress()
                .map_or(-1, |p| i8::try_from(p).unwrap_or(i8::MAX)),
            id: text(report.id()),
            app: text(report.app()),
            title: text(Some(&title)),
            message: text(Some(&message)),
        };
        self.call(
            ctx,
            |c| &c.program_status,
            |f, t, u| unsafe { f(t, u, &report) },
        );
    }

    fn semantic_prompt(&mut self, ctx: &mut TerminalHandler, event: &SemanticPrompt<'_>) {
        let event = TerminalSemanticPrompt {
            kind: match event.kind {
                EnginePromptKind::PromptStart => SemanticPromptKind::PROMPT_START,
                EnginePromptKind::InputStart => SemanticPromptKind::INPUT_START,
                EnginePromptKind::OutputStart => SemanticPromptKind::OUTPUT_START,
                EnginePromptKind::CommandEnd => SemanticPromptKind::COMMAND_END,
            },
            prompt_kind: match event.prompt_kind {
                PromptKind::Initial => SemanticPromptPromptKind::PRIMARY,
                PromptKind::Right => SemanticPromptPromptKind::RIGHT,
                PromptKind::Continuation => SemanticPromptPromptKind::CONTINUATION,
                PromptKind::Secondary => SemanticPromptPromptKind::SECONDARY,
            },
            has_exit_code: event.exit_code.is_some(),
            exit_code: event.exit_code.unwrap_or(0),
            command: event.command.into(),
            error: event.err.into(),
        };
        self.call(
            ctx,
            |c| &c.semantic_prompt,
            |f, t, u| unsafe { f(t, u, &event) },
        );
    }

    fn reset(&mut self, ctx: &mut TerminalHandler) {
        self.call(ctx, |c| &c.reset, |f, t, u| unsafe { f(t, u) });
    }

    fn resize_window(&mut self, ctx: &mut TerminalHandler, request: ResizeWindow) {
        let ResizeWindow::Grid { rows, columns } = request;
        let mut value = TerminalResizeWindowValue { _padding: [0; 2] };
        value.grid = TerminalResizeWindowGrid { rows, columns };
        let request = TerminalResizeWindow {
            tag: TerminalResizeWindowTag::GRID,
            value,
        };
        self.call(
            ctx,
            |c| &c.resize_window,
            |f, t, u| unsafe { f(t, u, &request) },
        );
    }

    fn render_hold(&mut self, ctx: &mut TerminalHandler, held: bool) {
        self.call(ctx, |c| &c.render_hold, |f, t, u| unsafe { f(t, u, held) });
    }

    fn unknown_sequence(&mut self, ctx: &mut TerminalHandler, sequence: &UnknownSequence<'_>) {
        let mut value = TerminalUnknownSequenceValue { _padding: [0; 16] };
        let tag = match *sequence {
            UnknownSequence::Apc { content, truncated } => {
                value.apc = TerminalUnknownStringSequence {
                    truncated,
                    content: content.into(),
                };
                TerminalUnknownSequenceTag::APC
            }
            UnknownSequence::Osc {
                content,
                truncated,
                terminator,
            } => {
                value.osc = TerminalUnknownOscSequence {
                    truncated,
                    content: content.into(),
                    terminator: match terminator {
                        Terminator::St => OscTerminator::ST,
                        Terminator::Bel => OscTerminator::BEL,
                    },
                };
                TerminalUnknownSequenceTag::OSC
            }
        };
        let sequence = TerminalUnknownSequence { tag, value };
        self.call(
            ctx,
            |c| &c.unknown_sequence,
            |f, t, u| unsafe { f(t, u, &sequence) },
        );
    }
}
