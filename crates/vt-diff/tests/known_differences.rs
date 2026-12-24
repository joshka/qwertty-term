//! Compare the Rust engine with libghostty-vt. Known differences are listed in `baseline/`; a
//! test fails only for a new one. See the crate README for how to read a failure.

#![cfg(feature = "reference")]

use std::collections::{BTreeMap, BTreeSet};

use vt_diff::ratchet::{check_counts, check_named};
use vt_diff::suites::{corpus, fuzz_corpus, in_parallel};
use vt_diff::{Aspect, Case, Difference, compare, generate, shrink};

/// Compare named cases and fail with a report for each new difference.
fn check_cases(suite: &str, cases: &[(String, Case)]) {
    let results = in_parallel(cases.len(), |i| compare(&cases[i].1));
    let found: BTreeSet<_> = results
        .iter()
        .zip(cases)
        .flat_map(|(differences, (name, _))| differences.iter().map(|d| (d.aspect, name.clone())))
        .collect();
    let Err(new) = check_named(suite, &found) else {
        return;
    };
    let mut report = format!("{suite}: {} new differences\n", new.len());
    for (aspect, name) in new.iter().take(10) {
        let i = cases.iter().position(|(n, _)| n == name).expect("case");
        let difference = results[i].iter().find(|d| d.aspect == *aspect);
        report.push_str(&format!("\n{name}\n"));
        report.push_str(&difference.expect("difference").describe());
    }
    panic!("{report}");
}

/// Compare generated cases and fail with shrunk examples for each aspect whose count rose.
fn check_generated(suite: &str, count: u32, case: impl Fn(u32) -> Case + Sync) {
    let results = in_parallel(count as usize, |i| compare(&case(i as u32)));
    let mut found = BTreeMap::new();
    for difference in results.iter().flatten() {
        *found.entry(difference.aspect).or_default() += 1;
    }
    let Err(new) = check_counts(suite, &found) else {
        return;
    };
    let mut report = format!("{suite}: more cases differ than in the baseline\n");
    for (aspect, change) in new {
        report.push_str(&format!("\n{aspect} ({} lane): {change}\n", aspect.lane()));
        let differs = |i: &usize| results[*i].iter().any(|d| d.aspect == aspect);
        for i in (0..results.len()).filter(differs).take(3) {
            let (case, difference) = shrink_for(&case(i as u32), aspect);
            report.push_str(&format!("case {i}: {}\n", case.describe()));
            report.push_str(&difference.describe());
        }
    }
    report.push_str("\nTo group every failing case by cause, run the `triage` example.\n");
    panic!("{report}");
}

fn shrink_for(case: &Case, aspect: Aspect) -> (Case, Difference) {
    let find = |case: &Case| compare(case).into_iter().find(|d| d.aspect == aspect);
    let case = shrink(case, |case| find(case).is_some());
    let difference = find(&case).expect("a shrunk case still differs");
    (case, difference)
}

/// How much longer to run than by default.
fn scale() -> u32 {
    match std::env::var("VT_DIFF_SCALE") {
        Ok(n) => n.parse().expect("VT_DIFF_SCALE is a number"),
        Err(_) => 1,
    }
}

#[test]
fn corpus_cases() {
    let cases = corpus();
    assert!(cases.len() > 180, "only {} corpus cases", cases.len());
    check_cases("corpus", &cases);
}

#[test]
fn fuzz_inputs() {
    let cases = fuzz_corpus(false).expect("a libghostty-vt 1.1.0 checkout has the fuzz corpus");
    check_cases("fuzz", &cases);
}

/// About 3,900 minimized inputs, too many to list by name.
#[test]
fn fuzz_inputs_all() {
    let cases = fuzz_corpus(true).expect("a libghostty-vt 1.1.0 checkout has the fuzz corpus");
    check_generated("fuzz-all", cases.len() as u32, |i| {
        generate::split_sequences(&cases[i as usize].1)
    });
}

#[test]
fn generated_base() {
    check_generated("generated-base", 20_000, generate::base_case);
}

#[test]
fn generated_wide() {
    check_generated("generated-wide", 10_000, generate::wide_case);
}

/// A sweep of new cases, `VT_DIFF_SCALE` times as many as the default. The baseline has no counts
/// for these, so this reports how many differ and what they look like.
#[test]
#[ignore = "for looking for new differences, not for a gate"]
fn generated_long() {
    let first = 10_000;
    check_generated("generated-long", 100_000 * scale(), |i| {
        generate::wide_case(first + i)
    });
}

/// Where a write ends must not change the result. What each update of the render state said had
/// changed is left out, because there is one update per write.
#[test]
fn writes_can_be_split_or_joined() {
    let failures: Vec<_> = in_parallel(5_000, |i| {
        let case = generate::wide_case(i as u32);
        let whole = vt_diff::run_rust(&case).ok()?;
        for other in [
            generate::split_writes(&case, i as u32),
            generate::join_writes(&case),
        ] {
            let differences = whole.differences(&vt_diff::run_rust(&other).ok()?);
            // These depend on when the render state updates, which is after every write. `Render`
            // is here because 1.1.0 does not mark a row dirty for a combining character that
            // arrives in a later write than its base, so the render state keeps the old cell.
            let per_write = [Aspect::Dirty, Aspect::RowIds, Aspect::Render];
            let real = differences.iter().find(|d| !per_write.contains(&d.aspect));
            if let Some(difference) = real {
                return Some(format!(
                    "case {i}: {}\n{}",
                    case.describe(),
                    difference.describe()
                ));
            }
        }
        None
    })
    .into_iter()
    .flatten()
    .collect();
    assert!(
        failures.is_empty(),
        "{} cases depend on how writes are split:\n{}",
        failures.len(),
        failures.iter().take(3).cloned().collect::<String>()
    );
}

/// The comparison sees real content, not two empty dumps.
#[test]
fn comparison_sees_content() {
    use vt_diff::Engine;
    let case = Case::feed(8, 4, "\x1b[1mab\x1b[6n");
    let state = vt_diff::ReferenceTerminal::run(&case);
    assert_eq!(state.get(Aspect::Cells), Some("0 0:a[bold] 1:b[bold]\n"));
    assert_eq!(state.get(Aspect::Reply), Some("\n\\e[1;3R"));
    assert_eq!(state.get(Aspect::Cursor), Some("row 0 col 2 wrap false"));
}
