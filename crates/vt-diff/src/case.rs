//! A test case: a grid size and the steps to run on both engines.

use std::sync::Arc;

use crate::setting::Setting;
use crate::state::{Aspect, State};

/// One step of a [`Case`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Feed these bytes in one write.
    Feed(Vec<u8>),
    /// Resize the grid.
    Resize(u16, u16),
    /// Change an option, as an embedder does.
    Set(Setting),
    /// Replace the terminal with one restored from this snapshot.
    Restore(Restore),
    /// Read up to this many more records of a live restore.
    Advance(u32),
    /// Compress history: one bounded step, or all of it.
    Compress { full: bool },
}

/// A snapshot to restore, and how.
#[derive(Clone, PartialEq, Eq)]
pub struct Restore {
    /// From either engine.
    pub bytes: Arc<[u8]>,
    /// Restore only what shows, and leave the rest to [`Step::Advance`].
    pub live: bool,
    /// Compress history as it arrives. Only for a live restore.
    pub compress: bool,
}

impl std::fmt::Debug for Restore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&Step::Restore(self.clone()).to_string())
    }
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Feed(bytes) => f.write_str(&crate::encode_escaped_stream(bytes)),
            Step::Resize(cols, rows) => write!(f, "\\{{resize {cols}x{rows}}}"),
            Step::Set(setting) => write!(f, "{setting}"),
            Step::Restore(r) => {
                let live = if r.live { " live" } else { "" };
                let compress = if r.compress { " compressed" } else { "" };
                write!(f, "\\{{restore {} bytes{live}{compress}}}", r.bytes.len())
            }
            Step::Advance(n) => write!(f, "\\{{advance {n}}}"),
            Step::Compress { full: true } => f.write_str("\\{compress all}"),
            Step::Compress { full: false } => f.write_str("\\{compress}"),
        }
    }
}

/// Input for both engines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    /// Starting columns.
    pub cols: u16,
    /// Starting rows.
    pub rows: u16,
    /// Scrollback budget in bytes.
    pub scrollback: usize,
    /// What to do, in order.
    pub steps: Vec<Step>,
}

impl Case {
    /// A case that feeds `input` once, without scrollback.
    pub fn feed(cols: u16, rows: u16, input: impl Into<Vec<u8>>) -> Self {
        Self {
            cols,
            rows,
            scrollback: 0,
            steps: vec![Step::Feed(input.into())],
        }
    }

    /// The case as a grid size and the text of a corpus `input.esc` file.
    pub fn describe(&self) -> String {
        let mut out = format!("{} {}", self.cols, self.rows);
        if self.scrollback > 0 {
            out.push_str(&format!(" {}", self.scrollback));
        }
        out.push_str(" | ");
        for step in &self.steps {
            out.push_str(&step.to_string());
        }
        out
    }
}

/// Where a write stopped, with the numbers that the C API uses. Fields that do not apply are zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteStop {
    /// Bytes consumed, which is all of them if no boundary was reached.
    pub consumed: usize,
    /// Boundaries reached.
    pub reached: u32,
    /// Kind of string that started or ended.
    pub kind: u32,
    /// How it started.
    pub introducer: u32,
    /// How it ended.
    pub end: u32,
    /// The byte that started or ended it.
    pub byte: u8,
}

/// An engine that can run a [`Case`].
pub trait Engine {
    /// Run every step on a new terminal, updating a render state after each, and capture both.
    fn run(case: &Case) -> State;

    /// Run every step, updating a render state after each, for the log messages that it causes.
    fn replay(case: &Case);

    /// Run every step, and return a 1.1 snapshot with any unfinished input.
    fn save(case: &Case) -> Vec<u8>;
}

/// One aspect on which the engines disagree.
#[derive(Debug, Clone)]
pub struct Difference {
    /// What differs.
    pub aspect: Aspect,
    /// The reference's value.
    pub reference: String,
    /// The Rust engine's value, or its panic message.
    pub rust: String,
}

impl Difference {
    /// The lines that differ, for a report.
    pub fn describe(&self) -> String {
        const MAX_LINES: usize = 12;
        let reference: Vec<_> = self.reference.split('\n').collect();
        let rust: Vec<_> = self.rust.split('\n').collect();
        let mut out = format!("  {} ({} lane)\n", self.aspect, self.aspect.lane());
        let mut shown = 0;
        let mut hidden = 0;
        for i in 0..reference.len().max(rust.len()) {
            let (a, b) = (reference.get(i), rust.get(i));
            if a == b {
                continue;
            }
            if shown == MAX_LINES {
                hidden += 1;
                continue;
            }
            shown += 1;
            let line = |v: Option<&&str>| v.map_or("(no line)".to_string(), |s| format!("{s:?}"));
            out.push_str(&format!("    {i}: reference {}\n", line(a)));
            out.push_str(&format!("    {i}: rust      {}\n", line(b)));
        }
        if hidden > 0 {
            out.push_str(&format!("    ... and {hidden} more lines\n"));
        }
        out
    }
}

/// Run `case` on both engines and list what differs. A panic in the Rust engine is reported as
/// [`Aspect::Panic`] and hides everything else.
#[cfg(feature = "reference")]
pub fn compare(case: &Case) -> Vec<Difference> {
    let reference = crate::ReferenceTerminal::run(case);
    match run_rust(case) {
        Ok(rust) => {
            let mut differences = reference.differences(&rust);
            if case.steps.iter().any(|s| matches!(s, Step::Restore(_))) {
                crate::restored::remove_expected(&mut differences);
            }
            differences
        }
        Err(message) => vec![Difference {
            aspect: Aspect::Panic,
            reference: String::new(),
            rust: message,
        }],
    }
}

/// Run `case` on the Rust engine, returning the message if it panics.
pub fn run_rust(case: &Case) -> Result<State, String> {
    use std::cell::Cell;
    use std::sync::Once;
    thread_local!(static QUIET: Cell<bool> = const { Cell::new(false) });
    static HOOK: Once = Once::new();
    // The panic is returned, so printing it as well would only bury the report.
    HOOK.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET.get() {
                default(info);
            }
        }));
    });
    QUIET.set(true);
    let result = std::panic::catch_unwind(|| crate::RustTerminal::run(case));
    QUIET.set(false);
    result.map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic without a message".to_string())
    })
}

/// Remove steps from `case` while `still_fails` holds, until none can be removed.
pub fn shrink(case: &Case, still_fails: impl Fn(&Case) -> bool) -> Case {
    let mut best = case.clone();
    let mut size = best.steps.len().div_ceil(2);
    while size > 0 {
        let mut start = 0;
        let mut removed = false;
        while start < best.steps.len() {
            let mut next = best.clone();
            next.steps
                .drain(start..(start + size).min(best.steps.len()));
            if still_fails(&next) {
                best = next;
                removed = true;
            } else {
                start += size;
            }
        }
        if size > 1 {
            size = size.div_ceil(2);
        } else if !removed {
            size = 0;
        }
    }
    best
}
