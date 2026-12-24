//! Compare the parts of the C API that no other comparison reaches with libghostty-vt 1.1.0:
//! searching, selecting with the mouse, and the stand-alone SGR and OSC parsers.
//!
//! `sessions.rs` is compiled twice, once for each engine. A session makes random calls and writes
//! down everything they return, so both engines must write the same.
//!
//! Searches stay on small screens, so a line never wraps from one page to the next. There 1.1.0 finds
//! matches twice and this engine finds them once, on purpose. See
//! `docs/plans/vt-1.1/status/output.md`.
#![cfg(feature = "reference")]
// Each engine has its own copy.
#![allow(clippy::duplicate_mod)]

// The static library is linked for `vt_diff`.
use vt_diff as _;

mod reference;
mod rust;

/// Run `count` sessions on both engines, and describe the first few that differ.
fn compare(count: u64, reference: fn(u64) -> String, rust: fn(u64) -> String) {
    const THREADS: u64 = 4;
    let differ = |thread: u64| {
        let seeds = (thread..count).step_by(THREADS as usize);
        let texts = seeds.map(|seed| (seed, reference(seed), rust(seed)));
        texts
            .filter(|(_, reference, rust)| reference != rust)
            .collect::<Vec<_>>()
    };
    let mut different = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|n| scope.spawn(move || differ(n)))
            .collect();
        let results = threads.into_iter().map(|t| t.join().expect("no panic"));
        results.flatten().collect::<Vec<_>>()
    });
    different.sort();
    let mut report = String::new();
    for (seed, reference, rust) in different.iter().take(3) {
        let lines = || reference.lines().zip(rust.lines()).enumerate();
        let (line, (a, b)) = lines()
            .find(|(_, (a, b))| a != b)
            .unwrap_or((0, ("a different length", "")));
        report += &format!("session {seed}, line {line}:\n  1.1.0: {a}\n  Rust:  {b}\n");
    }
    let differ = different.len();
    assert!(differ == 0, "{differ} of {count} differ\n{report}");
}

#[test]
fn search() {
    compare(1_500, reference::sessions::search, rust::sessions::search);
}

#[test]
fn selection_gestures() {
    compare(4_000, reference::sessions::gesture, rust::sessions::gesture);
}

#[test]
fn sgr() {
    compare(30_000, reference::sessions::sgr, rust::sessions::sgr);
}

#[test]
fn osc() {
    compare(8_000, reference::sessions::osc, rust::sessions::osc);
}
