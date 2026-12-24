//! Known differences, checked in so that only new ones fail.
//!
//! `baseline/<suite>.tsv` records what differs from the reference today. A suite passes while it
//! has no difference beyond its baseline, and the baseline is only ever meant to shrink.
//!
//! `VT_DIFF_UPDATE=1` rewrites a baseline after differences were fixed. It never adds one;
//! `VT_DIFF_UPDATE=accept-new` does, for when a suite gains cases or compares more.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use crate::state::Aspect;

const HEADER: &str = "# Known differences from the reference. Only remove lines or lower counts.\n\
                      # To update after a fix: VT_DIFF_UPDATE=1 cargo test -p vt-diff --features reference\n";

fn path(suite: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("baseline")
        .join(format!("{suite}.tsv"))
}

fn read(suite: &str) -> Vec<(String, String)> {
    let text = fs::read_to_string(path(suite)).unwrap_or_default();
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\t');
            let aspect = fields.next().unwrap_or_default().to_string();
            let _lane = fields.next();
            (aspect, fields.next().unwrap_or_default().to_string())
        })
        .collect()
}

fn write(suite: &str, rows: impl Iterator<Item = (Aspect, String)>) {
    let mut text = format!("{HEADER}# aspect\tlane\t{suite}\n");
    for (aspect, value) in rows {
        text.push_str(&format!("{aspect}\t{}\t{value}\n", aspect.lane()));
    }
    fs::write(path(suite), text).expect("write baseline");
}

fn update_mode() -> Option<bool> {
    match std::env::var("VT_DIFF_UPDATE").as_deref() {
        Ok("1") => Some(false),
        Ok("accept-new") => Some(true),
        Ok(other) => panic!("VT_DIFF_UPDATE must be 1 or accept-new, not {other:?}"),
        Err(_) => None,
    }
}

/// Check a suite of named cases. Returns the differences that are not in the baseline.
pub fn check_named(
    suite: &str,
    found: &BTreeSet<(Aspect, String)>,
) -> Result<(), Vec<(Aspect, String)>> {
    let known: BTreeSet<_> = read(suite).into_iter().collect();
    let is_known =
        |(aspect, case): &(Aspect, String)| known.contains(&(aspect.name().into(), case.clone()));
    let new: Vec<_> = found.iter().filter(|f| !is_known(f)).cloned().collect();
    let fixed = known.len() + new.len() - found.len();
    eprintln!(
        "{suite}: {} differences, {} known, {} new, {fixed} fixed",
        found.len(),
        known.len(),
        new.len()
    );
    finish(suite, new, fixed, |accept| {
        let keep = found.iter().filter(|f| accept || is_known(f)).cloned();
        write(suite, keep);
    })
}

/// Check a suite of generated cases, where only the number of differences per aspect is stable.
/// Returns the aspects whose count rose, with the old and new counts.
pub fn check_counts(
    suite: &str,
    found: &BTreeMap<Aspect, usize>,
) -> Result<(), Vec<(Aspect, String)>> {
    let known: BTreeMap<String, usize> = read(suite)
        .into_iter()
        .map(|(aspect, n)| (aspect, n.parse().expect("baseline count")))
        .collect();
    let mut new = Vec::new();
    let mut fixed = 0;
    for &aspect in Aspect::ALL {
        let now = found.get(&aspect).copied().unwrap_or(0);
        let was = known.get(aspect.name()).copied().unwrap_or(0);
        if now != was {
            eprintln!("{suite}: {aspect} {was} -> {now}");
        }
        if now > was {
            new.push((aspect, format!("{was} -> {now}")));
        }
        fixed += was.saturating_sub(now);
    }
    finish(suite, new, fixed, |accept| {
        let rows = Aspect::ALL.iter().filter_map(|&aspect| {
            let now = found.get(&aspect).copied().unwrap_or(0);
            let was = known.get(aspect.name()).copied().unwrap_or(0);
            let n = if accept { now } else { now.min(was) };
            (n > 0).then(|| (aspect, n.to_string()))
        });
        write(suite, rows);
    })
}

fn finish(
    suite: &str,
    new: Vec<(Aspect, String)>,
    fixed: usize,
    update: impl Fn(bool),
) -> Result<(), Vec<(Aspect, String)>> {
    match update_mode() {
        Some(accept_new) => {
            update(accept_new);
            if accept_new {
                return Ok(());
            }
        }
        None if fixed > 0 => {
            eprintln!("{suite}: {fixed} fixed; run again with VT_DIFF_UPDATE=1 to keep them fixed");
        }
        None => {}
    }
    if new.is_empty() { Ok(()) } else { Err(new) }
}
