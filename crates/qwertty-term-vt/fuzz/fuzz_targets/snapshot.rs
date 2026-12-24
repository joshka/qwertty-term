//! Exercise the raw transport, then repair checksums to reach record internals.
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwertty_term_vt::snapshot_format::{DecodeOptions, LiveDecoder, State};

fn exercise(data: &[u8]) {
    if let Ok(s) = State::decode(data) {
        if let Ok(mut stream) = s.resume(1 << 20) {
            stream.feed("hi界\r\n\x1b[2J\x1b[?1049l\x1b8x\r\n\n\n\n".as_bytes());
            stream.handler.terminal.resize(28, 5);
            stream.feed(b"more");
            let _ = State::capture_stream(&stream).and_then(|s| s.encode());
        }
    }
    let mut input = data;
    if let Ok((mut d, mut t, _)) = LiveDecoder::ready(
        &mut input,
        DecodeOptions {
            max_continuation_bytes: 1 << 20,
            ..Default::default()
        },
    ) {
        t.index();
        while let Ok(Some(_)) = d.advance(&mut input, &mut t) {
            t.print(65);
        }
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
