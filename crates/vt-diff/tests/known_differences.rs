//! Compare the Rust engine with libghostty-vt. Known differences are listed in `baseline/`; a
//! test fails only for a new one. See the crate README for how to read a failure.

#![cfg(feature = "reference")]

use vt_diff::ratchet::{Found, check, fingerprint};
use vt_diff::suites::{corpus, fuzz_corpus, in_parallel};
use vt_diff::{Aspect, Case, Difference, Step, compare, generate, shrink};

/// Compare cases and fail with shrunk examples of what the baseline does not allow.
fn check_suite(suite: &str, count: usize, case: impl Fn(usize) -> (String, Case) + Sync) {
    let results = in_parallel(count, |i| {
        let (name, case) = case(i);
        let differences: Vec<_> = compare(&case)
            .iter()
            .map(|d| (d.aspect, fingerprint(d)))
            .collect();
        (name, differences)
    });
    let mut found = Found::new();
    let mut index = std::collections::BTreeMap::new();
    for (i, (name, differences)) in results.into_iter().enumerate() {
        for (aspect, fingerprint) in differences {
            found.insert((aspect, name.clone()), fingerprint);
        }
        assert!(index.insert(name, i).is_none(), "{suite}: duplicate case");
    }
    let Err(new) = check(suite, &found) else {
        return;
    };
    let mut report = format!("{suite}: {} new or changed differences\n", new.len());
    for &aspect in Aspect::ALL {
        let new: Vec<_> = new.iter().filter(|n| n.aspect == aspect).collect();
        if new.is_empty() {
            continue;
        }
        report.push_str(&format!(
            "\n{aspect} ({} lane): {} cases\n",
            aspect.lane(),
            new.len()
        ));
        for new in new.iter().take(3) {
            let what = if new.changed { "changed" } else { "new" };
            let (shrunk, difference) = shrink_for(&case(index[&new.case]).1, aspect);
            report.push_str(&format!(
                "{what} case {}: {}\n",
                new.case,
                shrunk.describe()
            ));
            report.push_str(&difference.describe());
        }
    }
    report.push_str("\nTo group every failing case by cause, run the `triage` example.\n");
    panic!("{report}");
}

/// Compare generated cases, which are named by their number.
fn check_generated(suite: &str, count: u32, case: impl Fn(u32) -> Case + Sync) {
    check_suite(suite, count as usize, |i| (i.to_string(), case(i as u32)));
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
    check_suite("corpus", cases.len(), |i| cases[i].clone());
}

#[test]
fn fuzz_inputs() {
    let cases = fuzz_corpus(false).expect("a libghostty-vt 1.1.0 checkout has the fuzz corpus");
    check_suite("fuzz", cases.len(), |i| cases[i].clone());
}

/// The minimized inputs as well, one write per sequence.
#[test]
fn fuzz_inputs_all() {
    let cases = fuzz_corpus(true).expect("a libghostty-vt 1.1.0 checkout has the fuzz corpus");
    check_suite("fuzz-all", cases.len(), |i| {
        let (name, case) = &cases[i];
        (name.clone(), generate::split_sequences(case))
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

/// Options changed between writes, by an embedder.
#[test]
fn generated_options() {
    check_generated("generated-options", 5_000, generate::option_case);
}

/// Glyph registrations, with the protocol turned on.
#[test]
fn generated_glyphs() {
    check_generated("generated-glyphs", 5_000, generate::glyph_case);
}

/// How many rows fit in the history, at 250 widths.
#[test]
fn generated_history() {
    check_generated("generated-history", 1_250, generate::history_case);
}

/// Snapshots from either engine, restored in both, with output, resizes and new images in between.
#[test]
fn generated_restore() {
    check_generated("generated-restore", 5_000, generate::restore_case);
}

/// A sweep of new cases, `VT_DIFF_SCALE` times as many as the default. The baseline does not
/// list these, so this reports how many differ and what they look like.
#[test]
#[ignore = "for looking for new differences, not for a gate"]
fn generated_long() {
    let first = 10_000;
    check_generated("generated-long", 100_000 * scale(), |i| {
        generate::wide_case(first + i)
    });
}

/// A case as `describe` prints it, with `\{write}` where one write ends and another starts.
fn writes(case: &Case) -> String {
    let mut out = format!("{} {} {} | ", case.cols, case.rows, case.scrollback);
    for (i, step) in case.steps.iter().enumerate() {
        match step {
            Step::Feed(bytes) => {
                if i > 0 {
                    out.push_str("\\{write}");
                }
                out.push_str(&vt_diff::encode_escaped_stream(bytes));
            }
            other => out.push_str(&other.to_string()),
        }
    }
    out
}

/// Where a write ends must not change the result. What each update of the render state said had
/// changed is left out, because there is one update per write.
#[test]
fn writes_can_be_split_or_joined() {
    let failures: Vec<_> = in_parallel(5_000, |i| {
        let case = generate::wide_case(i as u32);
        let run = |case: &Case| {
            vt_diff::run_rust(case)
                .map_err(|panic| format!("case {i} panicked: {panic}\n{}\n", writes(case)))
        };
        let whole = match run(&case) {
            Ok(state) => state,
            Err(report) => return Some(report),
        };
        for other in [
            generate::split_writes(&case, i as u32),
            generate::join_writes(&case),
        ] {
            let split = match run(&other) {
                Ok(state) => state,
                Err(report) => return Some(report),
            };
            let differences = whole.differences(&split);
            // These depend on when the render state updates, which is after every write. `Render`
            // and `View` are here because 1.1.0 keeps old values in two cases: a combining character
            // that arrives in a later write than its base, whose row is not marked dirty, and
            // colors, unless both the foreground and the background are set.
            let per_write = [Aspect::Dirty, Aspect::RowIds, Aspect::Render, Aspect::View];
            let real = differences.iter().find(|d| !per_write.contains(&d.aspect));
            if let Some(difference) = real {
                return Some(format!(
                    "case {i}, whole as `reference`: {}\n{}",
                    writes(&other),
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
