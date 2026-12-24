//! Selection gestures: pointer events in, selections out.
//!
//! Ports `src/terminal/c/selection_gesture.zig` at `vt-1.1.0`.

use super::grid::{pin_at, ref_c};
use super::selection::found;
use super::support::{self, free_handle, new_handle, put, setting};
use super::terminal::{terminal_ref, wrapper};
use super::*;
use core::ffi::c_void;
use core::time::Duration;
use qwertty_term_vt::pagelist::Pin;
use qwertty_term_vt::point::Coordinate;
use qwertty_term_vt::screen::DEFAULT_WORD_BOUNDARIES;
use qwertty_term_vt::screen::selection_gesture::{
    Autoscroll, AutoscrollTick, Behavior, DEFAULT_BEHAVIORS, Drag, Geometry, Press,
    SelectionGesture as Gesture,
};
use qwertty_term_vt::terminal::Terminal as EngineTerminal;

/// The value behind a gesture handle.
pub(super) struct State {
    gesture: Gesture,
    /// The terminal that tracks the gesture's pin. Null before the first event and once the
    /// terminal is freed.
    terminal: Terminal,
}

impl State {
    /// Detach a gesture that outlives its terminal.
    ///
    /// # Safety
    ///
    /// `this` must be live.
    pub(super) unsafe fn detach(this: *mut Self) {
        // SAFETY: Upheld by the caller.
        unsafe { (*this).terminal = core::ptr::null_mut() };
    }

    /// End a gesture and detach it from its terminal.
    ///
    /// # Safety
    ///
    /// `this` must be live, and nothing else may be using the terminal.
    #[cfg(feature = "extra")]
    pub(super) unsafe fn release(this: *mut Self) {
        // SAFETY: Upheld by the caller.
        unsafe {
            if let Some(t) = terminal_ref((*this).terminal) {
                (*this).gesture.reset(t);
            }
            Self::detach(this);
        }
    }
}

/// End a gesture and release its pin from the terminal that tracks it, which need not be the one
/// the caller has at hand.
///
/// # Safety
///
/// `gesture` must be null or a live handle.
unsafe fn release(gesture: SelectionGesture) {
    // SAFETY: Upheld by the caller. A freed terminal has detached the gesture.
    unsafe {
        let Some(s) = gesture.cast::<State>().as_mut() else {
            return;
        };
        if let Some(w) = wrapper(s.terminal) {
            w.gestures.borrow_mut().remove(&gesture.cast());
        }
        if let Some(t) = terminal_ref(s.terminal) {
            s.gesture.reset(t);
        }
        s.gesture = Gesture::new();
        s.terminal = core::ptr::null_mut();
    }
}

/// The gesture, for an event on `terminal`. If the last event was on another one, start over.
///
/// # Safety
///
/// Both must be null or live handles.
unsafe fn bind<'a>(gesture: SelectionGesture, terminal: Terminal) -> Option<&'a mut Gesture> {
    // SAFETY: Upheld by the caller.
    unsafe {
        let w = wrapper(terminal)?;
        if gesture.cast::<State>().as_ref()?.terminal != terminal {
            release(gesture);
            w.gestures.borrow_mut().insert(gesture.cast());
            (*gesture.cast::<State>()).terminal = terminal;
        }
        Some(&mut (*gesture.cast::<State>()).gesture)
    }
}

/// The value behind an event handle.
///
/// It has the fields of every event type. [`allowed`] says which ones the event's type can set, and
/// the others keep their defaults and are never read.
struct Event {
    kind: SelectionGestureEventType::Type,
    pin: Option<Pin>,
    xpos: f64,
    ypos: f64,
    max_distance: f64,
    time: Option<Duration>,
    repeat_interval: Duration,
    word_boundaries: Option<Vec<u32>>,
    behaviors: [Behavior; 3],
    rectangle: bool,
    geometry: Option<Geometry>,
    viewport: Option<Coordinate>,
}

impl Event {
    fn new(kind: SelectionGestureEventType::Type) -> Self {
        Self {
            kind,
            pin: None,
            xpos: 0.0,
            ypos: 0.0,
            max_distance: 0.0,
            time: None,
            repeat_interval: Duration::ZERO,
            word_boundaries: None,
            behaviors: DEFAULT_BEHAVIORS,
            rectangle: false,
            geometry: None,
            viewport: None,
        }
    }

    fn word_boundaries(&self) -> &[u32] {
        self.word_boundaries
            .as_deref()
            .unwrap_or(&DEFAULT_WORD_BOUNDARIES)
    }
}

/// Whether events of type `kind` have `option`.
fn allowed(
    kind: SelectionGestureEventType::Type,
    option: SelectionGestureEventOption::Type,
) -> bool {
    use SelectionGestureEventOption as O;
    use SelectionGestureEventType as T;
    match option {
        O::REF => matches!(kind, T::PRESS | T::RELEASE | T::DRAG),
        O::POSITION => matches!(kind, T::PRESS | T::DRAG | T::AUTOSCROLL_TICK),
        O::REPEAT_DISTANCE | O::TIME_NS | O::REPEAT_INTERVAL_NS | O::BEHAVIORS => kind == T::PRESS,
        O::WORD_BOUNDARY_CODEPOINTS => kind != T::RELEASE,
        O::RECTANGLE | O::GEOMETRY => matches!(kind, T::DRAG | T::AUTOSCROLL_TICK),
        O::VIEWPORT => kind == T::AUTOSCROLL_TICK,
        _ => false,
    }
}

fn behavior_of(behavior: SelectionGestureBehavior::Type) -> Option<Behavior> {
    Some(match behavior {
        SelectionGestureBehavior::CELL => Behavior::Cell,
        SelectionGestureBehavior::WORD => Behavior::Word,
        SelectionGestureBehavior::LINE => Behavior::Line,
        SelectionGestureBehavior::OUTPUT => Behavior::Output,
        _ => return None,
    })
}

fn geometry_of(g: SelectionGestureGeometry) -> Option<Geometry> {
    (g.columns != 0 && g.cell_width != 0 && g.screen_height != 0).then_some(Geometry {
        columns: g.columns,
        cell_width: g.cell_width,
        padding_left: g.padding_left,
        screen_height: g.screen_height,
    })
}

pub unsafe extern "C" fn ghostty_selection_gesture_event_new(
    _allocator: *const Allocator,
    out_event: *mut SelectionGestureEvent,
    type_: SelectionGestureEventType::Type,
) -> Result::Type {
    if !(SelectionGestureEventType::PRESS..=SelectionGestureEventType::DEEP_PRESS).contains(&type_)
    {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Upheld by the caller.
    unsafe { new_handle(out_event, Event::new(type_)) }
}

pub unsafe extern "C" fn ghostty_selection_gesture_event_free(event: SelectionGestureEvent) {
    // SAFETY: Upheld by the caller.
    unsafe { free_handle::<Event, _>(event) }
}

pub unsafe extern "C" fn ghostty_selection_gesture_event_set(
    event: SelectionGestureEvent,
    option: SelectionGestureEventOption::Type,
    value: *const c_void,
) -> Result::Type {
    use SelectionGestureEventOption as O;
    if !(O::INVALID..=O::VIEWPORT).contains(&option) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Each option's value has the type the C library documents. The rest is upheld by the
    // caller.
    unsafe {
        let Some(event) = event
            .cast::<Event>()
            .as_mut()
            .filter(|event| allowed(event.kind, option))
        else {
            return Result::INVALID_VALUE;
        };
        match option {
            O::REF => {
                let pin = pin_at(value.cast());
                if pin.is_none() && !value.is_null() {
                    return Result::INVALID_VALUE;
                }
                event.pin = pin;
            }
            O::POSITION => {
                let position = setting::<SurfacePosition>(value);
                (event.xpos, event.ypos) = position.map_or((0.0, 0.0), |p| (p.x, p.y));
            }
            O::REPEAT_DISTANCE => event.max_distance = setting(value).unwrap_or(0.0),
            O::TIME_NS => event.time = setting(value).map(Duration::from_nanos),
            O::REPEAT_INTERVAL_NS => {
                event.repeat_interval = Duration::from_nanos(setting(value).unwrap_or(0));
            }
            O::WORD_BOUNDARY_CODEPOINTS => {
                let Some(set) = setting::<Codepoints>(value) else {
                    event.word_boundaries = None;
                    return Result::SUCCESS;
                };
                if set.ptr.is_null() && set.len > 0 {
                    return Result::INVALID_VALUE;
                }
                // Unlike `ghostty_terminal_select_word`, a null pointer here is an empty set. A
                // rejected set leaves the default behind, as in C.
                event.word_boundaries = None;
                let set = support::slice(set.ptr, set.len).unwrap_or_default();
                if set.iter().any(|&cp| cp >= 1 << 21) {
                    return Result::INVALID_VALUE;
                }
                event.word_boundaries = Some(set.to_vec());
            }
            O::BEHAVIORS => {
                let Some(b) = setting::<SelectionGestureBehaviors>(value) else {
                    event.behaviors = DEFAULT_BEHAVIORS;
                    return Result::SUCCESS;
                };
                let (Some(single), Some(double), Some(triple)) = (
                    behavior_of(b.single_click),
                    behavior_of(b.double_click),
                    behavior_of(b.triple_click),
                ) else {
                    return Result::INVALID_VALUE;
                };
                event.behaviors = [single, double, triple];
            }
            O::RECTANGLE => event.rectangle = setting(value).unwrap_or(false),
            O::GEOMETRY => {
                let geometry = setting(value).and_then(geometry_of);
                if geometry.is_none() && !value.is_null() {
                    return Result::INVALID_VALUE;
                }
                event.geometry = geometry;
            }
            O::VIEWPORT => {
                event.viewport =
                    setting::<PointCoordinate>(value).map(|p| Coordinate { x: p.x, y: p.y });
            }
            _ => return Result::INVALID_VALUE,
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_selection_gesture_event(
    gesture: SelectionGesture,
    terminal: Terminal,
    event: SelectionGestureEvent,
    out_selection: *mut Selection,
) -> Result::Type {
    use SelectionGestureEventType as T;
    // SAFETY: Upheld by the caller. The pins in the event are as valid as the references they came
    // from, which the caller must not use after the terminal changes.
    unsafe {
        let Some(event) = event.cast::<Event>().as_ref() else {
            return Result::INVALID_VALUE;
        };
        // The gesture keeps the reference, so it must be to this terminal.
        let foreign = |t: &mut EngineTerminal| {
            event
                .pin
                .is_some_and(|pin| !t.screen().pages.pin_is_valid(pin))
        };
        if terminal_ref(terminal).is_none_or(foreign) {
            return Result::INVALID_VALUE;
        }
        let (Some(gesture), Some(t)) = (bind(gesture, terminal), terminal_ref(terminal)) else {
            return Result::INVALID_VALUE;
        };
        let word_boundary_codepoints = event.word_boundaries();
        let selection = match event.kind {
            T::PRESS => {
                let Some(pin) = event.pin else {
                    return Result::INVALID_VALUE;
                };
                let press = Press {
                    time: event.time,
                    pin,
                    xpos: event.xpos,
                    ypos: event.ypos,
                    max_distance: event.max_distance,
                    repeat_interval: event.repeat_interval,
                    word_boundary_codepoints,
                    behaviors: event.behaviors,
                };
                gesture.press(t, press)
            }
            T::RELEASE => {
                gesture.release(t, event.pin);
                None
            }
            T::DRAG => {
                let (Some(pin), Some(geometry)) = (event.pin, event.geometry) else {
                    return Result::INVALID_VALUE;
                };
                let drag = Drag {
                    pin,
                    xpos: event.xpos,
                    ypos: event.ypos,
                    rectangle: event.rectangle,
                    word_boundary_codepoints,
                    geometry,
                };
                gesture.drag(t, drag)
            }
            T::AUTOSCROLL_TICK => {
                let (Some(viewport), Some(geometry)) = (event.viewport, event.geometry) else {
                    return Result::INVALID_VALUE;
                };
                let tick = AutoscrollTick {
                    viewport,
                    xpos: event.xpos,
                    ypos: event.ypos,
                    rectangle: event.rectangle,
                    word_boundary_codepoints,
                    geometry,
                };
                gesture.autoscroll_tick(t, tick)
            }
            _ => gesture.deep_press(t, word_boundary_codepoints),
        };
        if out_selection.is_null() && selection.is_some() {
            return Result::SUCCESS;
        }
        found(out_selection, selection)
    }
}

pub unsafe extern "C" fn ghostty_selection_gesture_new(
    _allocator: *const Allocator,
    out_gesture: *mut SelectionGesture,
) -> Result::Type {
    let state = State {
        gesture: Gesture::new(),
        terminal: core::ptr::null_mut(),
    };
    // SAFETY: Upheld by the caller.
    unsafe { new_handle(out_gesture, state) }
}

pub unsafe extern "C" fn ghostty_selection_gesture_free(
    gesture: SelectionGesture,
    _terminal: Terminal,
) {
    // SAFETY: Upheld by the caller.
    unsafe {
        release(gesture);
        free_handle::<State, _>(gesture);
    }
}

pub unsafe extern "C" fn ghostty_selection_gesture_reset(
    gesture: SelectionGesture,
    terminal: Terminal,
) {
    // SAFETY: Upheld by the caller.
    unsafe {
        if !terminal.is_null() {
            release(gesture);
        }
    }
}

pub unsafe extern "C" fn ghostty_selection_gesture_get(
    gesture: SelectionGesture,
    terminal: Terminal,
    data: SelectionGestureData::Type,
    value: *mut c_void,
) -> Result::Type {
    use SelectionGestureData as D;
    if value.is_null() {
        return Result::INVALID_VALUE;
    }
    if !(D::INVALID..=D::ANCHOR).contains(&data) {
        return Result::UNSUPPORTED;
    }
    // SAFETY: Each key's value has the type the C library documents. The rest is upheld by the
    // caller.
    unsafe {
        let (Some(state), Some(t)) = (gesture.cast::<State>().as_ref(), terminal_ref(terminal))
        else {
            return Result::INVALID_VALUE;
        };
        let gesture = &state.gesture;
        match data {
            D::CLICK_COUNT => put(value, gesture.click_count()),
            D::DRAGGED => put(value, gesture.dragged()),
            D::AUTOSCROLL => put(
                value,
                match gesture.autoscroll() {
                    Autoscroll::None => SelectionGestureAutoscroll::NONE,
                    Autoscroll::Up => SelectionGestureAutoscroll::UP,
                    Autoscroll::Down => SelectionGestureAutoscroll::DOWN,
                },
            ),
            D::BEHAVIOR => put(
                value,
                match gesture.behavior() {
                    Behavior::Cell => SelectionGestureBehavior::CELL,
                    Behavior::Word => SelectionGestureBehavior::WORD,
                    Behavior::Line => SelectionGestureBehavior::LINE,
                    Behavior::Output => SelectionGestureBehavior::OUTPUT,
                },
            ),
            // The pin is only valid in the terminal that tracks it.
            D::ANCHOR if state.terminal != terminal => Result::NO_VALUE,
            D::ANCHOR => match gesture.anchor(&t.screens) {
                Some(pin) => put(value, ref_c(pin)),
                None => Result::NO_VALUE,
            },
            _ => Result::INVALID_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_selection_gesture_get_multi(
    gesture: SelectionGesture,
    terminal: Terminal,
    count: usize,
    keys: *const SelectionGestureData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        support::get_multi(count, keys, values, out_written, |key, value| {
            ghostty_selection_gesture_get(gesture, terminal, key, value)
        })
    }
}
