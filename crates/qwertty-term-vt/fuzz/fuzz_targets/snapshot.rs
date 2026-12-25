//! Exercise the raw transport, then repair checksums to reach record internals.
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwertty_term_vt::point::Point;
use qwertty_term_vt::render::RenderState;
use qwertty_term_vt::saved_state::{DecodeOptions, LiveDecoder, State};
use qwertty_term_vt::screen::Scroll;
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::Terminal;

fn corners(stream: &mut Stream<TerminalHandler>) {
    stream.feed(b"\x1b[1;65535HZ\x1b[65535;65535HZ\x1b[1K\x1b[H");
}

/// Everything that copies rows out of the page list.
fn read(t: &mut Terminal) {
    if usize::from(t.cols()) * t.screen().pages().total_rows() > 1 << 20 {
        return;
    }
    t.screen_mut().scroll(Scroll::Top);
    RenderState::new().update(t);
    let _ = t.snapshot();
    let _ = t.snapshot_window_tracking(1);
    if let Some(all) = t.screen().select_all() {
        let _ = t.screen().selection_string(&all, true);
    }
    let mut copy = t
        .screen()
        .clone(Point::screen(0, 0), Some(Point::screen(0, 0)));
    copy.cursor_absolute(t.cols() - 1, 0);
    t.screen_mut().scroll(Scroll::Active);
}

fn tick(t: &mut Terminal, now: u64) {
    t.screen_mut().kitty_images.animation_tick(now);
}

fn exercise(data: &[u8]) {
    if let Ok(s) = State::decode(data) {
        if let Ok(mut stream) = s.resume(1 << 20) {
            read(&mut stream.handler.terminal);
            stream.feed("hi界\r\n\x1b[2J\x1b[?1049l\x1b8x\r\n\n\n\n".as_bytes());
            let (cols, rows) = (
                stream.handler.terminal.cols(),
                stream.handler.terminal.rows(),
            );
            // Pull history into the active area, then shrink without reflow.
            stream.handler.terminal.resize(cols, rows.saturating_add(3));
            corners(&mut stream);
            stream.feed(b"\x1b[?7l");
            stream.handler.terminal.resize((cols / 2).max(1), rows);
            corners(&mut stream);
            stream.feed(b"\x1b[?7h");
            stream.handler.terminal.resize(28, 5);
            stream.feed(b"more");
            tick(&mut stream.handler.terminal, 5000);
            stream.feed(b"\x1b_Ga=d,d=A\x1b\\\x1b_Ga=d,d=R,x=1,y=4294967295\x1b\\");
            let _ = State::capture_stream(&stream).and_then(|s| s.encode());
        }
    }
    let mut input = data;
    if let Ok((mut d, mut t, _)) = LiveDecoder::ready(
        &mut input,
        DecodeOptions {
            max_continuation_bytes: 1 << 20,
            compress_history: data.len() % 2 == 0,
            ..Default::default()
        },
    ) {
        t.index();
        let choice = data.iter().fold(0u8, |a, b| a.wrapping_add(*b)) % 4;
        let mut n = 0;
        while let Ok(Some(_)) = d.advance(&mut input, &mut t) {
            t.print(65);
            tick(&mut t, n * 1000);
            n += 1;
            // Later history is dropped after a change of width, not of height.
            match choice {
                1 => t.resize(t.cols(), t.rows().saturating_add(1).min(200)),
                2 if n == 2 => t.resize((t.cols() / 2).max(1), t.rows()),
                3 if n == 2 => t.full_reset(),
                _ => {}
            }
        }
        t.resize(t.cols(), t.rows().saturating_add(2));
        read(&mut t);
        let mut stream = Stream::new(TerminalHandler::new(t));
        corners(&mut stream);
        let _ = State::capture(&stream.handler.terminal).encode();
    }
}

fuzz_target!(|data: &[u8]| {
    exercise(data);
    if data.len() < 20 {
        return;
    }
    let mut bytes = data.to_vec();
    bytes[..10].copy_from_slice(b"GHOSTSNP\x01\x00");
    let mut tail = &mut bytes[10..];
    while tail.len() >= 10 {
        let len = u32::from_le_bytes(tail[2..6].try_into().unwrap()) as usize;
        if len > tail.len() - 10 {
            break;
        }
        let mut crc = !0u32;
        for b in tail[..6].iter().chain(&tail[10..10 + len]) {
            crc ^= u32::from(*b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 == 1 { 0x82f63b78 } else { 0 };
            }
        }
        tail[6..10].copy_from_slice(&(!crc).to_le_bytes());
        tail = &mut tail[10 + len..];
    }
    exercise(&bytes);
});
