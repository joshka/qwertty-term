//! Log messages reach the installed logger.
//!
//! One test, because the logger is shared by the process, and some messages are sent only once.

use qwertty_term_vt_compat::Terminal;
use qwertty_term_vt_compat::sys::{LOGGER, Level, Logger};
use std::sync::Mutex;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Lines;

impl Logger for Lines {
    fn log(&self, level: Level, scope: &str, message: &str) {
        let line = format!("{level:?} {scope}: {message}");
        LINES.lock().unwrap().push(line);
    }
}

fn write(terminal: &mut Terminal<'_>, bytes: &[u8]) -> Vec<String> {
    terminal.vt_write(bytes);
    std::mem::take(&mut *LINES.lock().unwrap())
}

#[test]
fn messages_reach_the_logger() {
    let mut terminal = Terminal::new(20, 5).unwrap();
    assert!(write(&mut terminal, b"\x1b[1;2K").is_empty());

    // The logger also gets messages from terminals that were there before it.
    LOGGER.install(&Lines).unwrap();
    assert_eq!(
        write(&mut terminal, b"\x1b[1;2K\x1b[?1034h\x1b[?1034l\x90"),
        [
            "Warning stream: invalid erase line command: ESC [  { 1, 2 } K",
            "Warning stream: unimplemented mode: 1034",
        ]
    );

    let mut other = Terminal::new(20, 5).unwrap();
    assert_eq!(
        write(&mut other, b"\x1b[?1034h\x1b[1;2J"),
        ["Warning stream: invalid erase display command: ESC [  { 1, 2 } J"]
    );
    // A reset or the other screen keeps the log, and image messages use it too.
    assert_eq!(
        write(&mut other, b"\x1b\\\x1bc\x1b[?1049h\x1b_Ga=d,d=x\x1b\\"),
        ["Warning kitty_gfx: delete column must be greater than zero"]
    );
}
