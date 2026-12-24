//! Turns pointer events into selections: press, drag, release, autoscroll and deep press.
//!
//! Port of `SelectionGesture.zig` at `vt-1.1.0`.
//!
//! A [`SelectionGesture`] follows one pointer. It never changes the terminal's selection. Each call
//! returns the selection to apply, usually with [`Screen::select`]. The only thing it changes is the
//! viewport, in [`SelectionGesture::autoscroll_tick`].
//!
//! Presses that repeat quickly in one place count up to three. [`Press::behaviors`] says what each
//! count selects, and a drag keeps the behavior of its press.
//!
//! The press is remembered as a tracked pin on the screen that was active, so output and scrolling
//! can move the row. If that screen is no longer active, or was removed and recreated, the gesture
//! stops producing selections. Selections are computed from the contents at the time of each call.
//!
//! [`SelectionGesture::release`] keeps the click count, so that the next press can be a double click.
//! Call [`SelectionGesture::reset`] when a gesture is abandoned instead, such as when a program turns
//! on mouse reporting, and once more before dropping it, to release the pin.

use std::time::Duration;

use super::selection::{Selection, pin_max_x};
use super::{Screen, SelectLine};
use crate::pagelist::Pin;
use crate::point::{Coordinate, Point, Tag};
use crate::terminal::{ScreenKey, ScreenSet, ScrollViewport, Terminal};

/// Which way a drag past the edge should scroll the viewport.
///
/// While this is not `None`, call [`SelectionGesture::autoscroll_tick`] on a timer. About every
/// 15 milliseconds works well.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Autoscroll {
    #[default]
    None,
    Up,
    Down,
}

/// What a click selects, and what a drag after it extends by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Behavior {
    /// The press selects nothing, which clears the selection. Drags select cells.
    #[default]
    Cell,
    Word,
    Line,
    /// The output of one command, found with shell integration.
    Output,
}

/// Cells, then words, then lines, for one, two and three clicks.
pub const DEFAULT_BEHAVIORS: [Behavior; 3] = [Behavior::Cell, Behavior::Word, Behavior::Line];

/// How close to the top or bottom edge, in pixels, a drag starts to scroll. One pixel lets a drag
/// scroll when the window fills the display.
const AUTOSCROLL_BUFFER: f64 = 1.0;

/// The pointer button was pressed.
#[derive(Debug, Clone, Copy)]
pub struct Press<'a> {
    /// The time since any fixed moment, from a monotonic clock. Without it every press is a single
    /// click.
    pub time: Option<Duration>,
    /// The cell under the pointer, on the active screen.
    pub pin: Pin,
    /// The position in pixels from the top left of the surface.
    pub xpos: f64,
    pub ypos: f64,
    /// How far from the first click a repeat may be, in pixels. The cell width is a good value.
    pub max_distance: f64,
    /// How long after the previous click a repeat may be.
    pub repeat_interval: Duration,
    /// The codepoints that end a word.
    pub word_boundary_codepoints: &'a [u32],
    /// What one, two and three clicks select.
    pub behaviors: [Behavior; 3],
}

/// The pointer moved while the button was down.
#[derive(Debug, Clone, Copy)]
pub struct Drag<'a> {
    /// The cell under the pointer, on the active screen.
    pub pin: Pin,
    /// The position in pixels from the top left of the surface.
    pub xpos: f64,
    pub ypos: f64,
    /// Whether to select a rectangle.
    pub rectangle: bool,
    /// The codepoints that end a word.
    pub word_boundary_codepoints: &'a [u32],
    pub geometry: Geometry,
}

/// The size of the displayed grid, in pixels except for the columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub columns: u32,
    pub cell_width: u32,
    /// The space to the left of the grid.
    pub padding_left: u32,
    /// The height of the whole surface.
    pub screen_height: u32,
}

/// The autoscroll timer fired.
#[derive(Debug, Clone, Copy)]
pub struct AutoscrollTick<'a> {
    /// The viewport cell under the pointer. It is looked up after scrolling, so the selection
    /// reaches the row that just came into view.
    pub viewport: Coordinate,
    /// The position in pixels from the top left of the surface.
    pub xpos: f64,
    pub ypos: f64,
    /// Whether to select a rectangle.
    pub rectangle: bool,
    /// The codepoints that end a word.
    pub word_boundary_codepoints: &'a [u32],
    pub geometry: Geometry,
}

/// The state of one pointer's selection gesture. See the [module documentation](self).
#[derive(Debug, Default)]
pub struct SelectionGesture {
    click: Option<Click>,
    count: u8,
    time: Option<Duration>,
    behavior: Behavior,
    xpos: f64,
    ypos: f64,
    dragged: bool,
    autoscroll: Autoscroll,
}

/// The tracked pin of the first press, and the screen that owns it.
#[derive(Debug, Clone, Copy)]
struct Click {
    pin: *mut Pin,
    screen: ScreenKey,
    generation: usize,
    /// The page list that tracks the pin. Screens of two terminals can share a key and a generation.
    list: u64,
}

impl Click {
    /// Whether the screen that owns the pin still exists.
    fn alive(self, screens: &ScreenSet) -> bool {
        screens.generation(self.screen) == self.generation
            && screens
                .get(self.screen)
                .is_some_and(|screen| screen.pages.id() == self.list)
    }
}

impl SelectionGesture {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many clicks the current sequence has, from 0 to 3.
    pub fn click_count(&self) -> u8 {
        self.count
    }

    /// Whether the pointer has left the pressed cell or selected something since the last press.
    /// After a release, this tells a drag from a click on, say, a link.
    pub fn dragged(&self) -> bool {
        self.dragged
    }

    /// Which way the last drag asked to scroll.
    pub fn autoscroll(&self) -> Autoscroll {
        self.autoscroll
    }

    /// The behavior of the last press.
    pub fn behavior(&self) -> Behavior {
        self.behavior
    }

    /// Where the gesture started, if its screen is still the active one. Port of
    /// `validatedLeftClickPin`.
    pub fn anchor(&self, screens: &ScreenSet) -> Option<Pin> {
        let click = self
            .click
            .filter(|c| c.screen == screens.active_key() && c.alive(screens))?;
        // SAFETY: The page list that tracks the pin is alive, and only `untrack` releases it.
        Some(unsafe { *click.pin })
    }

    /// Forget the gesture and the click count, and release the pin.
    pub fn reset(&mut self, t: &mut Terminal) {
        self.count = 0;
        self.time = None;
        self.behavior = Behavior::Cell;
        self.dragged = false;
        self.autoscroll = Autoscroll::None;
        self.untrack(t);
    }

    /// Record a press and return what it selects. `None` means to clear the selection.
    ///
    /// A press whose pin is not on the active screen ends the gesture and selects nothing.
    pub fn press(&mut self, t: &mut Terminal, p: Press<'_>) -> Option<Selection> {
        let Some(pin) = t.screen().pages.find_pin(p.pin) else {
            self.reset(t);
            return None;
        };
        let p = Press { pin, ..p };
        if self.count == 0 || !self.press_repeat(t, &p) {
            self.press_initial(t, &p);
        }
        let screen = t.screen();
        match self.behavior {
            Behavior::Cell => None,
            Behavior::Word => screen.select_word(p.pin, p.word_boundary_codepoints),
            Behavior::Line => select_whole_line(screen, p.pin),
            Behavior::Output => screen.select_output(p.pin),
        }
    }

    /// Record a move with the button down, and return the selection so far.
    ///
    /// `None` means that there is no gesture, that its screen is not active, or that the pointer has
    /// not covered enough of a cell to select it. It is also the answer to a pin that is not on the
    /// active screen, which leaves the gesture as it was.
    pub fn drag(&mut self, t: &Terminal, d: Drag<'_>) -> Option<Selection> {
        if self.count == 0 {
            debug_assert_eq!(self.autoscroll, Autoscroll::None);
            return None;
        }
        let click = self.anchor(&t.screens)?;
        let pin = t.screen().pages.find_pin(d.pin)?;
        let d = Drag { pin, ..d };
        if !d.pin.eql(click) {
            self.dragged = true;
        }

        self.autoscroll = if d.ypos <= AUTOSCROLL_BUFFER {
            Autoscroll::Up
        } else if d.ypos > f64::from(d.geometry.screen_height) - AUTOSCROLL_BUFFER {
            Autoscroll::Down
        } else {
            Autoscroll::None
        };

        let screen = t.screen();
        match self.behavior {
            Behavior::Cell => {
                let selection = drag_cells(
                    click,
                    d.pin,
                    pixel(self.xpos),
                    pixel(d.xpos),
                    d.rectangle,
                    d.geometry,
                );
                // Covering enough of a single cell selects it, which is no longer a click.
                self.dragged |= selection.is_some();
                selection
            }
            Behavior::Word => drag_words(screen, click, d.pin, d.word_boundary_codepoints),
            Behavior::Line => drag_lines(screen, click, d.pin),
            Behavior::Output => drag_output(screen, click, d.pin),
        }
    }

    /// Scroll the viewport one row the way the last drag asked, and continue the drag there.
    ///
    /// If the gesture's screen is no longer active, this resets the gesture. Stop the timer when
    /// [`SelectionGesture::autoscroll`] is `None`, and keep the terminal's selection as it is.
    pub fn autoscroll_tick(
        &mut self,
        t: &mut Terminal,
        tick: AutoscrollTick<'_>,
    ) -> Option<Selection> {
        if self.count == 0 {
            debug_assert_eq!(self.autoscroll, Autoscroll::None);
            return None;
        }
        let delta = match self.autoscroll {
            Autoscroll::None => return None,
            Autoscroll::Up => -1,
            Autoscroll::Down => 1,
        };
        if self.anchor(&t.screens).is_none() {
            self.reset(t);
            return None;
        }

        t.scroll_viewport(ScrollViewport::Delta(delta));

        let point = Point::new(Tag::Viewport, tick.viewport);
        let pin = t.screen().pages.pin(point)?;
        self.drag(
            t,
            Drag {
                pin,
                xpos: tick.xpos,
                ypos: tick.ypos,
                rectangle: tick.rectangle,
                word_boundary_codepoints: tick.word_boundary_codepoints,
                geometry: tick.geometry,
            },
        )
    }

    /// Select the word under the press because the user pressed harder, as on a macOS trackpad.
    ///
    /// This ends the gesture, so moving the pointer afterwards does not change the selection.
    pub fn deep_press(
        &mut self,
        t: &mut Terminal,
        word_boundary_codepoints: &[u32],
    ) -> Option<Selection> {
        let click = self.anchor(&t.screens)?;
        let selection = t.screen().select_word(click, word_boundary_codepoints);
        self.reset(t);
        self.dragged = true;
        selection
    }

    /// Record the release of the button. `pin` is the cell under the pointer, if there is one.
    pub fn release(&mut self, t: &Terminal, pin: Option<Pin>) {
        if self.count == 0 {
            debug_assert_eq!(self.autoscroll, Autoscroll::None);
            return;
        }
        // A release outside the grid, or after the screen changed, is not a click either.
        let same_cell = match (pin, self.anchor(&t.screens)) {
            (Some(pin), Some(click)) => pin.eql(click),
            _ => false,
        };
        self.dragged |= !same_cell;
        self.autoscroll = Autoscroll::None;
    }

    fn press_initial(&mut self, t: &mut Terminal, p: &Press<'_>) {
        // `press_repeat` releases the pin when it fails, but a deep press or a reset can also leave
        // none, so release whatever is there.
        self.untrack(t);
        let screen = t.screens.active_key();
        self.click = Some(Click {
            pin: t.screen_mut().pages.track_pin(p.pin),
            screen,
            generation: t.screens.generation(screen),
            list: t.screen().pages.id(),
        });
        self.count = 1;
        self.behavior = p.behaviors[0];
        self.xpos = p.xpos;
        self.ypos = p.ypos;
        self.time = p.time;
        self.dragged = false;
        self.autoscroll = Autoscroll::None;
    }

    /// Continue the click sequence, or return false if this press starts a new one.
    fn press_repeat(&mut self, t: &Terminal, p: &Press<'_>) -> bool {
        // Time that runs backwards gives no interval.
        let interval = p
            .time
            .zip(self.time)
            .and_then(|(now, before)| now.checked_sub(before));
        if interval.is_none_or(|interval| interval > p.repeat_interval) {
            return false;
        }
        if ((p.xpos - self.xpos).powi(2) + (p.ypos - self.ypos).powi(2)).sqrt() > p.max_distance {
            return false;
        }
        if self.anchor(&t.screens).is_none() {
            return false;
        }
        self.time = p.time;
        self.dragged = false;
        self.autoscroll = Autoscroll::None;
        self.count = (self.count + 1).min(3);
        self.behavior = p.behaviors[usize::from(self.count) - 1];
        true
    }

    /// Release the pin. If its screen is gone, the pin went with it.
    fn untrack(&mut self, t: &mut Terminal) {
        if let Some(click) = self.click.take()
            && click.alive(&t.screens)
            && let Some(screen) = t.screens.get_mut(click.screen)
        {
            screen.pages.untrack_pin(click.pin);
        }
    }
}

/// A position as a whole pixel. `as` saturates and turns NaN into 0, which is what Zig's
/// `pixelFromFloat` does by hand.
fn pixel(value: f64) -> u32 {
    value as u32
}

fn select_whole_line(screen: &Screen, pin: Pin) -> Option<Selection> {
    // Lines keep their leading and trailing spaces, so copied text keeps its indentation and blank
    // lines stay selected.
    screen.select_line(SelectLine {
        whitespace: None,
        ..SelectLine::new(pin)
    })
}

/// The selection of a drag by cells. Port of `dragSelection`.
///
/// A cell is selected once the pointer has covered 60% of its width, whichever way it moves. That
/// share was chosen because it feels right. In a rectangle the same rule applies to whole columns.
fn drag_cells(
    click: Pin,
    drag: Pin,
    click_x: u32,
    drag_x: u32,
    rectangle: bool,
    geometry: Geometry,
) -> Option<Selection> {
    if geometry.columns == 0 || geometry.cell_width == 0 {
        return None;
    }
    let threshold = (f64::from(geometry.cell_width) * 0.6).round() as u32;
    let max_x = geometry.columns.saturating_mul(geometry.cell_width) - 1;
    let within_cell =
        |x: u32| x.saturating_sub(geometry.padding_left).min(max_x) % geometry.cell_width;
    let drag_frac = within_cell(drag_x);
    let click_frac = within_cell(click_x);

    let same = drag.eql(click);
    let backwards = if same || (rectangle && drag.x == click.x) {
        drag_frac < click_frac
    } else if rectangle {
        drag.x < click.x
    } else {
        // SAFETY: Both pins are on the active screen.
        unsafe { drag.before(click) }
    };
    let (include_click, include_drag) = if backwards {
        (click_frac >= threshold, drag_frac < threshold)
    } else {
        (click_frac < threshold, drag_frac >= threshold)
    };

    // A cell that is not included gives way to its neighbor towards the other end.
    // SAFETY: Both pins are on the active screen.
    let (before, after) = unsafe {
        let before = |pin: Pin| {
            if rectangle {
                pin.left(usize::from(pin.x).min(1))
            } else {
                pin.left_wrap(1).unwrap_or(pin)
            }
        };
        let after = |pin: Pin| {
            if rectangle {
                pin.right(usize::from(pin_max_x(pin) - pin.x).min(1))
            } else {
                pin.right_wrap(1).unwrap_or(pin)
            }
        };
        (before, after)
    };
    let start = match (include_click, backwards) {
        (true, _) => click,
        (false, true) => before(click),
        (false, false) => after(click),
    };
    let end = match (include_drag, backwards) {
        (true, _) => drag,
        (false, true) => after(drag),
        (false, false) => before(drag),
    };

    // Leaving out an end can leave nothing: when both are one cell, or are neighbors.
    let nothing_at_click = !include_click
        && (same || end.eql(click) || (rectangle && (click.x == drag.x || end.x == click.x)));
    let nothing_at_drag = !include_drag && (start.eql(drag) || (rectangle && start.x == drag.x));
    if nothing_at_click || nothing_at_drag {
        return None;
    }
    Some(Selection::init(start, end, rectangle))
}

/// From the word nearest the press to the word nearest the pointer. Port of `dragSelectionWord`.
fn drag_words(
    screen: &Screen,
    click: Pin,
    drag: Pin,
    boundary_codepoints: &[u32],
) -> Option<Selection> {
    let first = screen.select_word_between(click, drag, boundary_codepoints)?;
    let current = screen.select_word_between(drag, click, boundary_codepoints)?;
    Some(join(click, drag, &first, &current))
}

/// From the line of the press to the line of the pointer. Port of `dragSelectionLine`.
fn drag_lines(screen: &Screen, click: Pin, drag: Pin) -> Option<Selection> {
    let current = select_whole_line(screen, drag)?;
    let first = select_whole_line(screen, click)?;
    Some(join(click, drag, &first, &current))
}

/// From the output of the press to the output of the pointer, or only the first if the pointer is
/// not on output. Port of `dragSelectionOutput`.
fn drag_output(screen: &Screen, click: Pin, drag: Pin) -> Option<Selection> {
    let first = screen.select_output(click)?;
    Some(match screen.select_output(drag) {
        Some(current) => join(click, drag, &first, &current),
        None => first,
    })
}

/// Both selections and everything between them, given which pin came first.
fn join(click: Pin, drag: Pin, first: &Selection, current: &Selection) -> Selection {
    // SAFETY: Both pins are on the active screen.
    if unsafe { drag.before(click) } {
        Selection::init(current.start(), first.end(), false)
    } else {
        Selection::init(first.start(), current.end(), false)
    }
}

#[cfg(test)]
mod tests;
