//! Text that an input method is composing looks like underlined text at the cursor.

#![cfg(target_os = "macos")]

use qwertty_term_font::coretext::Face;
use qwertty_term_font::{CodepointResolver, Collection, Grid, Metrics};
use qwertty_term_renderer::engine::{Engine, FrameOptions};
use qwertty_term_renderer::snapshot::{FullSnapshot, Preedit};
use qwertty_term_renderer::software::Software;
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

struct Screen {
    engine: Engine<Software>,
    grid: Grid,
    stream: Stream<TerminalHandler>,
}

impl Screen {
    /// A terminal of 8 by 2 cells.
    fn new(output: &str) -> Screen {
        let face = Face::load_embedded(24.0).expect("embedded font");
        let metrics = Metrics::calc(face.face_metrics());
        let faces = Collection::new_with_default_fallbacks(face, 24.0).expect("fallbacks");
        let grid = Grid::new(CodepointResolver::new(faces), metrics).expect("grid");
        let terminal = Terminal::new(Options {
            cols: 8,
            rows: 2,
            ..Default::default()
        });
        let mut stream = Stream::new(TerminalHandler::new(terminal.unwrap()));
        stream.feed(output.as_bytes());
        Screen {
            engine: Engine::with_backend_for_grid(Software::new(), &grid).expect("engine"),
            grid,
            stream,
        }
    }

    /// Draw only what changed since the last frame, as the app does.
    fn draw(&mut self, composing: &str, scrollback_offset: usize) -> Vec<u8> {
        let terminal = &mut self.stream.handler.terminal;
        let snapshot = FullSnapshot::capture_tracking(terminal, scrollback_offset)
            .with_preedit(Preedit::new(composing));
        let options = FrameOptions::default();
        let frame = self.engine.render(&snapshot, &mut self.grid, options);
        frame.expect("frame").bgra().to_vec()
    }
}

/// `composing` after `output` has to look like `expected`, which is printed without a cursor.
#[track_caller]
fn check(output: &str, composing: &str, expected: &str) {
    let actual = Screen::new(output).draw(composing, 0);
    let expected = Screen::new(&format!("\x1b[?25l{expected}")).draw("", 0);
    assert!(actual == expected);
}

#[test]
fn composing_text_is_underlined_at_the_cursor() {
    check("ab", "かn", "ab\x1b[4mかn");
    check("ab", "'", "ab\x1b[4m'");
    // It hides the text and the colors below it, and also shows if the cursor is hidden.
    check(
        "\x1b[?25lab\x1b[41mcdef\x1b[1;3H",
        "か",
        "ab\x1b[4mか\x1b[0;41mef",
    );
}

#[test]
fn composing_text_stays_in_the_row() {
    // It moves to the left,
    check("abcdefgh", "か", "abcdef\x1b[4mか");
    // and loses its start if it's longer than the space after the cursor.
    check("abcde", "あいうえお", "abcd\x1b[4mえお");
    // Text that is wider than the row must not be drawn outside of it.
    Screen::new("").draw("あいうえおか", 0);
}

#[test]
fn composing_text_leaves_nothing_behind() {
    let mut screen = Screen::new("abcd\x1b[1;2H");
    let before = screen.draw("", 0);
    let composing = screen.draw("か", 0);
    assert!(composing != before);
    assert!(screen.draw("かな", 0) != composing);
    assert!(screen.draw("か", 0) == composing);
    // The cursor moves to a row without other changes.
    screen.stream.feed(b"\x1b[2;1H");
    let moved = screen.draw("か", 0);
    assert!(moved == Screen::new("abcd\r\n").draw("か", 0));
    screen.stream.feed(b"\x1b[1;2H");
    assert!(screen.draw("", 0) == before);
}

#[test]
fn composing_text_is_hidden_with_the_cursor_out_of_view() {
    let mut screen = Screen::new("a\r\nb\r\nc\r\nd");
    let before = screen.draw("", 2);
    assert!(screen.draw("か", 2) == before);
}
