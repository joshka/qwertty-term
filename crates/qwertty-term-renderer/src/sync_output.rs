//! When to draw a pane whose program holds back its output (mode 2026).
//!
//! A host that skips frames in this mode has to use [`Hold`], or a program that
//! never turns the mode off freezes its pane.

use std::time::{Duration, Instant};

/// How long a program can hold back its output. Port of `sync_reset_ms`
/// (upstream `termio/Thread.zig:38`), so that a program that crashes or hangs
/// can't freeze its pane.
pub const LIMIT: Duration = Duration::from_secs(1);

/// What to do with a pane's next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    Draw,
    /// The program is still changing the screen: keep showing the last frame.
    Skip,
    /// The program took too long: turn the mode off, then draw.
    Expired,
}

/// The state of one pane.
#[derive(Debug, Default)]
pub struct Hold {
    /// The request that the pane waits for, and when it was first seen.
    current: Option<(u64, Instant)>,
}

impl Hold {
    /// `active` is whether mode 2026 is on, and `starts` how often the program
    /// has turned it on. Each start gets the full time, as upstream restarts its
    /// timer.
    pub fn check(&mut self, active: bool, starts: u64, now: Instant) -> Frame {
        if !active {
            self.current = None;
            return Frame::Draw;
        }
        match self.current {
            Some((seen, since)) if seen == starts => {
                if now.duration_since(since) < LIMIT {
                    Frame::Skip
                } else {
                    self.current = None;
                    Frame::Expired
                }
            }
            _ => {
                self.current = Some((starts, now));
                Frame::Skip
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qwertty_term_vt::modes::Mode;
    use qwertty_term_vt::stream::{Stream, TerminalHandler};
    use qwertty_term_vt::terminal::{Options, Terminal, TerminalResize};

    fn stream() -> Stream<TerminalHandler> {
        Stream::new(TerminalHandler::new(
            Terminal::new(Options {
                cols: 10,
                rows: 2,
                ..Default::default()
            })
            .unwrap(),
        ))
    }

    fn check(hold: &mut Hold, stream: &Stream<TerminalHandler>, now: Instant) -> Frame {
        let handler = &stream.handler;
        hold.check(
            handler.terminal.modes.get(Mode::SynchronizedOutput),
            handler.synchronized_output_starts(),
            now,
        )
    }

    #[test]
    fn frames_wait_for_the_end_of_an_update() {
        let (mut hold, mut stream) = (Hold::default(), stream());
        let start = Instant::now();
        assert_eq!(check(&mut hold, &stream, start), Frame::Draw);
        stream.feed(b"\x1b[?2026hhalf");
        assert_eq!(check(&mut hold, &stream, start), Frame::Skip);
        stream.feed(b" done\x1b[?2026l");
        assert_eq!(check(&mut hold, &stream, start), Frame::Draw);
    }

    #[test]
    fn a_program_that_never_ends_its_update_is_drawn_after_a_second() {
        let (mut hold, mut stream) = (Hold::default(), stream());
        let start = Instant::now();
        stream.feed(b"\x1b[?2026hstuck");
        assert_eq!(check(&mut hold, &stream, start), Frame::Skip);
        let almost = start + LIMIT - Duration::from_millis(1);
        assert_eq!(check(&mut hold, &stream, almost), Frame::Skip);
        assert_eq!(check(&mut hold, &stream, start + LIMIT), Frame::Expired);
        stream
            .handler
            .terminal
            .modes
            .set(Mode::SynchronizedOutput, false);
        assert_eq!(check(&mut hold, &stream, start + LIMIT), Frame::Draw);
    }

    /// An animation can be in the middle of an update each time a frame is due.
    #[test]
    fn a_new_update_gets_the_full_time() {
        let (mut hold, mut stream) = (Hold::default(), stream());
        let start = Instant::now();
        for i in 0..5 {
            stream.feed(b"\x1b[?2026l\x1b[?2026hframe");
            let now = start + LIMIT * 9 / 10 * i;
            assert_eq!(check(&mut hold, &stream, now), Frame::Skip);
        }
    }

    #[test]
    fn a_resize_ends_the_wait() {
        let (mut hold, mut stream) = (Hold::default(), stream());
        stream.feed(b"\x1b[?2026h");
        let size = TerminalResize {
            cols: 20,
            rows: 3,
            cell_size_px: None,
        };
        stream.handler.resize(size).unwrap();
        assert_eq!(check(&mut hold, &stream, Instant::now()), Frame::Draw);
    }
}
