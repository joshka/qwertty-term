//! The sets of cases that are compared with the reference.

use std::fs;
use std::path::{Path, PathBuf};

use crate::case::{Case, Step};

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

/// Parse `input.esc`. `\{resize COLSxROWS}` resizes the grid and `\{write}` starts a new write.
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
        } else {
            assert_eq!(command, "write", "unknown corpus command");
        }
        if !rest.is_empty() {
            steps.push(Step::Feed(crate::decode_escaped_stream(rest)));
        }
    }
    steps
}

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
    let mut out = Vec::new();
    for parser in ["stream", "parser", "osc"] {
        for kind in kinds {
            let dir = format!("{parser}-{kind}");
            let Ok(entries) = fs::read_dir(root.join(&dir)) else {
                continue;
            };
            let mut paths: Vec<_> = entries
                .map(|entry| entry.expect("read fuzz corpus entry").path())
                .filter(|path| path.is_file())
                .collect();
            paths.sort();
            for path in paths {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let bytes = fs::read(&path).expect("read fuzz input");
                out.push((format!("{dir}/{name}"), Case::feed(80, 24, bytes)));
            }
        }
    }
    (!out.is_empty()).then_some(out)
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
