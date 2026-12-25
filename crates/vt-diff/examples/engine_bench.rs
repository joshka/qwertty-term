//! Compares the speed of this engine with libghostty's, without a window.
//!
//! Takes a directory with a `<name>.benchmark` file, and optionally a `<name>.setup` file, for each
//! suite. Both engines get the setup once, and then the benchmark in 64 KiB writes, in turns.
//! `scripts/bench-engine.py` makes the files from vtebench's own benchmarks and runs this.
//!
//! Prints the median time per MiB of each engine, and the ratios of time, instructions and cycles.
//! Below 1 means that this engine takes less. Instructions hardly change on a busy computer.

use std::ffi::c_void;
use std::time::Instant;

use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};
use vt_diff::ffi;

const COLS: u16 = 80;
const ROWS: u16 = 24;
const SCROLLBACK: usize = 10_000_000;
const CHUNK: usize = 64 * 1024;
const MIB: f64 = 1024.0 * 1024.0;

/// What one run took: seconds, instructions and cycles.
type Cost = [f64; 3];

/// The instructions and cycles of this process so far.
fn counters() -> [u64; 2] {
    // SAFETY: the struct is plain integers, and has the layout that this flavor writes.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let result =
            libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        assert_eq!(result, 0);
        [info.ri_instructions, info.ri_cycles]
    }
}

fn measure(run: impl FnOnce()) -> Cost {
    let before = counters();
    let start = Instant::now();
    run();
    let time = start.elapsed().as_secs_f64();
    let after = counters();
    [
        time,
        (after[0] - before[0]) as f64,
        (after[1] - before[1]) as f64,
    ]
}

struct Reference(ffi::GhosttyTerminal);

impl Reference {
    fn new() -> Self {
        let mut handle = std::ptr::null_mut();
        // SAFETY: the pointers are valid for the calls.
        unsafe {
            assert_eq!(
                ffi::ghostty_terminal_new(std::ptr::null(), &mut handle, COLS, ROWS),
                0
            );
            let bytes = SCROLLBACK;
            ffi::ghostty_terminal_set(
                handle,
                ffi::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                (&raw const bytes).cast::<c_void>(),
            );
        }
        Self(handle)
    }

    fn feed(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(CHUNK) {
            // SAFETY: the terminal is live, and the chunk is valid for its length.
            unsafe { ffi::ghostty_terminal_vt_write(self.0, chunk.as_ptr(), chunk.len()) };
        }
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        // SAFETY: nothing uses the terminal after this.
        unsafe { ffi::ghostty_terminal_free(self.0) };
    }
}

fn median(costs: &[Cost], which: usize) -> f64 {
    let mut values: Vec<f64> = costs.iter().map(|cost| cost[which]).collect();
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn main() {
    let rounds: usize = std::env::var("ROUNDS").map_or(15, |n| n.parse().unwrap());
    println!("| suite | this, ms/MiB | libghostty, ms/MiB | time | instructions | cycles |");
    println!("| --- | --- | --- | --- | --- | --- |");
    let dir = std::env::args_os().nth(1).expect("a directory");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|name| name == "benchmark"))
        .collect();
    paths.sort();
    for path in paths {
        // At least 8 MiB for each sample, so that it takes some milliseconds.
        let input = std::fs::read(&path).unwrap();
        let input = input.repeat((8 << 20) / input.len() + 1);
        let mib = input.len() as f64 / MIB;

        let terminal = Terminal::new(Options {
            cols: COLS,
            rows: ROWS,
            max_scrollback_bytes: Some(SCROLLBACK),
            ..Default::default()
        })
        .unwrap();
        let mut ours = Stream::new(TerminalHandler::new(terminal));
        let mut theirs = Reference::new();
        let setup = std::fs::read(path.with_extension("setup")).unwrap_or_default();
        for bytes in [&setup, &input] {
            ours.feed(bytes);
            theirs.feed(bytes);
        }

        let (mut a, mut b) = (Vec::new(), Vec::new());
        for round in 0..rounds {
            for turn in 0..2 {
                if (round + turn) % 2 == 0 {
                    a.push(measure(|| {
                        for chunk in input.chunks(CHUNK) {
                            ours.feed(chunk);
                        }
                    }));
                } else {
                    b.push(measure(|| theirs.feed(&input)));
                }
            }
        }
        let ratio = |which| median(&a, which) / median(&b, which);
        println!(
            "| {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} |",
            path.file_stem().unwrap().to_string_lossy(),
            median(&a, 0) * 1000.0 / mib,
            median(&b, 0) * 1000.0 / mib,
            ratio(0),
            ratio(1),
            ratio(2),
        );
    }
}
