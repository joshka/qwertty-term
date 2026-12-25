//! Whether a pane has to be drawn again.
//!
//! A frame depends on the terminal ([`Revision`]) and on what the app draws over
//! it ([`Overlay`]). A pane whose frame would be the same as the last
//! one isn't drawn (upstream `needs_redraw` in `renderer/generic.zig`).

use std::time::{Duration, Instant};

use qwertty_term_renderer::snapshot::Preedit;

use crate::selection::{DimColors, MatchColors, SelectionColors};

/// Two frames of a terminal with the same revision look the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    /// How often the terminal has changed.
    pub changes: u64,
    /// The state of the Kitty images, whose animations go on without output.
    pub images: u64,
}

/// Everything in a frame that doesn't come from the terminal. A new input to
/// the drawing code belongs here, or its changes won't be seen.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    pub scrollback_offset: usize,
    pub focused: bool,
    pub is_split: bool,
    pub hovered_cell: Option<(usize, usize)>,
    pub link_osc8: bool,
    pub selection_colors: SelectionColors,
    pub match_colors: MatchColors,
    pub dim_colors: DimColors,
    /// How many search matches there are, and which one is the current one, if
    /// the search bar is open.
    pub search: Option<(usize, Option<usize>)>,
    /// The text that an input method is composing.
    pub preedit: Option<Preedit>,
}

/// What to do with the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redraw {
    /// It would be the same as the last one.
    No,
    /// Only the terminal changed, and it knows which rows.
    Changes,
    /// Every row can be different.
    Everything,
}

/// What a pane shows.
#[derive(Debug, Default)]
pub struct Shown {
    last: Option<(Revision, Overlay)>,
}

impl Shown {
    /// Compare the last frame with the next.
    pub fn check(&self, revision: Revision, overlay: &Overlay) -> Redraw {
        match &self.last {
            Some((_, last)) if last != overlay => Redraw::Everything,
            Some((last, _)) if *last != revision => Redraw::Changes,
            Some(_) => Redraw::No,
            None => Redraw::Everything,
        }
    }

    /// The frame is on the screen.
    pub fn drawn(&mut self, revision: Revision, overlay: Overlay) {
        self.last = Some((revision, overlay));
    }

    /// Draw everything next time.
    pub fn forget(&mut self) {
        self.last = None;
    }
}

/// How long a terminal hasn't changed, whether its pane is visible or not.
#[derive(Debug)]
pub struct Quiet {
    revision: u64,
    since: Instant,
}

impl Quiet {
    pub fn new(now: Instant) -> Self {
        Quiet {
            revision: 0,
            since: now,
        }
    }

    /// Call this regularly. The result is only as exact as the time between calls.
    pub fn observe(&mut self, revision: u64, now: Instant) {
        if self.revision != revision {
            self.revision = revision;
            self.since = now;
        }
    }

    pub fn duration(&self, now: Instant) -> Duration {
        now.duration_since(self.since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use qwertty_term_renderer::sync_output::{Hold, LIMIT};
    use qwertty_term_vt::color::Rgb;

    fn overlay() -> Overlay {
        let gray = Rgb::new(9, 9, 9);
        Overlay {
            scrollback_offset: 0,
            focused: true,
            is_split: false,
            hovered_cell: None,
            link_osc8: true,
            selection_colors: SelectionColors::Inverse,
            match_colors: MatchColors::default(),
            dim_colors: DimColors {
                fill: gray,
                overlay_alpha: 0.3,
                default_fg_fallback: gray,
                default_bg_fallback: gray,
            },
            search: None,
            preedit: None,
        }
    }

    fn shown(engine: &Engine) -> Shown {
        let mut shown = Shown::default();
        shown.drawn(engine.frame_revision(), overlay());
        shown
    }

    /// What to do at `now` with a pane that holds nothing back.
    fn next(engine: &mut Engine, shown: &Shown, now: Instant) -> Redraw {
        let revision = engine.prepare_frame(&mut Hold::default(), now);
        shown.check(revision.expect("not held"), &overlay())
    }

    #[test]
    fn the_same_frame_is_drawn_once() {
        let mut engine = Engine::new(10, 2);
        engine.write(b"text");
        assert_eq!(
            Shown::default().check(engine.frame_revision(), &overlay()),
            Redraw::Everything
        );
        let mut shown = shown(&engine);
        // Neither drawing nor reading changes the terminal.
        engine.snapshot_window_tracking(0);
        engine.take_output();
        assert_eq!(next(&mut engine, &shown, Instant::now()), Redraw::No);
        shown.forget();
        assert_eq!(
            shown.check(engine.frame_revision(), &overlay()),
            Redraw::Everything
        );
    }

    #[test]
    fn every_change_of_the_terminal_is_drawn() {
        type Change = fn(&mut Engine);
        let changes: [(&str, Change); 9] = [
            ("output", |e| e.write(b"x")),
            ("cursor", |e| e.write(b"\x1b[H")),
            ("palette", |e| e.write(b"\x1b]4;1;#123456\x07")),
            ("image", |e| {
                e.write(b"\x1b_Ga=T,f=24,s=1,v=1,i=1;/wAA\x1b\\")
            }),
            ("resize", |e| e.resize(12, 3)),
            ("font", |e| e.set_cell_size(9, 18)),
            ("theme", |e| e.set_colors(Default::default())),
            ("selection", |e| {
                let pin = e.pin_at(0, 0).unwrap();
                e.select(pin, pin, false);
            }),
            ("deselection", Engine::clear_selection),
        ];
        for (name, change) in changes {
            let mut engine = Engine::new(10, 2);
            engine.write(b"text");
            let shown = shown(&engine);
            change(&mut engine);
            let redraw = shown.check(engine.frame_revision(), &overlay());
            assert_eq!(redraw, Redraw::Changes, "{name}");
        }
    }

    #[test]
    fn every_change_of_the_overlay_draws_everything() {
        let changes: [fn(&mut Overlay); 10] = [
            |o| o.scrollback_offset = 1,
            |o| o.focused = false,
            |o| o.is_split = true,
            |o| o.hovered_cell = Some((1, 0)),
            |o| o.link_osc8 = false,
            |o| o.match_colors.match_bg = Rgb::new(1, 2, 3),
            |o| o.dim_colors.overlay_alpha = 0.5,
            |o| o.search = Some((0, None)),
            |o| o.search = Some((2, Some(1))),
            |o| o.preedit = Preedit::new("か"),
        ];
        let engine = Engine::new(10, 2);
        for (i, change) in changes.iter().enumerate() {
            let mut next = overlay();
            change(&mut next);
            let redraw = shown(&engine).check(engine.frame_revision(), &next);
            assert_eq!(redraw, Redraw::Everything, "change {i}");
        }
    }

    #[test]
    fn quiet_starts_again_with_each_change() {
        let mut engine = Engine::new(10, 2);
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut quiet = Quiet::new(start);
        quiet.observe(engine.revision(), start);
        quiet.observe(engine.revision(), start + second);
        assert_eq!(quiet.duration(start + 2 * second), 2 * second);
        engine.write(b"x");
        quiet.observe(engine.revision(), start + 3 * second);
        assert_eq!(quiet.duration(start + 4 * second), second);
    }

    /// A program that hangs while it holds back its output sends nothing that
    /// could wake its pane.
    #[test]
    fn a_hung_program_is_drawn_when_its_time_is_up() {
        let mut engine = Engine::new(10, 2);
        let mut shown = shown(&engine);
        let mut hold = Hold::default();
        engine.write(b"\x1b[?2026hhalf");
        let start = Instant::now();
        let last = start + LIMIT - Duration::from_millis(1);
        assert_eq!(engine.prepare_frame(&mut hold, start), None);
        assert_eq!(engine.prepare_frame(&mut hold, last), None);
        let revision = engine.prepare_frame(&mut hold, start + LIMIT).unwrap();
        assert_eq!(shown.check(revision, &overlay()), Redraw::Changes);
        assert!(!engine.synchronized_output());
        // After that it's a pane like any other.
        shown.drawn(revision, overlay());
        assert_eq!(next(&mut engine, &shown, start + 2 * LIMIT), Redraw::No);
    }

    /// A red image with a blue second frame.
    const ANIMATION: &[u8] =
        b"\x1b_Ga=T,f=24,s=1,v=1,i=1,C=1;/wAA\x1b\\\x1b_Ga=f,i=1,f=24,s=1,v=1;AAD/\x1b\\";

    #[test]
    fn an_animation_is_drawn_when_a_frame_is_due() {
        let mut engine = Engine::new(10, 2);
        engine.write(ANIMATION);
        // Both frames take 40 ms, and it never ends.
        engine.write(b"\x1b_Ga=a,i=1,s=3,r=1,z=40,v=1\x1b\\");
        let start = Instant::now();
        let mut shown = Shown::default();
        let mut draws = 0;
        for ms in 0..400 {
            let now = start + Duration::from_millis(ms);
            if next(&mut engine, &shown, now) != Redraw::No {
                shown.drawn(engine.frame_revision(), overlay());
                draws += 1;
            }
        }
        assert!((10..=11).contains(&draws), "{draws} draws");
    }

    #[test]
    fn the_last_frame_of_an_animation_is_drawn() {
        let mut engine = Engine::new(10, 2);
        engine.write(ANIMATION);
        // Stop at the last frame.
        engine.write(b"\x1b_Ga=a,i=1,s=2,r=1,z=40\x1b\\");
        let start = Instant::now();
        let mut shown = Shown::default();
        assert_eq!(next(&mut engine, &shown, start), Redraw::Everything);
        shown.drawn(engine.frame_revision(), overlay());
        let due = start + Duration::from_millis(100);
        assert_eq!(next(&mut engine, &shown, due), Redraw::Changes);
        shown.drawn(engine.frame_revision(), overlay());
        assert_eq!(next(&mut engine, &shown, due + (due - start)), Redraw::No);
    }
}
