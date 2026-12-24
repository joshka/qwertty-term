//! Compare where a write stops with libghostty-vt's `ghostty_terminal_vt_write_until`.

#![cfg(feature = "reference")]

use vt_diff::suites::{corpus, fuzz_corpus, in_parallel};
use vt_diff::{
    Case, Oracle, ReferenceTerminal, RustTerminal, Step, WriteStop, encode_escaped_stream, generate,
};

const GROUND: u32 = 1;
const ALL: u32 = 0x7f;

/// Write `input` in pieces of up to `piece` bytes, stopping at every boundary in `wanted`.
fn stops(
    input: &[u8],
    piece: usize,
    wanted: u32,
    mut write: impl FnMut(&[u8], u32) -> WriteStop,
) -> Vec<WriteStop> {
    let mut stops = Vec::new();
    for mut rest in input.chunks(piece) {
        while !rest.is_empty() {
            let mut stop = write(rest, wanted);
            stops.push(stop);
            if stop.consumed == 0 {
                // Already at ground, so take one byte to get past it.
                stop = write(
                    &rest[..1],
                    if wanted == GROUND {
                        2
                    } else {
                        wanted & !GROUND
                    },
                );
                stops.push(stop);
                assert_eq!(stop.consumed, 1, "a write that does not wait for ground");
            }
            rest = &rest[stop.consumed..];
        }
    }
    stops
}

/// Run one input on both engines and describe the first stop that differs.
fn compare(name: &str, input: &[u8], piece: usize, wanted: u32) -> (usize, Option<String>) {
    let mut reference = ReferenceTerminal::new(80, 24);
    let mut rust = RustTerminal::new(80, 24);
    let theirs = stops(input, piece, wanted, |bytes, wanted| {
        reference.feed_until(bytes, wanted)
    });
    let ours = stops(input, piece, wanted, |bytes, wanted| {
        rust.feed_until(bytes, wanted)
    });
    // Being at ground is reported for every plain byte, so count only the starts and ends of strings.
    let reached = theirs.iter().filter(|s| s.reached & !GROUND != 0).count();
    let mut problem = None;
    if ours != theirs {
        let at = (0..).find(|&i| ours.get(i) != theirs.get(i)).unwrap_or(0);
        let start: usize = theirs[..at.min(theirs.len())]
            .iter()
            .map(|stop| stop.consumed)
            .sum();
        let near = &input[start.saturating_sub(24)..(start + 24).min(input.len())];
        problem = Some(format!(
            "stop {at}, near \"{}\"\n  reference {:?}\n  rust      {:?}",
            encode_escaped_stream(near),
            theirs.get(at),
            ours.get(at)
        ));
    } else if reference.text() != rust.text() || reference.cursor() != rust.cursor() {
        problem = Some("the screens differ at the end".to_string());
    }
    let problem =
        problem.map(|p| format!("{name}, pieces of {piece}, boundaries {wanted:#x}: {p}"));
    (reached, problem)
}

fn bytes(case: &Case) -> Vec<u8> {
    let mut out = Vec::new();
    for step in &case.steps {
        if let Step::Feed(bytes) = step {
            out.extend_from_slice(bytes);
        }
    }
    out
}

#[test]
fn writes_stop_at_the_same_boundaries() {
    let mut inputs: Vec<(String, Vec<u8>)> = fuzz_corpus(true)
        .expect("a libghostty-vt 1.1.0 checkout has the fuzz corpus")
        .into_iter()
        .chain(corpus())
        .map(|(name, case)| (name, bytes(&case)))
        .collect();
    inputs.extend((0..2_000).map(|i| (format!("wide {i}"), bytes(&generate::wide_case(i)))));
    let results = in_parallel(inputs.len(), |i| {
        let (name, input) = &inputs[i];
        // Everything at once, then one kind of boundary and a small piece size, by turns.
        let single = 1 << (i % 7);
        [
            (usize::MAX, ALL),
            (usize::MAX, ALL & !GROUND),
            (1 + i % 5, single),
            (3, ALL),
        ]
        .map(|(piece, wanted)| compare(name, input, piece, wanted))
    });
    let reached: usize = results.iter().flatten().map(|(reached, _)| reached).sum();
    assert!(
        reached > 100_000,
        "only {reached} strings, so this proves little"
    );
    let problems: Vec<_> = results
        .iter()
        .flatten()
        .filter_map(|r| r.1.as_ref())
        .collect();
    assert!(
        problems.is_empty(),
        "{} of {} runs differ:\n{}",
        problems.len(),
        results.len() * 4,
        problems
            .iter()
            .take(6)
            .map(|p| format!("{p}\n"))
            .collect::<String>()
    );
    eprintln!(
        "{reached} starts and ends of strings agree in {} runs",
        results.len() * 4
    );
}
