//! Correctness guardrails for the realistic synthetic profile and synthetic VCD
//! generator (#419). Runs under `cargo test --all` at small scale so CI stays fast.

use scale_bench::realistic::{generate_realistic, RealisticConfig};
use scale_bench::synth_vcd::write_synth_vcd;
use scale_bench::to_json;
use svxprobe_model::NodeKind;
use svxprobe_schematic::{scope_graph_with, Projection};
use svxprobe_xprobe::CrossProbe;

#[test]
fn realistic_passes_validate_and_has_gate_level_and_name_refs() {
    let r = generate_realistic(&RealisticConfig::small());
    for (i, n) in r.doc.nodes.iter().enumerate() {
        assert_eq!(n.id as usize, i, "node.id must equal its index");
    }

    let json = to_json(&r.doc);
    let design =
        svxprobe_ingest::from_slice(&json).expect("realistic document must pass ingest::validate");

    // Multi-file + sorted name_refs.
    assert!(design.files().len() >= 4, "expected multiple source files");
    assert!(
        !r.doc.name_refs.is_empty(),
        "realistic profile must emit name_refs"
    );
    assert!(
        r.doc
            .name_refs
            .windows(2)
            .all(|w| (w[0].file, w[0].offset) <= (w[1].file, w[1].offset)),
        "name_refs must be sorted by (file, offset)"
    );

    // Must include gate-level primitives, Memory, GenBlock, Comb, Assign.
    let has = |k: NodeKind| design.nodes().any(|n| n.kind() == k);
    for kind in [
        NodeKind::Instance,
        NodeKind::GenBlock,
        NodeKind::Comb,
        NodeKind::Assign,
        NodeKind::Ff,
        NodeKind::Memory,
        NodeKind::And,
        NodeKind::Mux,
        NodeKind::Const,
    ] {
        assert!(has(kind), "missing expected NodeKind::{kind:?}");
    }

    // Dense structural scope draws its child instances.
    let g_struct = scope_graph_with(&design, &r.dense_struct_scope, Projection::ProcessLevel)
        .expect("dense structural scope resolves");
    assert!(
        g_struct.nodes.len() >= 10,
        "expected dense structural scope to emit boxes, got {}",
        g_struct.nodes.len()
    );

    // Dense gate-level leaf dissolves into more boxes under GateLevel than ProcessLevel.
    let g_proc = scope_graph_with(&design, &r.dense_gate_scope, Projection::ProcessLevel)
        .expect("dense gate scope resolves at ProcessLevel");
    let g_gate = scope_graph_with(&design, &r.dense_gate_scope, Projection::GateLevel)
        .expect("dense gate scope resolves at GateLevel");
    assert!(
        g_gate.nodes.len() > g_proc.nodes.len(),
        "expected GateLevel ({}) > ProcessLevel ({}) on dense gate leaf",
        g_gate.nodes.len(),
        g_proc.nodes.len()
    );

    // Reused module spans pile up in src_index and resolve with alternatives via CrossProbe.
    let (file, off) = r.reused_probe_source;
    let hits = design.nodes_at_source(file, off);
    assert!(
        hits.len() > 1,
        "expected reused module def_range overlap, got {} hits",
        hits.len()
    );
    let cross = CrossProbe::without_trace(design);
    let res = cross
        .from_source(file, off)
        .expect("reused source offset resolves");
    assert!(
        !res.alternatives.is_empty(),
        "expected alternatives from reused module instances"
    );
}

#[test]
fn realistic_generation_is_deterministic() {
    let a = to_json(&generate_realistic(&RealisticConfig::small()).doc);
    let b = to_json(&generate_realistic(&RealisticConfig::small()).doc);
    assert_eq!(a, b, "same seed must produce byte-identical output");
}

#[test]
fn synth_vcd_loads_via_wellen_with_exact_toggle_counts() {
    let dir = std::env::temp_dir().join("scale_bench_test_synth_vcd");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.vcd");
    let toggles = 200usize;
    let meta = write_synth_vcd(&path, toggles).expect("vcd writes cleanly");
    assert_eq!(meta.clk_toggles, toggles);
    assert!(meta.bus_toggles > 0);

    let mut wave =
        svxprobe_wave::LoadedWave::open(path.to_str().unwrap()).expect("wellen opens synth VCD");
    let sigs = wave.signals();
    let clk = sigs
        .iter()
        .find(|s| s.full_name.ends_with(".clk"))
        .expect("clk signal present");
    let bus = sigs
        .iter()
        .find(|s| s.full_name.ends_with(".data_bus"))
        .expect("data_bus signal present");

    let clk_vals = wave
        .signal_values(clk.signal_ref)
        .expect("clk signal_values loads");
    let bus_vals = wave
        .signal_values(bus.signal_ref)
        .expect("bus signal_values loads");
    assert_eq!(clk_vals.times.len(), toggles);
    assert_eq!(bus_vals.times.len(), meta.bus_toggles);

    let _ = std::fs::remove_dir_all(&dir);
}
