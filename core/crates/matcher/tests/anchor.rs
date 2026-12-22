//! Which scope prefix is chosen as the DUT anchor.

mod common;

use std::collections::HashSet;

use common::{model, signals};
use svxprobe_matcher::detect_anchor;
use svxprobe_model::Design;
use svxprobe_wave::WaveVar;

fn anchor(design: &Design, names: &[&str]) -> String {
    detect_anchor(design, &signals(names), "top").join(".")
}

#[test]
fn a_tie_goes_to_the_longest_prefix_then_to_the_first_seen() {
    let design = model(&[
        ("Instance", "top"),
        ("Var", "top.x"),
        ("Var", "top.y"),
        ("Var", "top.i.x"),
    ]);
    // Two copies of the DUT, in both orders.
    assert_eq!(anchor(&design, &["b.x", "a.x", "a.y", "b.y"]), "b");
    assert_eq!(anchor(&design, &["a.x", "b.x", "b.y", "a.y"]), "a");
    // `tb.i.x` resolves under `tb` and under `tb.i`.
    assert_eq!(anchor(&design, &["a.x", "tb.i.x"]), "tb.i");
    // A higher score beats both.
    assert_eq!(anchor(&design, &["tb.i.x", "a.x", "a.y"]), "a");
    assert_eq!(anchor(&design, &["u.v.w.x", "x", "y"]), "");
}

#[test]
fn only_a_resolved_signal_below_the_prefix_counts() {
    let design = model(&[("Instance", "top"), ("Var", "top.x"), ("Memory", "top.m")]);
    assert_eq!(anchor(&design, &[]), "");
    assert_eq!(anchor(&design, &["tb.dut.absent"]), "");
    assert_eq!(
        anchor(&design, &["d1.d2.d3.d4.d5.d6.x"]),
        "d1.d2.d3.d4.d5.d6"
    );
    assert_eq!(anchor(&design, &["d1.d2.d3.d4.d5.d6.d7.x"]), "");
    // Each element counts for its array.
    assert_eq!(anchor(&design, &["a.x", "b.m.[0]", "b.m.[1]", "b.x"]), "b");

    let mut signals = signals(&["a.x", "a.x", "b.x"]);
    signals[0].is_parameter = true;
    signals[1].is_parameter = true;
    assert_eq!(detect_anchor(&design, &signals, "top"), ["b"]);
}

/// The rules spelled out one prefix at a time, at a cost of signals times prefixes.
fn by_definition(design: &Design, signals: &[WaveVar]) -> Vec<String> {
    let segs = |s: &WaveVar| -> Vec<String> { s.full_name.split('.').map(Into::into).collect() };
    let mut seen = HashSet::new();
    let mut best = (0, Vec::new());
    for s in signals {
        for depth in 0..segs(s).len().min(7) {
            let prefix = segs(s)[..depth].to_vec();
            if prefix.iter().any(|seg| seg.starts_with("unnamedblk"))
                || !seen.insert(prefix.clone())
            {
                continue;
            }
            let resolves = |s: &&WaveVar| {
                let segs = segs(s);
                let below = segs.strip_prefix(prefix.as_slice()).unwrap_or(&[]);
                let named = below
                    .iter()
                    .filter(|seg| !(seg.starts_with('[') && seg.ends_with(']')));
                let path: String = named.map(|seg| format!(".{seg}")).collect();
                !s.is_parameter
                    && !below.is_empty()
                    && !design.nodes_at_path(&format!("top{path}")).is_empty()
            };
            let score = signals.iter().filter(resolves).count();
            if score > 0 && (score, depth) > (best.0, best.1.len()) {
                best = (score, prefix);
            }
        }
    }
    best.1
}

#[test]
fn random_traces_get_the_anchor_the_rules_name() {
    // A few names used everywhere, so that prefixes tie, nest and repeat.
    const SEGMENTS: [&str; 9] = [
        "top",
        "a",
        "b",
        "x",
        "g[0]",
        "[0]",
        "[1]",
        "unnamedblk1",
        "[x",
    ];
    let mut state = 1u64;
    let mut below = |n: usize| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (state >> 33) as usize % n
    };
    let mut anchors = HashSet::new();
    for case in 0..500 {
        let mut path = |head: &str, vocabulary: usize, longest: usize| {
            let segments = (0..=below(longest)).map(|_| SEGMENTS[below(vocabulary)]);
            segments.fold(head.to_string(), |path, seg| format!("{path}.{seg}"))
        };
        let nodes: Vec<String> = (0..6).map(|_| path("top", 5, 3)).collect();
        let nodes: Vec<(&str, &str)> = nodes.iter().map(|p| ("Var", p.as_str())).collect();
        let names: Vec<String> = (0..12).map(|_| path("tb", 9, 8)).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut signals = signals(&names);
        for s in &mut signals {
            s.is_parameter = below(4) == 0;
        }

        let design = model(&nodes);
        let expected = by_definition(&design, &signals);
        let got = detect_anchor(&design, &signals, "top");
        assert_eq!(got, expected, "case {case}: {nodes:?} {names:?}");
        anchors.insert(expected);
    }
    assert!(anchors.len() > 50, "only {} anchors", anchors.len());
}
