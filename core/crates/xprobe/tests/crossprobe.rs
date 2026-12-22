//! Phase 2 cross-probe exit gate, on the committed fixture, both FST and VCD:
//! bidirectional source↔waveform, generate ambiguity via context + picker, and
//! loud trace-misses.

use std::path::PathBuf;

use svxprobe_matcher::MatchOptions;
use svxprobe_model::{Design, NameClass, NodeId, NodeKind, WaveSignalRef};
use svxprobe_xprobe::{CrossProbe, WaveTarget};

fn fixture(rel: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/picorv32_soc")
        .join(rel)
        .to_string_lossy()
        .into_owned()
}

/// A committed model, read without leaving a parse cache beside it (#352).
fn design(rel: &str) -> Design {
    svxprobe_ingest::from_vec(std::fs::read(fixture(rel)).unwrap()).unwrap()
}

fn build(ext: &str) -> CrossProbe {
    let design = design("golden/hierarchy.json");
    let wave =
        svxprobe_wave::LoadedWave::open(&fixture(&format!("traces/picorv32_soc.{ext}"))).unwrap();
    let opts = MatchOptions {
        excluded_scopes: vec!["TOP".into(), "tb".into(), "soc_pkg".into()],
        anchor: None,
    };
    CrossProbe::build(design, &wave, &opts)
}

fn path_of(cp: &CrossProbe, id: NodeId) -> String {
    cp.design().node(id).unwrap().path().to_string()
}

/// `build_cached` must consult the persisted wave_index instead of re-matching.
/// Pre-seed a fabricated cache holding a single, deliberately-wrong pair: a real
/// match populates hundreds of entries, so a resulting `len() == 1` proves the
/// hit path (deserialize + `from_pairs`) was taken (#153).
#[test]
fn build_cached_uses_persisted_wave_index() {
    // Copies: the wrong cache must not end up beside the fixture, where the app and the
    // GUI tests would use it (#352).
    let dir = std::env::temp_dir().join(format!("svxprobe-xprobe-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (model, trace) = (dir.join("hierarchy.json"), dir.join("t.vcd"));
    std::fs::copy(fixture("golden/hierarchy.json"), &model).unwrap();
    std::fs::copy(fixture("traces/picorv32_soc.vcd"), &trace).unwrap();
    let excluding = |scopes: &[&str]| MatchOptions {
        excluded_scopes: scopes.iter().map(|s| s.to_string()).collect(),
        anchor: None,
    };
    let opts = excluding(&["TOP", "tb", "soc_pkg"]);

    let opts_hash = svxprobe_xprobe::match_opts_hash(&opts);
    svxprobe_ingest::write_wave_index(&model, &trace, opts_hash, &[(0, 999)]).unwrap();

    let wave = svxprobe_wave::LoadedWave::open(trace.to_str().unwrap()).unwrap();
    let build = |opts: &MatchOptions| {
        let design = svxprobe_ingest::from_path(&model).unwrap();
        CrossProbe::build_cached(design, &wave, opts, &model, &trace)
    };
    let cp = build(&opts);
    assert_eq!(
        cp.wave_index().len(),
        1,
        "served from the fabricated cache, not re-matched"
    );
    assert_eq!(cp.wave_index().node_of(WaveSignalRef(999)), Some(0));

    // It was made for other excluded scopes, so it is not used here. Serving it would show
    // real signals as missing from the trace.
    let cp = build(&excluding(&["TOP", "tb"]));
    assert!(cp.wave_index().len() > 100, "matched again");
}

/// A design opened a second time answers as it did the first (#321): the cache keeps every
/// signal's node, not only the one signal that each node shows.
#[test]
fn the_cache_answers_as_the_match_did() {
    let dir = std::env::temp_dir().join(format!("svxprobe-xprobe-warm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (model, trace) = (dir.join("hierarchy.json"), dir.join("t.vcd"));
    std::fs::copy(fixture("golden/hierarchy.json"), &model).unwrap();
    std::fs::copy(fixture("traces/picorv32_soc.vcd"), &trace).unwrap();
    let opts = MatchOptions {
        excluded_scopes: ["TOP", "tb", "soc_pkg"].map(String::from).to_vec(),
        anchor: None,
    };
    let wave = svxprobe_wave::LoadedWave::open(trace.to_str().unwrap()).unwrap();
    let open = || {
        let design = svxprobe_ingest::from_path(&model).unwrap();
        CrossProbe::build_cached(design, &wave, &opts, &model, &trace)
    };
    let (first, second) = (open(), open());
    assert!(first.report().is_some(), "matched");
    assert!(second.report().is_none(), "from the cache");

    let mut linked = 0;
    for s in wave.signals() {
        let sig = WaveSignalRef(s.var_ref as u64);
        let node = first.wave_index().node_of(sig);
        linked += usize::from(node.is_some());
        assert_eq!(second.wave_index().node_of(sig), node, "{}", s.full_name);
    }
    assert!(
        linked > first.wave_index().len(),
        "several signals share a node"
    );
    for node in first.design().nodes() {
        assert_eq!(
            second.wave_index().signal_of(node.id()),
            first.wave_index().signal_of(node.id()),
            "{}",
            node.path()
        );
    }
}

/// A click in C source selects the RTL generated from that line (#159).
#[test]
fn a_c_statement_selects_the_rtl_it_became() {
    let design = design("../hls_min/golden/hierarchy.json");
    let cp = CrossProbe::without_trace(design);
    let c = std::fs::read_to_string(fixture("../hls_min/foo.cpp")).unwrap();
    let click = |text: &str| {
        let hit = cp.from_source(1, c.find(text).unwrap());
        hit.map(|r| path_of(&cp, r.selection.anchor))
    };
    assert_eq!(click("a * b").as_deref(), Some("mac.$assign10.$mul12"));
    assert_eq!(click("prod + c").as_deref(), Some("mac.$assign11.$add13"));
    assert_eq!(click("return sum"), None, "no RTL carries this line");
}

/// waveform → source → waveform, for a known interface signal.
fn round_trip(ext: &str) {
    let cp = build(ext);
    // No `TOP.` prefix: Verilator 5.040 stopped emitting the synthetic top wrapper
    // scope that 5.034 wrapped the design in (#280).
    let signal = "tb.dut.g_lane[0].bus.valid";

    // waveform → selection
    let res = cp.from_signal(signal).expect("signal resolves");
    assert_eq!(
        path_of(&cp, res.selection.anchor),
        "picorv32_soc.g_lane[0].bus.valid",
        "[{ext}] anchor path"
    );

    // selection → source target
    let src = cp.to_source(&res.selection);
    let def = src.def.expect("has a def range");

    // source → selection (must include the same canonical path)
    let back = cp
        .from_source(def.file, def.start.offset as usize)
        .expect("source resolves");
    let mut all = back.alternatives.clone();
    all.push(back.selection.anchor);
    assert!(
        all.iter()
            .any(|&n| path_of(&cp, n) == "picorv32_soc.g_lane[0].bus.valid"),
        "[{ext}] round-trip lost the node"
    );

    // selection → waveform. A node can be linked by several trace vars (the
    // direct signal and its interface-modport alias), so assert round-trip
    // *identity* (the returned var resolves back to the same node) rather than an
    // exact name, which is the meaningful cross-probe invariant.
    match cp.to_wave(&res.selection) {
        WaveTarget::Linked { var_ref, .. } => {
            let back = cp.from_wave(var_ref).expect("var resolves back");
            assert_eq!(
                path_of(&cp, back.selection.anchor),
                path_of(&cp, res.selection.anchor),
                "[{ext}] wave→node→wave→node round-trip changed node"
            );
        }
        WaveTarget::NotInTrace => panic!("[{ext}] bus.valid should be in trace"),
    }
}

/// A source position inside the generate body is ambiguous across lanes and is
/// disambiguated by context, with the other lane offered in the picker.
fn picker(ext: &str) {
    let mut cp = build(ext);

    // lane_state is declared once but unrolled into g_lane[0] and g_lane[1].
    let l0 = cp
        .design()
        .nodes_at_path("picorv32_soc.g_lane[0].lane_state")[0];
    let def = cp.design().node(l0).unwrap().def_range().unwrap();

    // No context: one anchor + exactly one alternative (the other lane).
    let res = cp
        .from_source(def.file, def.start.offset as usize)
        .expect("resolves");
    assert_eq!(
        res.alternatives.len(),
        1,
        "[{ext}] expected one picker alternative"
    );
    let mut paths: Vec<String> = res.alternatives.iter().map(|&n| path_of(&cp, n)).collect();
    paths.push(path_of(&cp, res.selection.anchor));
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "picorv32_soc.g_lane[0].lane_state".to_string(),
            "picorv32_soc.g_lane[1].lane_state".to_string(),
        ],
        "[{ext}] both lanes present"
    );

    // With context = lane 1, the anchor resolves to lane 1.
    let ctx = cp.design().nodes_at_path("picorv32_soc.g_lane[1]")[0];
    cp.set_context(ctx);
    let res = cp
        .from_source(def.file, def.start.offset as usize)
        .expect("resolves");
    assert_eq!(
        path_of(&cp, res.selection.anchor),
        "picorv32_soc.g_lane[1].lane_state",
        "[{ext}] context did not steer the anchor"
    );
}

/// A structural node (an instance) has no waveform signal — surfaced loudly.
fn not_in_trace(ext: &str) {
    let cp = build(ext);
    let core = cp.design().nodes_at_path("picorv32_soc.g_lane[0].core")[0];
    let sel = cp.selection_for(core);
    assert_eq!(
        cp.to_wave(&sel),
        WaveTarget::NotInTrace,
        "[{ext}] instance is not a signal"
    );
}

#[test]
fn round_trip_fst() {
    round_trip("fst");
}
#[test]
fn round_trip_vcd() {
    round_trip("vcd");
}
#[test]
fn picker_fst() {
    picker("fst");
}
#[test]
fn picker_vcd() {
    picker("vcd");
}
#[test]
fn not_in_trace_fst() {
    not_in_trace("fst");
}
#[test]
fn not_in_trace_vcd() {
    not_in_trace("vcd");
}

/// A source click on a modport member token (`valid` inside `modport mem (...)`,
/// the modport pin's def_range) must still reach the member's waveform: the pin
/// is a view node, and the wave link lives on its same-path sibling (the member
/// Var), which the selection's path-equivalence set carries (#64).
fn modport_pin_click_reaches_wave(ext: &str) {
    let cp = build(ext);
    // The pin shares the member's path; it is the node whose parent is the
    // modport-qualified Interface node (the member Var's parent is not).
    let pin = cp
        .design()
        .nodes_at_path("picorv32_soc.g_lane[0].bus.valid")
        .iter()
        .filter_map(|&id| cp.design().node(id))
        .find(|n| {
            n.parent()
                .and_then(|p| cp.design().node(p))
                .is_some_and(|p| p.modport().is_some())
        })
        .expect("the modport pin node");
    let def = pin.def_range().expect("pin has a def range");

    let res = cp
        .from_source(def.file, def.start.offset as usize)
        .expect("modport member token resolves");
    assert_eq!(
        path_of(&cp, res.selection.anchor),
        "picorv32_soc.g_lane[0].bus.valid",
        "[{ext}] anchors the member path"
    );
    assert!(
        matches!(cp.to_wave(&res.selection), WaveTarget::Linked { .. }),
        "[{ext}] a modport pin click reaches the member's wave link"
    );
}

/// A source click on a *usage* inside a process resolves to the signal it names,
/// not the enclosing process block a declaration-span lookup would return (#225).
/// Because the picorv32 core is instantiated on two lanes, the sibling lane is also
/// offered as a picker alternative — the same disambiguation as the `picker` test,
/// but reached from a usage the model previously had no span for.
fn usage_resolves_to_signal(ext: &str) {
    let cp = build(ext);
    let d = cp.design();
    let pv = d
        .files()
        .find(|f| f.path.ends_with("picorv32.v"))
        .expect("picorv32.v in files")
        .id;
    let is_signal = |id: NodeId| {
        matches!(
            d.node(id).map(|n| n.kind()),
            Some(NodeKind::Var | NodeKind::Net | NodeKind::Port)
        )
    };
    // A local-signal usage whose enclosing source node is a process, so a pre-#225
    // declaration-span lookup would have landed on that block instead.
    let target = d
        .name_refs_in_file(pv)
        .into_iter()
        .find(|r| {
            r.class == NameClass::Signal
                && !r.rel.contains('.')
                && r.absolute_path().is_none()
                && d.nodes_at_path(&format!("picorv32_soc.g_lane[0].core.{}", r.rel))
                    .iter()
                    .any(|&id| is_signal(id))
                && d.nodes_in_source_range(pv, r.offset as usize, r.offset as usize + 1)
                    .iter()
                    .any(|&id| {
                        matches!(
                            d.node(id).map(|n| n.kind()),
                            Some(NodeKind::Ff | NodeKind::Comb | NodeKind::Assign)
                        )
                    })
        })
        .expect("a local-signal usage inside a process");
    let (off, rel) = (target.offset as usize, target.rel);

    let res = cp.from_source(pv, off).expect("usage resolves");
    assert!(
        is_signal(res.selection.anchor),
        "[{ext}] usage resolved to {:?}, expected a signal",
        d.node(res.selection.anchor).map(|n| n.kind()),
    );
    let apath = path_of(&cp, res.selection.anchor);
    assert!(
        apath.ends_with(&format!(".core.{rel}")),
        "[{ext}] anchor {apath} does not name core.{rel}",
    );
    // Both core lanes are represented across anchor + alternatives.
    let mut all: Vec<String> = res.alternatives.iter().map(|&n| path_of(&cp, n)).collect();
    all.push(apath);
    assert!(
        all.iter().any(|p| p.contains("g_lane[0].core"))
            && all.iter().any(|p| p.contains("g_lane[1].core")),
        "[{ext}] both core lanes present: {all:?}",
    );
}

#[test]
fn usage_resolves_to_signal_fst() {
    usage_resolves_to_signal("fst");
}
#[test]
fn usage_resolves_to_signal_vcd() {
    usage_resolves_to_signal("vcd");
}

#[test]
fn modport_pin_click_reaches_wave_fst() {
    modport_pin_click_reaches_wave("fst");
}
#[test]
fn modport_pin_click_reaches_wave_vcd() {
    modport_pin_click_reaches_wave("vcd");
}

// -- generate loops (#327) ---------------------------------------------------

/// Resolve a click in `file_suffix`'s source with `context` active, returning the
/// anchor path and the picker's paths (sorted). `needle` is source text that occurs
/// once, with a `|` just before the clicked character.
fn click(
    cp: &mut CrossProbe,
    file_suffix: &str,
    needle: &str,
    context: Option<&str>,
) -> (String, Vec<String>) {
    let mut files = cp.design().files();
    let (file_id, path) = files
        .find(|f| f.path.ends_with(file_suffix))
        .map(|f| (f.id, f.path.to_string()))
        .expect("file in model");
    drop(files);
    let src = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(path),
    )
    .unwrap();
    let text = needle.replace('|', "");
    assert_eq!(
        src.matches(&text).count(),
        1,
        "{text:?} must be unique in {file_suffix}"
    );
    let offset = src.find(&text).unwrap() + needle.find('|').expect("click marker");

    match context {
        Some(c) => {
            let id = cp.design().nodes_at_path(c)[0];
            cp.set_context(id);
        }
        None => cp.clear_context(),
    }
    let res = cp
        .from_source(file_id, offset)
        .unwrap_or_else(|| panic!("{needle:?} resolves"));
    let mut others: Vec<String> = res.alternatives.iter().map(|&n| path_of(cp, n)).collect();
    others.sort();
    (path_of(cp, res.selection.anchor), others)
}

/// The nested-loop micro-fixture. It has no trace of its own: these tests are about
/// which node a click selects, so any trace will do to build the engine.
fn build_loops() -> CrossProbe {
    let design = design("../gen_loops/golden/hierarchy.json");
    let wave = svxprobe_wave::LoadedWave::open(&fixture("traces/picorv32_soc.vcd")).unwrap();
    CrossProbe::build(design, &wave, &MatchOptions::default())
}

fn click_loops(needle: &str, context: Option<&str>) -> (String, Vec<String>) {
    click(&mut build_loops(), "gen_loops.sv", needle, context)
}

fn paths<const N: usize>(p: [&str; N]) -> Vec<String> {
    p.iter().map(|s| s.to_string()).collect()
}

/// A *use* of a lane signal follows the active lane, exactly as its declaration does,
/// down to the waveform.
fn usage_follows_active_lane(ext: &str) {
    let mut cp = build(ext);
    for (needle, name) in [
        (
            "else                    |lane_state <= LANE_RUN",
            "lane_state",
        ),
        (".mem_valid(|bus.valid)", "bus.valid"),
        ("lane_state_e          |lane_state;", "lane_state"),
    ] {
        for (lane, other) in [(0, 1), (1, 0)] {
            // The lane itself, and a scope drilled into below it.
            for ctx in [
                format!("picorv32_soc.g_lane[{lane}]"),
                format!("picorv32_soc.g_lane[{lane}].core"),
            ] {
                let (anchor, others) = click(&mut cp, "picorv32_soc.sv", needle, Some(&ctx));
                assert_eq!(
                    anchor,
                    format!("picorv32_soc.g_lane[{lane}].{name}"),
                    "[{ext}] {needle:?} in {ctx}"
                );
                assert_eq!(others, [format!("picorv32_soc.g_lane[{other}].{name}")]);

                let sel = cp.selection_for(cp.design().nodes_at_path(&anchor)[0]);
                match cp.to_wave(&sel) {
                    WaveTarget::Linked { full_name, .. } => assert!(
                        full_name.contains(&format!("g_lane[{lane}]")),
                        "[{ext}] {full_name} is another lane's waveform"
                    ),
                    WaveTarget::NotInTrace => panic!("[{ext}] {anchor} should be in trace"),
                }
            }
        }
        // Neither the top scope nor an absent context picks a lane: offer both.
        for ctx in [None, Some("picorv32_soc")] {
            let (anchor, others) = click(&mut cp, "picorv32_soc.sv", needle, ctx);
            assert_eq!(anchor, format!("picorv32_soc.g_lane[0].{name}"));
            assert_eq!(others, [format!("picorv32_soc.g_lane[1].{name}")]);
        }
    }
}

#[test]
fn usage_follows_active_lane_fst() {
    usage_follows_active_lane("fst");
}
#[test]
fn usage_follows_active_lane_vcd() {
    usage_follows_active_lane("vcd");
}

/// Memories and instances follow the lane from their declaration and from a use.
#[test]
fn memories_and_instances_follow_the_active_lane() {
    for (needle, name) in [
        ("logic [3:0] |mem [0:DEPTH-1]", "mem"),
        ("if (we) |mem[addr]", "mem"),
        ("lane_core |core (", "core"),
        ("lane_if     |bus ();", "bus"),
        ("assign |bus.valid = state", "bus.valid"),
        ("assign bus.valid = |state", "state"),
    ] {
        for ctx in ["gen_loops.g_lane[1]", "gen_loops.g_lane[1].core"] {
            let (anchor, others) = click_loops(needle, Some(ctx));
            assert_eq!(anchor, format!("gen_loops.g_lane[1].{name}"), "{needle:?}");
            assert_eq!(
                others,
                [
                    format!("gen_loops.g_lane[0].{name}"),
                    format!("gen_loops.g_lane[2].{name}")
                ],
                "{needle:?}"
            );
        }
    }
}

/// Without identifier spans a memory's declaration still follows the lane.
#[test]
fn memory_declaration_follows_the_lane_without_name_refs() {
    let mut doc = design("../gen_loops/golden/hierarchy.json").to_document();
    doc.name_refs.clear();
    let design = svxprobe_model::Design::from_document(doc);
    let wave = svxprobe_wave::LoadedWave::open(&fixture("traces/picorv32_soc.vcd")).unwrap();
    let mut cp = CrossProbe::build(design, &wave, &MatchOptions::default());
    let (anchor, others) = click(
        &mut cp,
        "gen_loops.sv",
        "logic [3:0] |mem [0:DEPTH-1]",
        Some("gen_loops.g_lane[1].core"),
    );
    assert_eq!(anchor, "gen_loops.g_lane[1].mem");
    assert_eq!(others.len(), 2);
}

/// A path can hold a memory and the modport pin that views it; the memory is the
/// signal.
#[test]
fn a_memory_anchors_ahead_of_its_modport_view() {
    let cp = build_loops();
    let res = cp.from_node_path("gen_loops.g_lane[1].bus.fifo").unwrap();
    assert_eq!(
        cp.design().node(res.selection.anchor).unwrap().kind(),
        NodeKind::Memory
    );
}

/// Nested loops: every index comes from the context, at whatever depth it decides.
#[test]
fn nested_loops_follow_every_active_index() {
    for (needle, name) in [("|cell_q <= en", "cell_q"), ("if (we) |store[", "store")] {
        let cell = |r: u32, c: u32| format!("gen_loops.g_row[{r}].g_col[{c}].{name}");
        let every = [cell(0, 0), cell(0, 1), cell(1, 0), cell(1, 1), cell(1, 2)];
        for (ctx, anchor) in [
            (Some("gen_loops.g_row[1].g_col[1]"), cell(1, 1)),
            // An inner index the recorded path's own row does not have.
            (Some("gen_loops.g_row[1].g_col[2]"), cell(1, 2)),
            // Only the row is decided.
            (Some("gen_loops.g_row[1]"), cell(1, 0)),
            (None, cell(0, 0)),
        ] {
            let (got, others) = click_loops(needle, ctx);
            assert_eq!(got, anchor, "{needle:?} in {ctx:?}");
            let rest: Vec<String> = every.iter().filter(|p| **p != anchor).cloned().collect();
            assert_eq!(others, rest, "{needle:?} in {ctx:?}");
        }
    }

    // A signal of the outer loop used in the inner one has one copy per row.
    let (anchor, others) = click_loops("cell_q <= |en", Some("gen_loops.g_row[1].g_col[1]"));
    assert_eq!(anchor, "gen_loops.g_row[1].en");
    assert_eq!(others, paths(["gen_loops.g_row[0].en"]));
}

/// A block only some iterations elaborate resolves among those that have it.
#[test]
fn a_conditional_block_offers_only_the_lanes_that_have_it() {
    let (anchor, others) = click_loops("assign |prev =", Some("gen_loops.g_lane[2]"));
    assert_eq!(anchor, "gen_loops.g_lane[2].g_chain.prev");
    assert_eq!(others, paths(["gen_loops.g_lane[1].g_chain.prev"]));
}

/// An index spelled out in the source is never swapped for the active lane's.
#[test]
fn a_spelled_out_index_is_not_redirected() {
    let lane1 = Some("gen_loops.g_lane[1]");
    // Outside every loop it can only be a constant, so there is nothing to pick.
    for (needle, want) in [
        (
            "assign lane0 = |g_lane[0].state",
            "gen_loops.g_lane[0].state",
        ),
        (
            "assign lane1 = |g_lane[1].bus.valid",
            "gen_loops.g_lane[1].bus.valid",
        ),
    ] {
        for ctx in [None, lane1, Some("gen_loops.g_lane[2]")] {
            assert_eq!(click_loops(needle, ctx), (want.to_string(), vec![]));
        }
    }

    // Inside a loop it may be a genvar expression, whose other values the model does
    // not record: keep the recorded copy, but offer the rest.
    for needle in ["fixed = |g_lane[0].state", "prev = |g_lane[i-1].state"] {
        let (anchor, others) = click_loops(needle, lane1);
        assert_eq!(anchor, "gen_loops.g_lane[0].state", "{needle:?}");
        assert_eq!(
            others,
            paths(["gen_loops.g_lane[1].state", "gen_loops.g_lane[2].state"])
        );
    }

    // Mixed: the row is implied, so it follows; the column is spelled out.
    let (anchor, others) = click_loops(
        "first = |g_col[0].cell_q",
        Some("gen_loops.g_row[1].g_col[1]"),
    );
    assert_eq!(anchor, "gen_loops.g_row[1].g_col[0].cell_q");
    assert_eq!(others.len(), 4);

    // The same however the inner index is written: its text says nothing of the row.
    for (needle, name) in [
        ("left = |g_col[c-1].cell_q", "g_col[0].cell_q"),
        ("assign |ifs[(c+1)-c].valid", "g_col[2].ifs[1].valid"),
    ] {
        let (anchor, _) = click_loops(needle, Some("gen_loops.g_row[1].g_col[2]"));
        assert_eq!(anchor, format!("gen_loops.g_row[1].{name}"), "{needle:?}");
    }
}

// -- macro calls (#345) ------------------------------------------------------

fn build_macros() -> CrossProbe {
    let design = design("../macro_calls/golden/hierarchy.json");
    let wave = svxprobe_wave::LoadedWave::open(&fixture("traces/picorv32_soc.vcd")).unwrap();
    CrossProbe::build(design, &wave, &MatchOptions::default())
}

fn click_macros(needle: &str, context: Option<&str>) -> (String, Vec<String>) {
    click(&mut build_macros(), "macro_calls.sv", needle, context)
}

/// Each call selects its own register. The gates inside it share the call's range, but
/// they are parts of the register and no other match.
#[test]
fn a_macro_call_selects_the_register_it_creates() {
    for context in [None, Some("macro_calls")] {
        assert_eq!(
            click_macros("|`FFRE(q, a, en", context),
            ("macro_calls.$ff21".into(), vec![])
        );
        assert_eq!(
            click_macros("`FF|RE(r, q, en", context),
            ("macro_calls.$ff22".into(), vec![])
        );
    }
}

/// When one call makes a register and more, the register wins and the rest is offered.
#[test]
fn a_macro_register_comes_before_its_next_state_logic() {
    for context in [None, Some("macro_calls")] {
        assert_eq!(
            click_macros("|`TOGGLE(s, r, clk)", context),
            (
                "macro_calls.$ff25".into(),
                paths(["macro_calls.$assign24", "macro_calls.s_next"])
            )
        );
    }
}

#[test]
fn a_macro_argument_selects_the_signal_it_names() {
    for (needle, signal) in [
        ("`FFRE(|q, a, en", "macro_calls.q"),
        ("`FFRE(q, |a, en", "macro_calls.a"),
        ("`FFRE(r, |q, en", "macro_calls.q"),
        ("`TOGGLE(s, r, |clk)", "macro_calls.clk"),
    ] {
        assert_eq!(
            click_macros(needle, None),
            (signal.into(), vec![]),
            "{needle}"
        );
    }
}

/// The instances come before what they hold, all of which has the range of the call.
#[test]
fn a_call_that_makes_a_module_selects_its_instance() {
    let (anchor, others) = click_macros("|`INVERTER(inv)", None);
    assert_eq!(anchor, "macro_calls.u_inv");
    assert!(others.contains(&"macro_calls.u_v".into()), "{others:?}");
}

/// An instance comes before the logic and the helper signal made with it, whatever their
/// names, and the helper does not get in the way of a click on an argument.
#[test]
fn a_macro_instance_comes_before_its_helpers() {
    for context in [None, Some("macro_calls")] {
        assert_eq!(
            click_macros("|`INVERT(u_v, t, v)", context),
            (
                "macro_calls.u_v".into(),
                paths(["macro_calls.$assign39", "macro_calls.a_v"])
            )
        );
        assert_eq!(
            click_macros("`INVERT(u_v, |t, v)", context),
            ("macro_calls.t".into(), vec![])
        );
    }
}

#[test]
fn a_macro_block_comes_before_the_register_in_it() {
    assert_eq!(
        click_macros("|`BLOCK_FF(g_w", None),
        ("macro_calls.g_w".into(), paths(["macro_calls.g_w.$ff41"]))
    );
}

#[test]
fn text_above_the_design_selects_nothing() {
    let cp = build_macros();
    let src = std::fs::read_to_string(fixture("../macro_calls/macro_calls.sv")).unwrap();
    for offset in 0..src.find("\n`INVERTER(").unwrap() {
        assert!(cp.from_source(0, offset).is_none(), "offset {offset}");
    }
}
