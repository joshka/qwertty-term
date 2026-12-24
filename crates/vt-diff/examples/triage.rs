//! Count what differs from libghostty-vt by area, and group it by cause.
//!
//! ```sh
//! cargo run -p vt-diff --release --features reference --example triage             # counts
//! cargo run -p vt-diff --release --features reference --example triage -- core     # causes
//! ```
//!
//! With no arguments, prints one line per area. Name lanes or areas to see what causes their
//! differences, or `all`.
//!
//! Every failing case is shrunk to the fewest steps that still fail, and cases whose remaining
//! steps are the same kind are one group. Each group prints as one corpus case to copy.

#[cfg(feature = "reference")]
fn main() {
    use std::collections::BTreeMap;
    use vt_diff::suites::{corpus, fuzz_corpus, in_parallel};
    use vt_diff::{Aspect, Case, compare, generate, shrink};

    const MAX_PER_ASPECT: usize = 400;
    let filters: Vec<String> = std::env::args().skip(1).collect();
    let wanted = |aspect: Aspect| {
        let matches = |f: &String| f == "all" || f == aspect.name() || f == aspect.lane();
        filters.iter().any(matches)
    };

    let mut cases: Vec<Case> = Vec::new();
    let started = std::time::Instant::now();
    // Corpus inputs are one long write; split them so that they can be shrunk.
    for (_, case) in corpus()
        .into_iter()
        .chain(fuzz_corpus(true).unwrap_or_default())
    {
        cases.push(generate::split_sequences(&case));
    }
    cases.extend((0..20_000).map(generate::base_case));
    cases.extend((0..10_000).map(generate::wide_case));
    cases.extend((0..5_000).map(generate::option_case));
    cases.extend((0..5_000).map(generate::glyph_case));
    cases.extend((0..1_250).map(generate::history_case));
    cases.extend((0..5_000).map(generate::restore_case));

    let results = in_parallel(cases.len(), |i| {
        compare(&cases[i])
            .iter()
            .map(|d| d.aspect)
            .collect::<Vec<_>>()
    });
    println!(
        "{:<14} {:<10} {:>8}  of {}",
        "area",
        "lane",
        "differ",
        cases.len()
    );
    for &aspect in Aspect::ALL {
        let count = results.iter().filter(|r| r.contains(&aspect)).count();
        println!("{:<14} {:<10} {count:>8}", aspect.name(), aspect.lane());
    }
    let any = results.iter().filter(|r| !r.is_empty()).count();
    println!(
        "{:<14} {:<10} {any:>8}  in {:.0?}",
        "any",
        "",
        started.elapsed()
    );

    for &aspect in Aspect::ALL {
        if !wanted(aspect) {
            continue;
        }
        let failing: Vec<_> = (0..cases.len())
            .filter(|i| results[*i].contains(&aspect))
            .collect();
        if failing.is_empty() {
            continue;
        }
        println!(
            "\n# {aspect} ({} lane): {} cases",
            aspect.lane(),
            failing.len()
        );
        let sample = &failing[..failing.len().min(MAX_PER_ASPECT)];
        let shrunk = in_parallel(sample.len(), |i| {
            shrink(&cases[sample[i]], |case| {
                compare(case).iter().any(|d| d.aspect == aspect)
            })
        });
        let mut groups: BTreeMap<String, Vec<Case>> = BTreeMap::new();
        for case in shrunk {
            groups
                .entry(generate::signature(&case))
                .or_default()
                .push(case);
        }
        let mut groups: Vec<_> = groups.into_values().collect();
        groups.sort_by_key(|cases| std::cmp::Reverse(cases.len()));
        for cases in groups {
            let case = &cases[0];
            println!("\n{} of {}: {}", cases.len(), sample.len(), case.describe());
            for difference in compare(case).iter().filter(|d| d.aspect == aspect) {
                print!("{}", difference.describe());
            }
        }
    }
}

#[cfg(not(feature = "reference"))]
fn main() {
    eprintln!("triage needs --features reference");
}
