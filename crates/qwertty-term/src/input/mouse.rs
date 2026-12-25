//! Mouse-event → PTY-byte encoding glue over `qwertty_term_input::mouse_encode`.
//!
//! The AppKit view reports pointer events in view-space points; this maps them
//! to the freestanding [`mouse_encode::Event`] (surface-space pixels + button +
//! action + mods) and encodes them against the terminal's live mouse-tracking
//! mode/format. Selection is deferred for R5, but mouse *reporting* (so
//! full-screen apps like vim/htop receive clicks and scroll) is wired.
//!
//! Pure and AppKit-free so the coordinate + event mapping is unit-testable; the
//! view supplies the raw fields.

use qwertty_term_input::key_mods::Mods;
use qwertty_term_input::mouse::{Action, Button};
use qwertty_term_input::mouse_encode::{self, Event, MouseEvent, MouseFormat, Options, Pos, Size};

/// The button with this number in AppKit. The third and fourth buttons are back and forward on most
/// mice (upstream `Ghostty.Input.swift:480`).
pub fn button_from_appkit(number: isize) -> Button {
    match number {
        0 => Button::Left,
        1 => Button::Right,
        2 => Button::Middle,
        3 => Button::Eight,
        4 => Button::Nine,
        5 => Button::Six,
        6 => Button::Seven,
        7 => Button::Four,
        8 => Button::Five,
        9 => Button::Ten,
        10 => Button::Eleven,
        _ => Button::Unknown,
    }
}

/// The mouse buttons that are down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeldButtons(u16);

impl HeldButtons {
    /// Follow a mouse event. A movement without a button means that none is down, whatever
    /// happened to its release: an alert, for example, can swallow it.
    pub fn update(&mut self, action: Action, button: Option<Button>) {
        match (action, button) {
            (Action::Press, Some(button)) => self.0 |= Self::bit(button),
            (Action::Release, Some(button)) => self.0 &= !Self::bit(button),
            (Action::Motion, None) => self.0 = 0,
            _ => {}
        }
    }

    pub fn contains(self, button: Button) -> bool {
        self.0 & Self::bit(button) != 0
    }

    pub fn any(self) -> bool {
        self.0 != 0
    }

    /// The button that a movement is reported with (upstream `cursorPosCallback`).
    pub fn first(self) -> Option<Button> {
        use Button::*;
        let buttons = [
            Unknown, Left, Right, Middle, Four, Five, Six, Seven, Eight, Nine, Ten, Eleven,
        ];
        buttons.into_iter().find(|&button| self.contains(button))
    }

    fn bit(button: Button) -> u16 {
        1 << button as u16
    }
}

/// The geometry + live mouse modes needed to encode one event.
#[derive(Debug, Clone, Copy)]
pub struct MouseContext {
    pub event_mode: MouseEvent,
    pub format: MouseFormat,
    pub screen_width: f64,
    pub screen_height: f64,
    pub cell_width: f64,
    pub cell_height: f64,
    /// Whether any button is currently held (drives out-of-viewport motion).
    pub any_button_pressed: bool,
}

/// Encode a mouse event to PTY bytes, or empty if reporting is off / the event
/// shouldn't be reported. `last_cell` is per-surface motion-dedup state the
/// caller owns across calls.
pub fn encode(
    action: Action,
    button: Option<Button>,
    mods: Mods,
    x: f32,
    y: f32,
    ctx: &MouseContext,
    last_cell: &mut Option<(i64, i64)>,
) -> Vec<u8> {
    if ctx.event_mode == MouseEvent::None {
        return Vec::new();
    }
    let event = Event {
        action,
        button,
        mods,
        pos: Pos { x, y },
    };
    let opts = Options {
        event: ctx.event_mode,
        format: ctx.format,
        size: Size {
            screen_width: ctx.screen_width,
            screen_height: ctx.screen_height,
            cell_width: ctx.cell_width,
            cell_height: ctx.cell_height,
            padding: Default::default(),
        },
        any_button_pressed: ctx.any_button_pressed,
    };
    mouse_encode::encode(event, &opts, last_cell)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(mode: MouseEvent) -> MouseContext {
        MouseContext {
            event_mode: mode,
            format: MouseFormat::Sgr,
            screen_width: 800.0,
            screen_height: 480.0,
            cell_width: 8.0,
            cell_height: 16.0,
            any_button_pressed: true,
        }
    }

    #[test]
    fn held_buttons_follow_the_mouse() {
        let mut held = HeldButtons::default();
        held.update(Action::Press, Some(Button::Middle));
        held.update(Action::Press, Some(Button::Right));
        held.update(Action::Motion, Some(Button::Right));
        assert_eq!(held.first(), Some(Button::Right));
        held.update(Action::Release, Some(Button::Right));
        assert_eq!(held.first(), Some(Button::Middle));
        held.update(Action::Motion, None);
        assert!(!held.any());
    }

    #[test]
    fn reporting_off_produces_nothing() {
        let mut last = None;
        let bytes = encode(
            Action::Press,
            Some(Button::Left),
            Mods::default(),
            10.0,
            20.0,
            &ctx(MouseEvent::None),
            &mut last,
        );
        assert!(bytes.is_empty());
    }

    #[test]
    fn sgr_left_press_reports_button_zero() {
        let mut last = None;
        let bytes = encode(
            Action::Press,
            Some(Button::Left),
            Mods::default(),
            0.0,
            0.0,
            &ctx(MouseEvent::Normal),
            &mut last,
        );
        // SGR press: ESC [ < 0 ; col ; row M  (cell 1;1 at pixel 0,0).
        assert_eq!(bytes, b"\x1b[<0;1;1M");
    }
}
