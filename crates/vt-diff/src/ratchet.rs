//! Known differences, checked in so that only new ones fail.
//!
//! `baseline/<suite>.tsv` lists every case that differs from the reference today, with a
//! fingerprint of what each engine produced. A suite fails if a case differs that is not listed, or
//! if a listed one now differs in another way. Fixing one case can therefore not hide breaking
//! another.
//!
//! `VT_DIFF_UPDATE=1` removes the cases that no longer differ. It never adds or changes one;
//! `VT_DIFF_UPDATE=accept-new` does, for when a suite gains cases or compares more.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::case::Difference;
use crate::state::Aspect;

const HEADER: &str = "\
# Cases that differ from the reference. Lines should only ever be removed.
# To update after a fix: VT_DIFF_UPDATE=1 cargo test -p vt-diff --release --features reference
# aspect\tlane\tfingerprint\tcase
";

/// What differs in a suite: an aspect and case, and the fingerprint of the difference.
pub type Found = BTreeMap<(Aspect, String), String>;

/// A difference that the baseline does not allow.
#[derive(Debug)]
pub struct New {
    /// What differs.
    pub aspect: Aspect,
    /// The case it differs for.
    pub case: String,
    /// Whether the case is listed but used to differ in another way.
    pub changed: bool,
}

/// A short hash of what both engines produced.
pub fn fingerprint(difference: &Difference) -> String {
    let hash = fnv(fnv(FNV_START, difference.reference.as_bytes()), &[0xff]);
    format!("{:016x}", fnv(hash, difference.rust.as_bytes()))
}

pub(crate) const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

pub(crate) fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn path(suite: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("baseline")
        .join(format!("{suite}.tsv"))
}

fn read(suite: &str) -> Found {
    let text = fs::read_to_string(path(suite)).unwrap_or_default();
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let [name, _lane, fingerprint, case] = fields[..] else {
                panic!("{suite}.tsv: expected four columns: {line:?}");
            };
            let aspect = Aspect::ALL.iter().find(|a| a.name() == name);
            let aspect = *aspect.unwrap_or_else(|| panic!("{suite}.tsv: unknown aspect {name}"));
            ((aspect, case.to_string()), fingerprint.to_string())
        })
        .collect()
}

fn write(suite: &str, rows: &Found) {
    let mut text = HEADER.to_string();
    for ((aspect, case), fingerprint) in rows {
        text.push_str(&format!(
            "{aspect}\t{}\t{fingerprint}\t{case}\n",
            aspect.lane()
        ));
    }
    fs::write(path(suite), text).expect("write baseline");
}

/// Check a suite against its baseline, updating it if asked. Returns what it does not allow.
pub fn check(suite: &str, found: &Found) -> Result<(), Vec<New>> {
    let known = read(suite);
    let (keep, new) = compare(&known, found);
    let fixed = known.keys().filter(|key| !found.contains_key(key)).count();
    for &aspect in Aspect::ALL {
        let count = |rows: &Found| rows.keys().filter(|(a, _)| *a == aspect).count();
        let (was, now) = (count(&known), count(found));
        if was != now {
            eprintln!("{suite}: {aspect} {was} -> {now}");
        }
    }
    eprintln!(
        "{suite}: {} differences, {} new or changed, {fixed} fixed",
        found.len(),
        new.len()
    );
    match std::env::var("VT_DIFF_UPDATE").as_deref() {
        Ok("1") => write(suite, &keep),
        Ok("accept-new") => {
            write(suite, found);
            return Ok(());
        }
        Ok(other) => panic!("VT_DIFF_UPDATE must be 1 or accept-new, not {other:?}"),
        Err(_) if fixed > 0 => {
            eprintln!("{suite}: run again with VT_DIFF_UPDATE=1 to keep them fixed");
        }
        Err(_) => {}
    }
    if new.is_empty() { Ok(()) } else { Err(new) }
}

/// The known rows that still differ, and what is new.
fn compare(known: &Found, found: &Found) -> (Found, Vec<New>) {
    let mut keep = known.clone();
    keep.retain(|key, _| found.contains_key(key));
    let new = found
        .iter()
        .filter(|(key, fingerprint)| known.get(key) != Some(fingerprint))
        .map(|((aspect, case), _)| New {
            aspect: *aspect,
            case: case.clone(),
            changed: known.contains_key(&(*aspect, case.clone())),
        })
        .collect();
    (keep, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(rows: &[(&str, &str)]) -> Found {
        rows.iter()
            .map(|(case, print)| ((Aspect::Reply, case.to_string()), print.to_string()))
            .collect()
    }

    #[test]
    fn fixing_cases_does_not_hide_a_new_one() {
        let known = rows(&[("1", "a"), ("2", "b"), ("3", "c")]);
        let (keep, new) = compare(&known, &rows(&[("3", "c"), ("4", "d")]));
        assert_eq!(keep, rows(&[("3", "c")]));
        assert_eq!(new.len(), 1);
        assert_eq!((new[0].case.as_str(), new[0].changed), ("4", false));
    }

    #[test]
    fn a_known_case_must_differ_in_the_same_way() {
        let known = rows(&[("1", "a")]);
        let (keep, new) = compare(&known, &rows(&[("1", "z")]));
        assert_eq!(keep, known);
        assert!(new[0].changed);
    }
}
