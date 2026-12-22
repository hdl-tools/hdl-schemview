//! The Phase 1 go/no-go gate, run against the committed tier-1 fixture on BOTH
//! the FST and the VCD. Mirrors `svxprobe match ... --excluded excluded_scopes.txt`.

use std::path::PathBuf;

use svxprobe_matcher::{run_match, MatchOptions, Rule};
use svxprobe_model::WaveSignalRef;
use svxprobe_wave::WaveVar;

fn fixture(rel: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/picorv32_soc")
        .join(rel)
        .to_string_lossy()
        .into_owned()
}

fn opts() -> MatchOptions {
    // The fixture's excluded_scopes.txt names: TOP (sim top), tb (testbench),
    // soc_pkg (package). Kept inline so the test is self-contained. TOP is still
    // listed although Verilator 5.040 no longer emits it (#280) — the file keeps
    // the entry for older Verilators, and an exclusion matching nothing is inert.
    MatchOptions {
        excluded_scopes: vec!["TOP".into(), "tb".into(), "soc_pkg".into()],
        anchor: None, // exercise auto-detection
    }
}

fn run(ext: &str) -> (svxprobe_model::Design, svxprobe_matcher::MatchReport) {
    let mut design = svxprobe_ingest::from_path(fixture("golden/hierarchy.json")).unwrap();
    let wave =
        svxprobe_wave::LoadedWave::open(&fixture(&format!("traces/picorv32_soc.{ext}"))).unwrap();
    let report = run_match(&mut design, &wave.signals(), &opts());
    (design, report)
}

fn assert_gate(ext: &str) {
    let (design, r) = run(ext);

    // The pinned Phase 1 gate.
    assert!(
        r.passes_gate(0.95),
        "[{ext}] gate failed: hit_rate={:.4} mystery={} unmatched={:?}",
        r.hit_rate(),
        r.mystery,
        r.unmatched_samples,
    );
    assert_eq!(r.mystery, 0, "[{ext}] mystery misses must be zero");

    // Anchor auto-detected to the DUT instance. No leading "TOP": Verilator 5.040
    // stopped emitting the synthetic top wrapper scope that 5.034 wrapped the
    // design in, so the trace hierarchy now starts at `tb` (#280).
    assert_eq!(r.anchor, vec!["tb", "dut"], "[{ext}] anchor");

    // Deterministic counts on the frozen fixture (format-independent).
    assert_eq!(r.denominator, 1577, "[{ext}] denominator");
    assert_eq!(r.matched(), 1577, "[{ext}] matched");
    assert_eq!(r.unmatched, 0, "[{ext}] unmatched");
    assert_eq!(r.excluded_parameter, 98, "[{ext}] excluded parameters");

    // The hard cases the fixture exists to stress are exercised:
    // generate-array element collapsing + interface modport aliasing.
    assert!(
        *r.rule_counts.get(&Rule::ArrayElement).unwrap_or(&0) > 0,
        "[{ext}] array-element rule not exercised"
    );
    assert_eq!(r.matched_alias, 16, "[{ext}] interface-alias matches");

    // wave_index is populated; a specific interface signal is linked.
    assert!(!design.wave_index.is_empty(), "[{ext}] wave_index empty");
    let bus_valid = design.nodes_at_path("picorv32_soc.g_lane[0].bus.valid")[0];
    assert!(
        design.wave_index.signal_of(bus_valid).is_some(),
        "[{ext}] bus.valid not linked to a signal"
    );
}

#[test]
fn gate_fst() {
    assert_gate("fst");
}

#[test]
fn gate_vcd() {
    assert_gate("vcd");
}

/// Locals of named blocks, as Verilator 5.040 traces them: a `for (int i ...)` puts its
/// index in an `unnamedblkN` scope inside the block, a plain local sits in the block
/// itself. Each must link to its own block's node, not to a same-named one (#322).
#[test]
fn named_block_locals_match_their_own_block() {
    const MODEL: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [{"id": 0, "path": "t.sv"}],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1,2,3,4],"symbol_key":"t"},
            {"id":1,"kind":"Var","name":"tmp","path":"t.tmp","parent":0,
             "children":[],"symbol_key":"t.tmp"},
            {"id":2,"kind":"Var","name":"i","path":"t.q_reg.$blk1.i","parent":0,
             "children":[],"symbol_key":"t.q_reg.$blk1.i"},
            {"id":3,"kind":"Var","name":"tmp","path":"t.r_reg.tmp","parent":0,
             "children":[],"symbol_key":"t.r_reg.tmp"},
            {"id":4,"kind":"Var","name":"i","path":"t.r_reg.$blk1.i","parent":0,
             "children":[],"symbol_key":"t.r_reg.$blk1.i"}
        ]
    }"#;
    let mut design = svxprobe_ingest::from_slice(MODEL.as_bytes()).unwrap();
    let signals: Vec<WaveVar> = [
        "TOP.t.tmp",
        "TOP.t.q_reg.unnamedblk1.i",
        "TOP.t.r_reg.tmp",
        "TOP.t.r_reg.unnamedblk2.i",
    ]
    .iter()
    .zip(1..)
    .map(|(name, var_ref)| WaveVar {
        var_ref,
        signal_ref: var_ref,
        full_name: name.to_string(),
        is_parameter: false,
    })
    .collect();

    let report = run_match(&mut design, &signals, &MatchOptions::default());

    assert_eq!((report.matched(), report.unmatched), (4, 0));
    for id in 1..=4 {
        assert_eq!(
            design.wave_index.signal_of(id),
            Some(WaveSignalRef(id as u64))
        );
    }
}
