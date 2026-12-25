use super::*;

struct Host {
    size: Option<Size>,
    version: &'static [u8],
    enquiry: &'static [u8],
}

impl Effects for Host {
    fn supports(&self, kind: EffectKind) -> bool {
        matches!(
            kind,
            EffectKind::WritePty
                | EffectKind::Size
                | EffectKind::Xtversion
                | EffectKind::Enquiry
                | EffectKind::ColorScheme
        )
    }

    fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {
        ctx.output.extend_from_slice(bytes);
    }

    fn size(&mut self, _: &mut TerminalHandler) -> Option<Size> {
        self.size
    }

    fn enquiry(&mut self, _: &mut TerminalHandler, out: &mut Vec<u8>) {
        out.extend_from_slice(self.enquiry);
    }

    fn xtversion(&mut self, _: &mut TerminalHandler, out: &mut Vec<u8>) {
        out.extend_from_slice(self.version);
    }

    fn color_scheme(&mut self, _: &mut TerminalHandler) -> Option<ColorScheme> {
        Some(ColorScheme::Light)
    }
}

#[test]
fn size_effect_and_mode_2048() {
    let mut s = term(80, 24);
    s.feed(b"\x1b[19t\x1b[?2048h");
    assert!(s.handler.take_output().is_empty());
    s.handler.set_effects(Box::new(Host {
        size: Some(Size {
            rows: 25,
            columns: 90,
            cell_width: 9,
            cell_height: 16,
        }),
        enquiry: b"ok",
        version: b"v1",
    }));
    s.feed(b"\x1b[14t\x1b[16t\x1b[18t\x1b[19t\x1b[19;2t\x1b[?2048h\x1b[?2048l");
    assert_eq!(
        s.handler.take_output(),
        b"\x1b[4;400;810t\x1b[6;16;9t\x1b[8;25;90t\x1b[9;25;90t\x1b[48;25;90;400;810t"
    );
    s.feed(b"\x05\x1b[>q\x1b[?996n\x1b[c");
    // The host has no answer for `CSI c`, so it gets the reply that it gets without callbacks.
    assert_eq!(
        s.handler.take_output(),
        b"ok\x1bP>|v1\x1b\\\x1b[?997;2n\x1b[?62;22c"
    );
}

#[test]
fn empty_effect_replies_and_max_geometry() {
    let mut s = term(80, 24);
    s.handler.set_effects(Box::new(Host {
        size: None,
        version: b"",
        enquiry: b"",
    }));
    s.feed(b"\x05\x1b[>q\x1b[19t\x1b[?2048h");
    assert_eq!(s.handler.take_output(), b"\x1bP>|libghostty\x1b\\");
    s.handler.set_effects(Box::new(Host {
        size: Some(Size {
            rows: u16::MAX,
            columns: u16::MAX,
            cell_width: u32::MAX,
            cell_height: u32::MAX,
        }),
        version: &[b'a'; 282],
        enquiry: &[b'b'; 256],
    }));
    s.feed(b"\x05\x1b[>q\x1b[?2048h");
    assert_eq!(
        s.handler.take_output(),
        b"\x1b[48;65535;65535;281470681677825;281470681677825t"
    );
}

#[test]
fn semantic_failure_survives_reset() {
    let mut s = term(10, 2);
    assert!(!s.handler.semantic_failure);
    // Rust has no failing allocator fixture. Start after a failed action.
    s.handler.semantic_failure = true;
    s.feed(b"\x1b]8;;https://example.org\x07text\x1bcOK");
    assert!(s.handler.semantic_failure);
    assert_eq!(s.handler.terminal.plain_string(), "OK");
    assert!(!TerminalHandler::new(s.handler.terminal).semantic_failure);
}

#[test]
fn disable_modify_keys_dispatches_numeric_except() {
    #[derive(Default)]
    struct Keys(Option<ModifyKeyFormat>);
    impl Handler for Keys {
        fn modify_key_format(&mut self, format: ModifyKeyFormat) {
            self.0 = Some(format);
        }
    }
    let mut s = Stream::new(Keys::default());
    s.feed(b"\x1b[>n");
    assert_eq!(s.handler.0, Some(ModifyKeyFormat::OtherKeysNumericExcept));
}

#[test]
fn visibility_reports() {
    let mut s = term(10, 4);
    s.feed(b"\x1b[?2033$p\x1b[?998n");
    assert_eq!(s.handler.take_output(), b"\x1b[?2033;2$y\x1b[?999;1n");
    assert!(!s.handler.terminal.modes.get(Mode::ReportVisibility));
    s.handler.terminal.flags.visible = false;
    s.feed(b"\x1b[?2033h\x1b[?2033h\x1b[?2033l\x1bc\x1b[?998n");
    assert_eq!(
        s.handler.take_output(),
        b"\x1b[?999;2n\x1b[?999;2n\x1b[?999;2n"
    );
}

#[test]
fn resize_releases_hold_before_reporting_geometry() {
    use crate::terminal::{CellSize, TerminalResize};
    struct ResizeHost;
    impl Effects for ResizeHost {
        fn supports(&self, kind: EffectKind) -> bool {
            matches!(kind, EffectKind::WritePty | EffectKind::RenderHold)
        }
        fn render_hold(&mut self, ctx: &mut TerminalHandler, held: bool) {
            assert_eq!(ctx.terminal.modes.get(Mode::SynchronizedOutput), held);
            ctx.output.push(u8::from(held));
        }
        fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {
            ctx.output.extend_from_slice(bytes);
        }
    }
    let mut s = term(10, 4);
    s.handler.set_effects(Box::new(ResizeHost));
    s.feed(b"\x1b[?2048h\x1b[?2026h");
    let size = TerminalResize {
        cols: 10,
        rows: 4,
        cell_size_px: Some(CellSize {
            width: 8,
            height: 16,
        }),
    };
    assert!(
        s.handler
            .resize(TerminalResize { cols: 0, ..size })
            .is_err()
    );
    assert!(s.handler.terminal.modes.get(Mode::SynchronizedOutput));
    assert_eq!(s.handler.take_output(), [1]);
    s.handler.resize(size).unwrap();
    assert_eq!(s.handler.take_output(), b"\0\x1b[48;4;10;64;80t");
    s.handler
        .resize(TerminalResize {
            cols: 12,
            cell_size_px: None,
            ..size
        })
        .unwrap();
    assert_eq!(s.handler.terminal.cols, 12);
    assert!(s.handler.take_output().is_empty());
    s.feed(b"\x1b[?2048l");
    s.handler.resize(size).unwrap();
    assert!(s.handler.take_output().is_empty());
}

#[test]
fn empty_mouse_shape_restores_text_pointer() {
    use crate::terminal::MouseShape;
    for end in ["\x07", "\x1b\\"] {
        let mut s = term(10, 10);
        s.feed(b"\x1b]22;pointer\x07");
        assert_eq!(s.handler.terminal.mouse_shape, MouseShape::Pointer);
        s.feed(format!("\x1b]22;{end}").as_bytes());
        assert_eq!(s.handler.terminal.mouse_shape, MouseShape::Text);
    }
}

struct ReportHost;
impl Effects for ReportHost {
    fn supports(&self, kind: EffectKind) -> bool {
        matches!(
            kind,
            EffectKind::ProgramStatus | EffectKind::WritePty | EffectKind::UnknownSequence
        )
    }
    fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {
        ctx.output.extend_from_slice(bytes);
    }
    fn unknown_sequence(&mut self, ctx: &mut TerminalHandler, event: &UnknownSequence<'_>) {
        match event {
            UnknownSequence::Apc { content, truncated } => {
                assert!(*truncated);
                ctx.output.extend_from_slice(content);
            }
            UnknownSequence::Osc {
                content,
                truncated,
                terminator,
            } => {
                assert!(!truncated);
                ctx.output.extend_from_slice(content);
                ctx.output.extend_from_slice(terminator.as_bytes());
            }
        }
    }
    fn program_status(&mut self, ctx: &mut TerminalHandler, report: &osc::ProgramStatusReport) {
        if report.state == osc::ProgramState::Clear {
            assert_eq!(report.id(), None);
            ctx.output.extend_from_slice(b"clear");
        } else {
            assert_eq!(report.state, osc::ProgramState::Working);
            ctx.output.push(report.progress().unwrap());
        }
    }
}

#[test]
fn unknown_sequences_respect_independent_capture_limits() {
    let mut s = term(10, 4);
    s.handler.set_effects(Box::new(ReportHost));
    s.set_unknown_limits(0, 8);
    s.feed(b"\x1b]999;abcdef\x07\x1b_abcd;payload\x1b\\\x1b_Xpayload\x18");
    assert_eq!(s.handler.take_output(), b"abcd;pay");
    s.set_unknown_limits(24, 0);
    s.feed(b"\x1b]7400;status=busy\x1b\\\x1b]7400;?\x07\x1b]74");
    s.feed(b"00;a");
    s.feed(b"b\x07");
    for &b in b"\x1b]7400;cd\x1b\\" {
        s.next(b);
    }
    s.feed(b"\x1b]7400;x\x18\x1b]7400;x\x1a\x1b]2;title\x07");
    s.set_unknown_limits(0, 0);
    s.feed(b"\x1b]7400;x\x07");
    assert_eq!(
        s.handler.take_output(),
        b"7400;status=busy\x1b\\7400;?\x077400;ab\x077400;cd\x1b\\"
    );
}

#[test]
fn program_status_requires_callback_and_preserves_query_terminator() {
    let mut s = term(10, 4);
    s.feed(b"\x1b]7501;?\x07");
    assert!(s.handler.take_output().is_empty());
    s.handler.set_effects(Box::new(ReportHost));
    s.feed(b"\x1b]7501;state=working:progress=42\x07");
    assert_eq!(s.handler.take_output(), [42]);
    for end in ["\x07", "\x1b\\"] {
        s.feed(format!("\x1b]7501;?{end}").as_bytes());
        assert_eq!(
            s.handler.take_output(),
            format!("\x1b]7501;{}{end}", osc::program_status::QUERY_REPLY).as_bytes()
        );
    }
    // A full reset clears every record.
    s.feed(b"\x1bc");
    assert_eq!(s.handler.take_output(), b"clear");
}

struct NotificationHost;
impl Effects for NotificationHost {
    fn supports(&self, kind: EffectKind) -> bool {
        matches!(kind, EffectKind::KittyNotification | EffectKind::WritePty)
    }
    fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {
        ctx.output.extend_from_slice(b"reply:");
        ctx.output.extend_from_slice(bytes);
    }
    fn kitty_notification(
        &mut self,
        ctx: &mut TerminalHandler,
        notification: &osc::KittyDesktopNotification,
    ) {
        ctx.output.extend_from_slice(&notification.metadata);
        ctx.output.push(b'|');
        ctx.output
            .extend_from_slice(notification.payload.as_bytes());
        ctx.output
            .extend_from_slice(notification.terminator.as_str().as_bytes());
    }
}

#[test]
fn kitty_notifications_reach_only_a_registered_callback() {
    let input =
        b"\x1b]99;i=1:d=0;Hello\x07\x1b]99;x=\xff:p=body;w\xc3\xb6rld\x1b\\\x1b]99;i=1:p=?;\x1b\\";
    let mut s = term(10, 4);
    s.feed(input);
    assert!(s.handler.take_output().is_empty());
    assert!(s.handler.take_notification().is_none());
    // A host with other callbacks only is not told, and nothing is sent.
    s.handler.set_effects(Box::new(ReportHost));
    s.feed(input);
    assert!(s.handler.take_output().is_empty());
    // Every sequence arrives as it was sent, a query too, without a reply.
    s.handler.set_effects(Box::new(NotificationHost));
    s.feed(input);
    assert_eq!(
        s.handler.take_output(),
        b"i=1:d=0|Hello\x07x=\xff:p=body|w\xc3\xb6rld\x1b\\i=1:p=?|\x1b\\"
    );
}

#[test]
fn titles_that_are_not_utf8_are_ignored() {
    let mut s = term(10, 4);
    s.feed(b"\x1b]2;kept\x07\x1b]2;a\xffb\x07");
    assert_eq!(s.handler.terminal.title, b"kept");
}

#[test]
fn resize_geometry_does_not_install_size_callback() {
    use crate::terminal::{CellSize, TerminalResize};
    let mut s = term(10, 4);
    let value = TerminalResize {
        cols: 12,
        rows: 9,
        cell_size_px: Some(CellSize {
            width: 10,
            height: 20,
        }),
    };
    s.handler.resize(value).unwrap();
    s.feed(b"\x1b[?2048h\x1b[14t");
    assert!(s.handler.take_output().is_empty());
    s.handler.resize(value).unwrap();
    assert_eq!(s.handler.take_output(), b"\x1b[48;9;12;180;120t");
}

struct TmuxHost;
impl Effects for TmuxHost {
    fn supports(&self, kind: EffectKind) -> bool {
        kind == EffectKind::Tmux
    }
    fn tmux(&mut self, ctx: &mut TerminalHandler, notification: &crate::tmux::Notification) {
        ctx.output
            .extend_from_slice(format!("{notification:?};").as_bytes());
    }
}

#[test]
fn tmux_notifications_reach_only_a_registered_callback() {
    let input = b"\x1bP1000p%output %1 hi\n\x1b\\";
    let mut s = term(10, 4);
    s.handler.set_effects(Box::new(ReportHost));
    s.feed(input);
    assert!(s.handler.take_output().is_empty());
    assert!(s.handler.take_tmux_notifications().is_empty());
    s.handler.set_effects(Box::new(TmuxHost));
    s.feed(input);
    assert_eq!(
        s.handler.take_output(),
        b"Enter;Output { pane_id: 1, data: [104, 105] };Exit;"
    );
    assert!(s.handler.take_tmux_notifications().is_empty());
}
