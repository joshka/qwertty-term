//! The sets of cases that are compared with the reference.

use std::fs;
use std::path::{Path, PathBuf};

use crate::case::{Case, Step};
use crate::ratchet::{FNV_START, fnv};
use crate::setting::Setting;

/// Every case under `corpus/`, by its path.
pub fn corpus() -> Vec<(String, Case)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
    let mut out = Vec::new();
    collect(&root, &root, &mut out);
    out
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, Case)>) {
    if dir.join("input.esc").is_file() {
        let name = dir.strip_prefix(root).expect("case is under the corpus");
        out.push((name.to_string_lossy().into_owned(), read_case(dir)));
        return;
    }
    let mut children: Vec<_> = fs::read_dir(dir)
        .expect("read corpus directory")
        .map(|entry| entry.expect("read corpus entry").path())
        .filter(|path| path.is_dir())
        .collect();
    children.sort();
    for child in children {
        collect(root, &child, out);
    }
}

/// Read a corpus case: `input.esc`, and `size.txt` with columns, rows and scrollback bytes.
fn read_case(dir: &Path) -> Case {
    let size = fs::read_to_string(dir.join("size.txt")).unwrap_or_else(|_| "80 24".to_string());
    let mut size = size.split_whitespace();
    let mut number = |default: usize| {
        size.next()
            .map_or(default, |n| n.parse().expect("number in size.txt"))
    };
    let (cols, rows, scrollback) = (number(80) as u16, number(24) as u16, number(0));
    let text = fs::read_to_string(dir.join("input.esc")).expect("read input.esc");
    Case {
        cols,
        rows,
        scrollback,
        steps: parse_steps(&text),
    }
}

/// Parse `input.esc`. `\{resize COLSxROWS}` resizes the grid, `\{set NAME VALUE}` changes an option
/// and `\{write}` starts a new write.
fn parse_steps(text: &str) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut parts = text.split("\\{");
    let first = parts.next().unwrap_or_default();
    if !first.is_empty() {
        steps.push(Step::Feed(crate::decode_escaped_stream(first)));
    }
    for part in parts {
        let (command, rest) = part.split_once('}').expect("`\\{` without `}`");
        if let Some(size) = command.strip_prefix("resize ") {
            let (cols, rows) = size.split_once('x').expect("resize COLSxROWS");
            steps.push(Step::Resize(
                cols.parse().expect("columns"),
                rows.parse().expect("rows"),
            ));
        } else if let Some(setting) = command.strip_prefix("set ") {
            steps.push(Step::Set(Setting::parse(setting)));
        } else {
            assert_eq!(command, "write", "unknown corpus command");
        }
        if !rest.is_empty() {
            steps.push(Step::Feed(crate::decode_escaped_stream(rest)));
        }
    }
    steps
}

/// Directory, number of inputs and hash of their names and contents, so that a missing input fails
/// instead of looking like a fixed one.
const FUZZ_INPUTS: &[(&str, usize, u64)] = &[
    ("stream-initial", 24, 0x224d_94ad_0940_20c8),
    ("stream-cmin", 3_271, 0x8863_e62c_23c1_0fd9),
    ("parser-initial", 50, 0xe652_25f8_e3ae_856e),
    ("parser-cmin", 616, 0x64d5_8209_e4b5_5a16),
    ("osc-initial", 20, 0x093a_e0e9_96f0_a61f),
    ("osc-cmin", 20, 0x093a_e0e9_96f0_a61f),
];

/// The fuzzing corpus that ships with Ghostty, by path. `None` if there is no checkout.
///
/// Looks in `$GHOSTTY_FUZZ_CORPUS_DIR`, then in `~/local/ghostty-vt-1.1.0`. With `all`, includes
/// the few thousand minimized inputs as well as the hand-written ones.
pub fn fuzz_corpus(all: bool) -> Option<Vec<(String, Case)>> {
    let root = match std::env::var_os("GHOSTTY_FUZZ_CORPUS_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?)
            .join("local/ghostty-vt-1.1.0/test/fuzz-libghostty/corpus"),
    };
    let kinds: &[&str] = if all {
        &["initial", "cmin"]
    } else {
        &["initial"]
    };
    if !root.is_dir() {
        return None;
    }
    let mut out = Vec::new();
    for parser in ["stream", "parser", "osc"] {
        for kind in kinds {
            let dir = format!("{parser}-{kind}");
            let entries = fs::read_dir(root.join(&dir)).expect("read fuzz corpus directory");
            let mut hash = FNV_START;
            let start = out.len();
            let mut paths: Vec<_> = entries
                .map(|entry| entry.expect("read fuzz corpus entry").path())
                .filter(|path| path.is_file())
                .collect();
            paths.sort();
            for path in paths {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let bytes = fs::read(&path).expect("read fuzz input");
                hash = fnv(fnv(hash, name.as_bytes()), &bytes);
                out.push((format!("{dir}/{name}"), Case::feed(80, 24, bytes)));
            }
            let found = (dir.as_str(), out.len() - start, hash);
            assert!(
                FUZZ_INPUTS.contains(&found),
                "fuzz inputs are not those of vt-1.1.0: {found:x?}"
            );
        }
    }
    Some(out)
}

/// Run `f` for every index below `count` on several threads, and return the results in order.
pub fn in_parallel<T: Send>(count: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let mut results: Vec<(usize, T)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut results = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= count {
                            return results;
                        }
                        results.push((i, f(i)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("comparison thread"))
            .collect()
    });
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_corpus_commands() {
        assert_eq!(
            parse_steps("a\\{resize 5x3}b\\{write}\\e[H"),
            [
                Step::Feed(b"a".to_vec()),
                Step::Resize(5, 3),
                Step::Feed(b"b".to_vec()),
                Step::Feed(b"\x1b[H".to_vec()),
            ]
        );
    }
}
