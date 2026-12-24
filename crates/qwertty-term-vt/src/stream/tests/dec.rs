//! DEC dispatch cases from stream.zig at vt-1.1.0.

use super::{Handler, Stream};

#[derive(Debug, PartialEq, Eq)]
enum Action {
    SoftReset,
    Insert(u16),
    Delete(u16),
    Back,
    Forward,
}

#[derive(Default)]
struct Recorder(Vec<Action>);

impl Handler for Recorder {
    fn soft_reset(&mut self) {
        self.0.push(Action::SoftReset);
    }

    fn insert_columns(&mut self, count: u16) {
        self.0.push(Action::Insert(count));
    }

    fn delete_columns(&mut self, count: u16) {
        self.0.push(Action::Delete(count));
    }

    fn back_index(&mut self) {
        self.0.push(Action::Back);
    }

    fn forward_index(&mut self) {
        self.0.push(Action::Forward);
    }
}

fn check(input: &[u8], expected: &[Action]) {
    let mut stream = Stream::new(Recorder::default());
    stream.feed(input);
    assert_eq!(stream.handler.0, expected);

    let mut stream = Stream::new(Recorder::default());
    for &byte in input {
        stream.next(byte);
    }
    assert_eq!(stream.handler.0, expected);
}

#[test]
fn decstr_dispatch() {
    check(b"\x1b[!p", &[Action::SoftReset]);
    check(b"\x1b[1!p\x1b[?!p\x1b[$p", &[]);
}

#[test]
fn decic_and_decdc() {
    use Action::{Delete, Insert};
    check(
        b"\x1b['}\x1b[3'}\x1b[0'~\x1b[5'~",
        &[Insert(1), Insert(3), Delete(1), Delete(5)],
    );
    check(b"\x1b[0'}\x1b['~", &[Insert(1), Delete(1)]);
    check(b"\x1b[3}\x1b[3~\x1b[1;2'}\x1b[1;2'~\x1b[1$}", &[]);
}

#[test]
fn decbi_and_decfi() {
    use Action::{Back, Forward};
    check(b"\x1b6\x1b9\x1b9", &[Back, Forward, Forward]);
    check(b"\x1b#6\x1b#9", &[]);
}

#[test]
fn resets_restore_checksum_and_cursor_defaults() {
    let mut s = super::term(10, 4);
    s.handler.set_xt_checksum_reporting(true);
    s.handler.terminal.set_default_xt_checksum(1);
    for reset in [b"\x1b[!p".as_slice(), b"\x1bc"] {
        s.feed(b"\x1b[6 q\x1b[0#y\x1b[1!p");
        assert!(!s.handler.terminal.cursor.is_default);
        assert_eq!(s.handler.terminal.flags.xt_checksum, 0);
        s.feed(reset);
        assert!(s.handler.terminal.cursor.is_default);
        assert_eq!(s.handler.terminal.flags.xt_checksum, 1);
        s.feed(b"hello\x1b[4;1;1;1;1;5*y");
        assert_eq!(s.handler.take_output(), b"\x1bP4!~0214\x1b\\");
    }
}
