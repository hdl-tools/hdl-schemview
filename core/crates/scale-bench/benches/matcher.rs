//! Matcher axis: `run_match` wall-time vs signal count, swept independently of
//! node count (fixed at the ~100K basis). `run_match` needs `&mut Design`, so a
//! fresh design is rebuilt per iteration in the batched setup (excluded from the
//! timed region).
//!
//! `run_match` is given the DUT anchor; `run_match_auto_anchor` detects it, as the app
//! does. The difference between the two rows is the cost of the detection.

use criterion::{black_box, criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion};
use scale_bench::{generate, synth_signals, SynthConfig};
use svxprobe_matcher::{run_match, MatchOptions};
use svxprobe_model::Design;

const SIGNAL_COUNTS: [usize; 3] = [1_000, 10_000, 100_000];

fn bench_matcher(c: &mut Criterion) {
    let synth = generate(&SynthConfig::mid());
    let doc = synth.doc.clone();
    // Only needed to satisfy `synth_signals`' signature; it reads paths off `synth`.
    let scratch = Design::from_document(doc.clone());
    let runs = [
        ("run_match", Some(vec!["top".to_string()])),
        ("run_match_auto_anchor", None),
    ]
    .map(|(name, anchor)| {
        let opts = MatchOptions {
            excluded_scopes: vec![],
            anchor,
        };
        (name, opts)
    });

    let mut g = c.benchmark_group("matcher");
    for count in SIGNAL_COUNTS {
        let signals = synth_signals(&synth, &scratch, count);
        for (name, opts) in &runs {
            g.bench_with_input(BenchmarkId::new(*name, count), &signals, |b, signals| {
                // By reference, so that dropping the design is not timed.
                b.iter_batched_ref(
                    || Design::from_document(doc.clone()),
                    |d| black_box(run_match(d, signals, opts)),
                    BatchSize::LargeInput,
                );
            });
        }
    }
    g.finish();
}

criterion_group!(benches, bench_matcher);
criterion_main!(benches);
