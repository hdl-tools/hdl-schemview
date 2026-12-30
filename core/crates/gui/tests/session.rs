//! The GUI session logic, exercised end-to-end on the fixture (no UI toolkit).

use std::io::Write;
use std::path::{Path, PathBuf};

use svxprobe_gui::{
    harness_bin, ConeLimits, Projection, SchematicGraph, Session, SignalEntry, TraceStepReq,
    HARNESS_ENV,
};
use svxprobe_model::{Dir, NodeKind};

fn names(sigs: &[SignalEntry]) -> Vec<&str> {
    sigs.iter().map(|e| e.name.as_str()).collect()
}

/// A projection-independent fingerprint of a graph: its boxes (id + label,
/// order-independent) and its edge count. Two graphs with the same shape render
/// the same schematic.
fn shape(g: &SchematicGraph) -> (Vec<(u32, String)>, usize) {
    let mut nodes: Vec<(u32, String)> = g.nodes.iter().map(|n| (n.id, n.label.clone())).collect();
    nodes.sort();
    (nodes, g.edges.len())
}

fn entry<'a>(sigs: &'a [SignalEntry], name: &str) -> &'a SignalEntry {
    sigs.iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no `{name}` in {:?}", names(sigs)))
}

fn fixture(rel: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/picorv32_soc")
        .join(rel)
        .to_string_lossy()
        .into_owned()
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn session() -> Session {
    Session::load(
        &fixture("golden/hierarchy.json"),
        &fixture("traces/picorv32_soc.fst"),
        vec!["TOP".into(), "tb".into(), "soc_pkg".into()],
        repo_root(),
    )
    .unwrap()
}

#[test]
fn scope_and_expand() {
    let s = session();
    assert_eq!(s.design_top(), "picorv32_soc");
    let g = s.scope_graph("picorv32_soc.g_lane[0]").unwrap();
    assert!(g.nodes.iter().any(|n| n.label == "core"));
    assert!(!g.edges.is_empty());
}

#[test]
fn scope_graph_projection_threads_through() {
    let s = session();
    let scope = "picorv32_soc.g_lane[0]";

    // The bare `scope_graph` delegates with `ProcessLevel` — same graph.
    let base = s.scope_graph(scope).expect("base graph");
    let process = s
        .scope_graph_with(scope, Projection::ProcessLevel)
        .expect("process-level graph");
    assert_eq!(shape(&base), shape(&process), "bare call == ProcessLevel");

    // The committed fixture carries no gate primitives (the harness was not run
    // with `--gate-level`), so gate level is inert here: identical structure.
    let gate = s
        .scope_graph_with(scope, Projection::GateLevel)
        .expect("gate-level graph");
    assert_eq!(shape(&base), shape(&gate), "no gate prims ⇒ identical");
}

const TRACE_NET: &str = "picorv32_soc.g_lane[0].core.mem_valid";

fn req(path: &str, dir: Dir, depth: Option<usize>) -> TraceStepReq {
    TraceStepReq {
        path: path.to_string(),
        dir,
        depth,
        fanout: None,
    }
}

#[test]
fn trace_graph_resolves_seeds_by_path() {
    // The session layer's whole job here: the frontend holds paths (that is what
    // a pin, a wire and a pop-out's localStorage snapshot carry), never NodeIds.
    let s = session();
    let g = s
        .trace_graph(
            &[req(TRACE_NET, Dir::Inout, None)],
            ConeLimits::default(),
            Projection::ProcessLevel,
        )
        .expect("a real net resolves");
    assert!(!g.nodes.is_empty(), "the seed net reaches something");
    assert!(!g.root.is_empty(), "a trace binds a breadcrumb scope");
}

#[test]
fn trace_graph_rejects_an_unknown_seed() {
    // Loudly, not by quietly returning a smaller graph: a step the user asked for
    // and did not get is a bug report, not a rendering decision.
    let s = session();
    let err = s
        .trace_graph(
            &[req("picorv32_soc.no_such_net", Dir::Inout, None)],
            ConeLimits::default(),
            Projection::ProcessLevel,
        )
        .expect_err("an unknown path must fail");
    assert!(
        err.to_string().contains("picorv32_soc.no_such_net"),
        "the message must name the path: {err}"
    );
}

#[test]
fn trace_graph_defaults_to_one_hop_and_clamps_to_the_budget() {
    let s = session();
    let limits = ConeLimits::default();
    let one = s
        .trace_graph(
            &[req(TRACE_NET, Dir::Inout, None)],
            limits,
            Projection::ProcessLevel,
        )
        .unwrap();
    let explicit = s
        .trace_graph(
            &[req(TRACE_NET, Dir::Inout, Some(1))],
            limits,
            Projection::ProcessLevel,
        )
        .unwrap();
    assert_eq!(shape(&one), shape(&explicit), "omitted depth means one hop");

    // A step may not outrun the global cap, so asking for far more than
    // `limits.depth` gives the same graph as asking for exactly it.
    let capped = ConeLimits {
        depth: 2,
        ..ConeLimits::default()
    };
    let huge = s
        .trace_graph(
            &[req(TRACE_NET, Dir::Inout, Some(99))],
            capped,
            Projection::ProcessLevel,
        )
        .unwrap();
    let exact = s
        .trace_graph(
            &[req(TRACE_NET, Dir::Inout, Some(2))],
            capped,
            Projection::ProcessLevel,
        )
        .unwrap();
    assert_eq!(shape(&huge), shape(&exact), "depth clamps to limits.depth");
}

#[test]
fn trace_graph_projection_threads_through() {
    // Unlike the two tests above, this one asserts the projections *differ*. Those
    // walk `g_lane[0]`, whose own children are instances; a trace crosses into
    // `core`, where the committed golden really does carry gate primitives (it is
    // elaborated with `--gate-level` since #199). So "identical either way" would
    // pass here only if the parameter never reached the extractor.
    let s = session();
    let steps = [req(TRACE_NET, Dir::Inout, Some(2))];
    let limits = ConeLimits::default();
    let process = s
        .trace_graph(&steps, limits, Projection::ProcessLevel)
        .unwrap();
    let gate = s
        .trace_graph(&steps, limits, Projection::GateLevel)
        .unwrap();
    assert!(!process.nodes.is_empty(), "vacuous otherwise");
    assert_ne!(
        shape(&process),
        shape(&gate),
        "gate level must dissolve the combinational blocks a trace reaches"
    );
}

#[test]
fn trace_graph_accumulates_across_steps() {
    let s = session();
    let limits = ConeLimits::default();
    let proj = Projection::ProcessLevel;
    let one = s
        .trace_graph(&[req(TRACE_NET, Dir::In, Some(1))], limits, proj)
        .unwrap();
    let two = s
        .trace_graph(
            &[
                req(TRACE_NET, Dir::In, Some(1)),
                req(TRACE_NET, Dir::Out, Some(1)),
            ],
            limits,
            proj,
        )
        .unwrap();
    assert!(
        two.edges.len() > one.edges.len(),
        "the second step must add connectivity: {} vs {}",
        two.edges.len(),
        one.edges.len()
    );
}

#[test]
fn probe_signal_links_all_views() {
    let s = session();
    let r = s
        .probe_signal("tb.dut.g_lane[0].bus.valid", None)
        .expect("resolves");
    assert_eq!(r.anchor.path, "picorv32_soc.g_lane[0].bus.valid");
    // Source view target present.
    let src = r.source.expect("has source");
    assert!(src.path.ends_with("mem_if.sv"));
    // Waveform target present and loadable.
    assert!(r.wave.in_trace);
    let changes = s.signal_values(r.wave.signal_ref).unwrap();
    assert!(changes.times.len() > 2, "bus.valid should toggle");
}

#[test]
fn name_refs_feeds_the_source_pane() {
    let s = session();
    // They are places in the text of `source_text`, so that has to come first.
    assert!(s.name_refs(0).is_err());
    // The committed golden is elaborated with --name-refs, so its files carry spans.
    let mut all = Vec::new();
    for f in s.source_files() {
        s.source_text(f.id).unwrap();
        all.extend(s.name_refs(f.id).unwrap());
    }
    assert!(
        !all.is_empty(),
        "golden carries identifier-occurrence spans"
    );
    // Every DTO is renderable: a nonempty class + a positive span length.
    assert!(all.iter().all(|r| !r.cls.is_empty() && r.len > 0));
    // The source pane colors at least these; the classes come from the model, kebab-cased.
    assert!(all.iter().any(|r| r.cls == "signal"), "signals classified");
    assert!(all.iter().any(|r| r.cls == "param"), "params classified");
}

#[test]
fn probe_source_picker_with_context() {
    let s = session();
    s.source_text(0).unwrap();
    let probe = |line, col, context| {
        let r = s.probe_source(0, line, col, context).unwrap();
        r.expect("resolves")
    };
    // lane_state decl is shared across lanes.
    let no_ctx = probe(27, 29, None);
    assert_eq!(no_ctx.alternatives.len(), 1, "picker offers the other lane");

    let ctx = probe(27, 29, Some("picorv32_soc.g_lane[1]"));
    assert_eq!(ctx.anchor.path, "picorv32_soc.g_lane[1].lane_state");

    // A use of it (`lane_state <= LANE_RUN`) answers the same (#327), also from a scope
    // drilled into below the lane.
    let no_ctx = probe(32, 33, None);
    assert_eq!(no_ctx.alternatives.len(), 1, "picker offers the other lane");
    let used = probe(32, 33, Some("picorv32_soc.g_lane[1].core"));
    assert_eq!(used.anchor.path, "picorv32_soc.g_lane[1].lane_state");
    assert_eq!(used.wave.full_name, "tb.dut.g_lane[1].lane_state");
}

#[test]
fn not_in_trace_is_explicit() {
    let s = session();
    let r = s.probe_node("picorv32_soc.g_lane[0].core", None).unwrap();
    assert!(!r.wave.in_trace, "an instance has no waveform");
}

// #176: swap only the trace, reusing the already-ingested design — the waveform
// panes' "Load trace…" path (#170), which otherwise re-ingests / re-elaborates a
// design that did not change.
#[test]
fn load_trace_reuses_the_design_and_queries_the_new_trace() {
    let mut s = session(); // FST
    let top = s.design_top();

    s.load_trace(&fixture("traces/picorv32_soc.vcd"))
        .expect("swaps to the VCD");

    // The design is reused, not reloaded: same top, scopes still queryable.
    assert_eq!(s.design_top(), top);
    assert!(s.scope_graph("picorv32_soc.g_lane[0]").is_some());
    // The signal re-resolves against the VCD and carries that trace's values.
    let r = s
        .probe_signal("tb.dut.g_lane[0].bus.valid", None)
        .expect("resolves in the VCD");
    assert!(r.wave.in_trace);
    assert!(
        s.signal_values(r.wave.signal_ref).unwrap().times.len() > 2,
        "bus.valid toggles"
    );
}

// A design can be opened before there is a simulation (#339).
#[test]
fn a_design_opens_without_a_trace_and_links_one_loaded_later() {
    let dir = std::env::temp_dir().join(format!("svxprobe-gui-no-trace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let model = dir.join("hierarchy.json");
    std::fs::copy(fixture("golden/hierarchy.json"), &model).unwrap();
    let mut s = Session::load(model.to_str().unwrap(), "", vec![], repo_root()).unwrap();

    let scope = "picorv32_soc.g_lane[0]";
    assert!(s.scope_graph(scope).is_some());
    let probe = s.probe_node("picorv32_soc.clk", None).unwrap();
    assert!(probe.source.is_some());
    assert!(!probe.wave.in_trace);
    assert!(s.scope_signals(scope).unwrap().iter().all(|e| !e.in_trace));
    assert_eq!(s.trace_timescale(), None);
    assert!(s.signal_values(1).unwrap().times.is_empty());
    let cached: Vec<_> = std::fs::read_dir(dir.join(".schemview_data"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(cached.len(), 1, "only the model is cached: {cached:?}");

    s.load_trace(&fixture("traces/picorv32_soc.fst")).unwrap();
    let wave = s.probe_node("picorv32_soc.clk", None).unwrap().wave;
    assert!(wave.in_trace);
    assert!(s.signal_values(wave.signal_ref).unwrap().times.len() > 2);
    assert!(s.trace_timescale().is_some());

    assert!(s.load_trace("").is_err(), "a trace swap needs a trace");
}

// Re-matching is the dominant cost of a trace change, so a swap must keep the #153
// wave_index cache alive: the new trace's index is persisted for the next load of
// that (model, trace) pair, exactly as a fresh `Session::load` would.
#[test]
fn load_trace_persists_the_wave_index_cache() {
    let dir = std::env::temp_dir().join(format!("svxprobe-gui-swap-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir); // start from a cold cache
    std::fs::create_dir_all(&dir).unwrap();
    let model = dir.join("hierarchy.json");
    std::fs::copy(fixture("golden/hierarchy.json"), &model).unwrap();
    let vcd = fixture("traces/picorv32_soc.vcd");
    let cache = svxprobe_ingest::wave_index_cache_path(&model, Path::new(&vcd));

    let fst = fixture("traces/picorv32_soc.fst");
    let mut s = Session::load(model.to_str().unwrap(), &fst, vec![], repo_root()).unwrap();
    assert!(!cache.exists());
    s.load_trace(&vcd).expect("swaps to the VCD");

    assert!(
        cache.exists(),
        "swapping to a trace should persist its wave_index for the next load (#153)"
    );
}

/// An object that was generated from C is shown in both sources (#159).
#[test]
fn a_probe_names_the_c_source_of_generated_rtl() {
    let model = fixture("../hls_min/golden/hierarchy.json");
    let s = Session::load(&model, "", vec![], repo_root()).unwrap();
    let r = s.probe_node("mac.$assign10", None).unwrap();
    assert_eq!(r.source.unwrap().path, "fixtures/hls_min/foo.sv");
    let c = r.mapped_source.expect("the C line it came from");
    assert_eq!((c.path.as_str(), c.line), ("fixtures/hls_min/foo.cpp", 5));
    let r = s.probe_node("mac.sum", None).unwrap();
    assert!(r.mapped_source.is_none(), "a port has no C line");
}

/// The waveform shows an enum by its names, so it needs them with the signal (#81).
#[test]
fn a_probe_carries_the_names_of_an_enum() {
    let s = session();
    let names = |path: &str| {
        let wave = s.probe_node(path, None).unwrap().wave;
        assert!(wave.in_trace, "{path}");
        let members = wave.enum_map?;
        Some(
            members
                .into_iter()
                .map(|m| (m.name, m.value))
                .collect::<Vec<_>>(),
        )
    };
    let states = [("LANE_RESET", 0), ("LANE_RUN", 1), ("LANE_TRAP", 2)].map(|(n, v)| (n.into(), v));
    assert_eq!(names("picorv32_soc.g_lane[0].lane_state").unwrap(), states);
    assert_eq!(names("picorv32_soc.clk"), None);
}

// A bad pick in a waveform pane's "Load trace…" dialog must not cost the user their
// loaded design: the trace is opened before any state changes, so a failed swap
// leaves the session serving exactly what it had.
#[test]
fn load_trace_failure_leaves_the_session_intact() {
    let mut s = session(); // FST
    assert!(s.load_trace(&fixture("traces/no-such-trace.fst")).is_err());
    assert!(
        s.load_trace(&fixture("golden/hierarchy.json")).is_err(),
        "a file that is not a trace"
    );

    assert_eq!(s.design_top(), "picorv32_soc");
    let r = s
        .probe_signal("tb.dut.g_lane[0].bus.valid", None)
        .expect("still resolves against the original trace");
    assert!(r.wave.in_trace);
    assert!(
        s.signal_values(r.wave.signal_ref).unwrap().times.len() > 2,
        "the original trace's values are still loadable"
    );
}

// Opening and matching a large trace takes seconds, so the shell does it without the
// session (#337). Until the result is swapped in, the session answers for the old trace.
#[test]
fn a_session_answers_for_its_old_trace_until_the_new_one_is_swapped_in() {
    let mut s = session(); // FST
    let link = |s: &mut Session| s.probe_node("picorv32_soc.clk", None).unwrap().wave;
    let reset_linked = |s: &mut Session| {
        s.probe_node("picorv32_soc.resetn", None)
            .unwrap()
            .wave
            .in_trace
    };
    assert_eq!(link(&mut s).full_name, "tb.dut.clk");
    assert!(reset_linked(&mut s));

    let dir = std::env::temp_dir().join(format!("svxprobe-gui-two-steps-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let vcd = dir.join("other.vcd");
    std::fs::write(
        &vcd,
        "$timescale 1ns $end\n$scope module picorv32_soc $end\n\
         $var wire 1 ! clk $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\n#7\n1!\n",
    )
    .unwrap();
    let trace = s.trace_loader().open(vcd.to_str().unwrap()).unwrap();
    assert_eq!(link(&mut s).full_name, "tb.dut.clk");

    s.swap_trace(trace);
    let new = link(&mut s);
    assert_eq!(new.full_name, "picorv32_soc.clk");
    assert!(!reset_linked(&mut s), "the new trace has no reset");
    assert_eq!(s.signal_values(new.signal_ref).unwrap().times, [0, 7]);
}

// Queries and waveform reads must not require exclusive &mut Session access, so
// concurrent Tauri commands never contend on one session lock (#420).
#[test]
fn session_is_sync_and_serves_queries_and_wave_reads_by_shared_ref() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Session>();

    let s = session(); // shared &Session, never mut
    let _ = s.source_text(0).unwrap();
    let probe = s.probe_node("picorv32_soc.clk", None).unwrap();
    assert_eq!(probe.wave.full_name, "tb.dut.clk");
    assert!(s.probe_signal("tb.dut.clk", None).is_some());
    assert!(s.probe_source(0, 27, 29, None).unwrap().is_some());
    assert!(
        s.signal_values(probe.wave.signal_ref).unwrap().times.len() > 2,
        "shared &Session serves signal_values through its own wave lock"
    );

    // `with_trace` builds a replacement session sharing the design without
    // mutating or invalidating the existing `&Session`.
    let dir = std::env::temp_dir().join(format!("svxprobe-gui-with-trace-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let vcd = dir.join("other.vcd");
    std::fs::write(
        &vcd,
        "$timescale 1ns $end\n$scope module picorv32_soc $end\n\
         $var wire 1 ! clk $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\n#9\n1!\n",
    )
    .unwrap();
    let trace = s.trace_loader().open(vcd.to_str().unwrap()).unwrap();
    let swapped = s.with_trace(trace);
    assert_eq!(
        s.probe_node("picorv32_soc.clk", None)
            .unwrap()
            .wave
            .full_name,
        "tb.dut.clk"
    );
    let new_clk = swapped.probe_node("picorv32_soc.clk", None).unwrap().wave;
    assert_eq!(new_clk.full_name, "picorv32_soc.clk");
    assert_eq!(
        swapped.signal_values(new_clk.signal_ref).unwrap().times,
        [0, 9]
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn fork_shares_design_and_isolates_trace_swaps() {
    use std::sync::Arc;

    let main = session();
    let same = main.fork(None).unwrap();
    assert!(
        Arc::ptr_eq(&main.shared_design(), &same.shared_design()),
        "same-trace fork must share the elaborated Arc<Design>"
    );
    assert_eq!(same.origin(), main.origin());
    assert_eq!(
        same.probe_node("picorv32_soc.clk", None)
            .unwrap()
            .wave
            .full_name,
        "tb.dut.clk"
    );

    // Explicit same trace path also shares without re-opening.
    let same_path = main
        .fork(Some(&fixture("traces/picorv32_soc.fst")))
        .unwrap();
    assert!(Arc::ptr_eq(
        &main.shared_design(),
        &same_path.shared_design()
    ));

    // Forking with a different trace shares Arc<Design> and leaves `main` untouched.
    let dir = std::env::temp_dir().join(format!("svxprobe-gui-fork-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let vcd = dir.join("other.vcd");
    std::fs::write(
        &vcd,
        "$timescale 1ns $end\n$scope module picorv32_soc $end\n\
         $var wire 1 ! clk $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\n#11\n1!\n",
    )
    .unwrap();
    let mut other = main.fork(Some(vcd.to_str().unwrap())).unwrap();
    assert!(Arc::ptr_eq(&main.shared_design(), &other.shared_design()));
    assert_eq!(
        other
            .probe_node("picorv32_soc.clk", None)
            .unwrap()
            .wave
            .full_name,
        "picorv32_soc.clk"
    );
    assert_eq!(
        main.probe_node("picorv32_soc.clk", None)
            .unwrap()
            .wave
            .full_name,
        "tb.dut.clk"
    );

    // Swapping the forked session's trace back to FST leaves `main` unaffected and
    // still shares the same Arc<Design>.
    other
        .load_trace(&fixture("traces/picorv32_soc.fst"))
        .unwrap();
    assert!(Arc::ptr_eq(&main.shared_design(), &other.shared_design()));
    assert_eq!(
        other
            .probe_node("picorv32_soc.clk", None)
            .unwrap()
            .wave
            .full_name,
        "tb.dut.clk"
    );

    // Forking explicitly with an empty trace yields a traceless session sharing Arc<Design>.
    let empty = main.fork(Some("")).unwrap();
    assert!(Arc::ptr_eq(&main.shared_design(), &empty.shared_design()));
    assert!(
        !empty
            .probe_node("picorv32_soc.clk", None)
            .unwrap()
            .wave
            .in_trace
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A copy of the fixture model and VCD whose wave_index cache write lands on the trace
/// itself: the trace is a symbolic link to where the cache goes. That write happens after
/// matching, so a second open of the trace would find garbage (#336).
#[cfg(unix)]
fn trace_overwritten_by_the_match(test: &str) -> (String, String) {
    let dir = std::env::temp_dir().join(format!("svxprobe-gui-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (model, trace) = (dir.join("hierarchy.json"), dir.join("t.vcd"));
    std::fs::copy(fixture("golden/hierarchy.json"), &model).unwrap();
    let cache = svxprobe_ingest::wave_index_cache_path(&model, &trace);
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::copy(fixture("traces/picorv32_soc.vcd"), &cache).unwrap();
    std::os::unix::fs::symlink(&cache, &trace).unwrap();
    let text = |p: PathBuf| p.to_string_lossy().into_owned();
    (text(model), text(trace))
}

#[cfg(unix)]
fn assert_serves_the_overwritten_trace(s: &mut Session, trace: &str) {
    // Compared, not opened: some of what may be in there makes the reader panic.
    let original = std::fs::read(fixture("traces/picorv32_soc.vcd")).unwrap();
    assert!(
        std::fs::read(trace).unwrap() != original,
        "the match should have overwritten the trace, or this test proves nothing"
    );
    let r = s.probe_signal("tb.dut.g_lane[0].bus.valid", None).unwrap();
    assert!(s.signal_values(r.wave.signal_ref).unwrap().times.len() > 2);
}

#[cfg(unix)]
#[test]
fn load_opens_the_trace_once() {
    let (model, trace) = trace_overwritten_by_the_match("load-once");
    let mut s = Session::load(&model, &trace, vec![], repo_root())
        .expect("the trace is not opened again after matching");
    assert_serves_the_overwritten_trace(&mut s, &trace);
}

#[cfg(unix)]
#[test]
fn load_trace_opens_the_trace_once() {
    let (model, trace) = trace_overwritten_by_the_match("swap-once");
    let fst = fixture("traces/picorv32_soc.fst");
    let mut s = Session::load(&model, &fst, vec![], repo_root()).unwrap();
    s.load_trace(&trace)
        .expect("the trace is not opened again after matching");
    assert_serves_the_overwritten_trace(&mut s, &trace);
}

// --- scope_signals: the waveform pane's signal picker (#171) ---
//
// The tree lists a design's *scopes* (`hierarchy_tree`); `scope_signals` lists what is
// *inside* one, so a waveform pane can pick lanes without borrowing another window's
// tree. Every assertion below exists to keep the picker from becoming a second,
// disagreeing source of truth alongside the cross-probe.

// The picker lists a scope's own signal declarations and nothing else: not its
// elaboration-time `Param`s (never traceable), not the `Interface` bundle or child
// `Instance`s (those are the *tree's* rows), not a synthesized `FF` (no declaration).
#[test]
fn scope_signals_lists_only_the_scope_s_own_signals() {
    let s = session();
    let sigs = s.scope_signals("picorv32_soc.g_lane[0]").expect("a scope");
    // The lane declares exactly one signal; `gi`/`bus`/`$ff27`/`core`/`memory` are all
    // other kinds of thing.
    assert_eq!(names(&sigs), ["lane_state"]);
}

// Every port in this design is *two* nodes at one canonical path — the `Port` and its
// backing `Var` (the pattern `ingest`'s name-uniqueness check whitelists). One signal
// must mean one row, and that row must name the node a click actually selects:
// `CrossProbe::best_kind` ranks Var < Net < Port, so the representative is the `Var`.
#[test]
fn scope_signals_collapses_the_port_backing_net_dual_node() {
    let s = session();
    let sigs = s.scope_signals("picorv32_soc").expect("the top scope");
    for port in ["clk", "resetn", "core_trap"] {
        let hits: Vec<_> = sigs.iter().filter(|e| e.name == port).collect();
        assert_eq!(hits.len(), 1, "`{port}` is one signal, not two rows");
        assert_eq!(
            hits[0].kind,
            NodeKind::Var,
            "`{port}` must report the kind `probe_node` anchors on"
        );
    }
}

// The anti-divergence gate: a row's `in_trace` and the click that follows it must be
// the same answer. They can only disagree if the picker re-derives the trace link
// instead of asking the cross-probe — e.g. testing `wave_index.signal_of(child_id)`
// on a dual-node `Port` whose backing `Var` is the matched node.
// This would pass trivially if `in_trace` were hardcoded `true`. It isn't testable
// otherwise here: the fixture's Verilator trace dumps *every* design signal (all 477
// resolve, matching `wave_index`'s linked count exactly), so no scope in it can produce
// a dimmed row. `not_in_trace_is_explicit` pins the `false` arm on the shared
// `to_wave` path this delegates to; the picker's dimmed rendering is a manual check.
#[test]
fn scope_signals_in_trace_agrees_with_probe_node() {
    let s = session();
    let mut checked = 0;
    for scope in [
        "picorv32_soc.g_lane[0].bus",
        "picorv32_soc.g_lane[0].memory",
    ] {
        for e in s.scope_signals(scope).expect("a scope") {
            let r = s
                .probe_node(&e.path, None)
                .unwrap_or_else(|| panic!("`{}` must resolve", e.path));
            assert_eq!(
                r.wave.in_trace, e.in_trace,
                "`{}`: picker says in_trace={}, probe_node says {}",
                e.path, e.in_trace, r.wave.in_trace
            );
            assert_eq!(r.anchor.path, e.path, "the row and the click name one node");
            checked += 1;
        }
    }
    // Anti-vacuity: an empty loop would assert nothing at all.
    assert!(checked >= 10, "only checked {checked} rows");
}

// Widths come from the schematic's own `pin_width`, so a picker row and a schematic pin
// annotate one signal identically — including one whose type writes no range, such as an
// enum, where the range comes from the model.
#[test]
fn scope_signals_reports_widths_like_schematic_pins() {
    let s = session();
    let bus = s.scope_signals("picorv32_soc.g_lane[0].bus").unwrap();
    assert_eq!(entry(&bus, "addr").width.as_deref(), Some("[31:0]"));
    assert_eq!(entry(&bus, "valid").width, None, "a scalar has no range");

    let lane = s.scope_signals("picorv32_soc.g_lane[0]").unwrap();
    assert_eq!(
        entry(&lane, "lane_state").width.as_deref(),
        Some("[1:0]"),
        "`lane_state_e` has no packed range; its width is an elaborated fact"
    );

    // A memory's row reports its *element* width, like the MEMORY glyph's pins (#112).
    let mem = s.scope_signals("picorv32_soc.g_lane[0].memory").unwrap();
    let ram = entry(&mem, "ram");
    assert_eq!(ram.kind, NodeKind::Memory);
    assert_eq!(ram.width.as_deref(), Some("[31:0]"));

    // `integer i` writes no range; the elaborated design knows its size (#346).
    let core = s.scope_signals("picorv32_soc.g_lane[0].core").unwrap();
    assert_eq!(entry(&core, "i").width.as_deref(), Some("[31:0]"));
}

// A bare interface bundle is a tree scope (#97), so the picker must answer for it: its
// members are ordinary signals. Its `Modport` views are not — they are views, and the
// tree drills into them.
#[test]
fn scope_signals_of_an_interface_bundle_lists_its_members() {
    let s = session();
    let sigs = s.scope_signals("picorv32_soc.g_lane[0].bus").unwrap();
    // Declaration order, matching the source — `clk`'s dual node comes before `valid`.
    assert_eq!(
        names(&sigs),
        ["clk", "valid", "instr", "ready", "addr", "wdata", "wstrb", "rdata"]
    );
}

// The shell 404s a path that names no scope, exactly as `hierarchy_tree` does. A signal
// is not a scope: the picker lists what is *in* a scope, and a signal contains nothing.
#[test]
fn scope_signals_rejects_non_scopes() {
    let s = session();
    assert!(s.scope_signals("nope").is_none(), "unknown path");
    assert!(
        s.scope_signals("picorv32_soc.clk").is_none(),
        "a signal is not a scope"
    );
}

// Every row the tree renders must open in the picker — the two are one UI, and a tree
// row the picker can't answer for is a dead click. Mirrors `hierarchy_tree`'s own
// "every node is a valid schematic root" contract.
#[test]
fn scope_signals_covers_every_tree_row() {
    let s = session();
    let lane = s.hierarchy_tree("picorv32_soc.g_lane[0]", 1).unwrap();
    for c in &lane.children {
        assert!(
            s.scope_signals(&c.path).is_some(),
            "tree row `{}` must open in the picker",
            c.path
        );
    }
    // `core.genblk1` holds only logic (assigns), so it is not a navigable scope (#184)
    // and never appears as a picker row; addressing it directly resolves nothing,
    // exactly as `hierarchy_tree`/`scope_graph` reject it.
    assert!(s
        .scope_signals("picorv32_soc.g_lane[0].core.genblk1")
        .is_none());
}

// A pane's "Load trace…" (#170/#176) swaps the trace under an unchanged design, so the
// picker's tree stands but its `in_trace` flags move. They must keep agreeing with the
// cross-probe against the *new* trace.
#[test]
fn scope_signals_reflects_a_trace_swap() {
    let mut s = session(); // FST
    let before = s.scope_signals("picorv32_soc.g_lane[0].bus").unwrap();

    s.load_trace(&fixture("traces/picorv32_soc.vcd"))
        .expect("swaps to the VCD");

    let after = s.scope_signals("picorv32_soc.g_lane[0].bus").unwrap();
    // The design didn't change, so the rows themselves don't.
    assert_eq!(names(&before), names(&after), "same design, same signals");
    for e in &after {
        let r = s.probe_node(&e.path, None).expect("resolves");
        assert_eq!(
            r.wave.in_trace, e.in_trace,
            "`{}` must agree with the VCD, not the FST",
            e.path
        );
    }
}

#[test]
fn source_text_loads() {
    let s = session();
    let g = s.scope_graph("picorv32_soc.g_lane[0]").unwrap();
    // file 0 is the wrapper; ensure we can read some source.
    let text = s.source_text(0).unwrap();
    assert!(text.contains("module"));
    let _ = g;
}

/// `source_text(0)` for a source root where that file is whatever `make` puts there. Fails
/// instead of hanging if the read never returns.
fn source_text_error(test: &str, make: impl Fn(&Path)) -> String {
    let root = std::env::temp_dir().join(format!("svxprobe-gui-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let s = Session::load(
        &fixture("golden/hierarchy.json"),
        &fixture("traces/picorv32_soc.fst"),
        vec![],
        &root,
    )
    .unwrap();
    let file = s.source_files().into_iter().find(|f| f.id == 0).unwrap();
    let path = root.join(file.path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    make(&path);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(s.source_text(0).map_err(|e| format!("{e:#}"))));
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .expect("source_text should return")
        .expect_err("not a regular file")
}

#[test]
fn source_text_refuses_a_directory() {
    let e = source_text_error("source-dir", |p| std::fs::create_dir(p).unwrap());
    assert!(e.contains("is not a regular file"), "{e}");
}

// Opening a named pipe waits for a writer, so the check has to come first (#337).
#[cfg(unix)]
#[test]
fn source_text_refuses_a_named_pipe() {
    let mkfifo = |p: &Path| {
        let status = std::process::Command::new("mkfifo").arg(p).status();
        assert!(status.unwrap().success());
    };
    let e = source_text_error("source-fifo", mkfifo);
    assert!(e.contains("is not a regular file"), "{e}");

    let e = source_text_error("source-fifo-link", |p| {
        let fifo = p.with_extension("fifo");
        mkfifo(&fifo);
        std::os::unix::fs::symlink(&fifo, p).unwrap();
    });
    assert!(e.contains("is not a regular file"), "{e}");
}

#[test]
fn hierarchy_tree_is_lazy_and_navigable() {
    let s = session();

    // depth 1: the top plus its direct structural children. A generate-for's
    // array container (`g_lane`) is hoisted away (#107) — the per-iteration
    // scopes are the tree levels, mirroring the schematic's GenBlock dissolve
    // but stopping at the iterations. Grandchildren are not fetched but
    // flagged expandable so the frontend loads them lazily.
    let root = s.hierarchy_tree("picorv32_soc", 1).expect("tree root");
    assert_eq!(root.label, "picorv32_soc");
    assert_eq!(root.path, "picorv32_soc");
    assert!(root.expandable);
    let labels: Vec<&str> = root.children.iter().map(|c| c.label.as_str()).collect();
    assert!(!labels.contains(&"g_lane"), "container hoisted: {labels:?}");
    assert!(labels.contains(&"g_lane[1]"), "children: {labels:?}");
    let lane0 = root
        .children
        .iter()
        .find(|c| c.label == "g_lane[0]")
        .expect("iteration child");
    assert!(lane0.expandable, "iteration has instances below");
    assert!(lane0.children.is_empty(), "depth-1 stops here (lazy)");

    // depth 2 reaches the iterations' instances in one call.
    let deep = s.hierarchy_tree("picorv32_soc", 2).expect("tree root");
    let lane0 = deep
        .children
        .iter()
        .find(|c| c.label == "g_lane[0]")
        .unwrap();
    assert!(
        lane0.children.iter().any(|c| c.label == "core"),
        "instances: {:?}",
        lane0.children.iter().map(|c| &c.label).collect::<Vec<_>>()
    );

    // Expanding a child = re-querying with its path (what the frontend does).
    let lane = s
        .hierarchy_tree("picorv32_soc.g_lane[0]", 1)
        .expect("lane subtree");
    let labels: Vec<&str> = lane.children.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"core"), "children: {labels:?}");
    assert!(labels.contains(&"memory"), "children: {labels:?}");
    // A bare interface bundle is a navigable scope now (#97) — it drills into
    // its modport views — so the tree lists it alongside the instances.
    assert!(labels.contains(&"bus"), "children: {labels:?}");
    let core = lane.children.iter().find(|c| c.label == "core").unwrap();
    assert_eq!(core.module.as_deref(), Some("picorv32"), "module sublabel");

    // Every tree node's path opens as a schematic scope.
    for c in &lane.children {
        assert!(s.scope_graph(&c.path).is_some(), "{} is navigable", c.path);
    }

    // Unknown scopes yield None; a bare interface bundle resolves (#97).
    assert!(s.hierarchy_tree("nope", 1).is_none());
    assert!(s.hierarchy_tree("picorv32_soc.g_lane[0].bus", 1).is_some());
}

// A tree row is identified by its path, and the row map in `tree.ts` is path-keyed, so
// rows that repeat a path are dead clicks — only the last of them can ever highlight
// (#178). g_lane[0] carries several real rows (core/memory/bus); their paths must be
// distinct.
#[test]
fn tree_rows_never_repeat_a_path() {
    let s = session();
    let core = s
        .hierarchy_tree("picorv32_soc.g_lane[0]", 1)
        .expect("lane subtree");

    let paths: Vec<&str> = core.children.iter().map(|c| c.path.as_str()).collect();
    let mut uniq = paths.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), paths.len(), "duplicate tree rows: {paths:?}");
}

// A generate block that holds only logic (`genblk1/2/3` — assigns and a comb, no
// instance or interface) is a syntactic wrapper, not a navigable design scope (#184).
// core (picorv32) is all logic, so after pruning it is a leaf: no genblk row appears,
// and addressing one directly resolves nothing — the frontend then walks up to the
// enclosing module, where the logic already renders dissolved.
#[test]
fn logic_only_generate_blocks_are_pruned_from_the_tree() {
    let s = session();
    let core = s
        .hierarchy_tree("picorv32_soc.g_lane[0].core", 1)
        .expect("core subtree");

    let genblks: Vec<&str> = core
        .children
        .iter()
        .map(|c| c.label.as_str())
        .filter(|l| l.starts_with("genblk"))
        .collect();
    assert!(
        genblks.is_empty(),
        "logic-only genblk rows leaked: {genblks:?}"
    );

    assert!(
        s.hierarchy_tree("picorv32_soc.g_lane[0].core.genblk3", 1)
            .is_none(),
        "a logic-only genblk must not resolve as a tree scope"
    );
    assert!(
        s.scope_graph("picorv32_soc.g_lane[0].core.genblk3")
            .is_none(),
        "a logic-only genblk must not resolve as a schematic scope"
    );
}

// The prune is contents-based, not keyword-based: a generate block that holds
// instances stays navigable. g_lane[0] is itself a GenBlock (a generate-for iteration)
// but holds core/memory/bus — the tool's most useful view. #184 must not touch it.
#[test]
fn instance_bearing_generate_blocks_stay_navigable() {
    let s = session();
    let top = s.hierarchy_tree("picorv32_soc", 1).unwrap();
    assert!(
        top.children.iter().any(|c| c.label == "g_lane[0]"),
        "instance-bearing generate iteration must stay a tree row: {:?}",
        top.children.iter().map(|c| &c.label).collect::<Vec<_>>()
    );
    assert!(s.scope_graph("picorv32_soc.g_lane[0]").is_some());
}

/// Set in CI, where a missing harness has to fail the tests below, not skip them.
const REQUIRE_HARNESS_ENV: &str = "SVXPROBE_REQUIRE_HARNESS";

/// Whether the harness the app would spawn runs here. Says so on the real stderr,
/// because `eprintln!` in a passing test is captured and a skip would go unnoticed.
fn harness_available(test: &str) -> bool {
    let bin = harness_bin();
    let runs = std::process::Command::new(&bin)
        .arg("--help")
        .output()
        .is_ok_and(|o| o.status.success());
    let required = std::env::var_os(REQUIRE_HARNESS_ENV).is_some_and(|v| !v.is_empty());
    assert!(
        runs || !required,
        "{REQUIRE_HARNESS_ENV} is set, but the harness {bin:?} does not run"
    );
    let note = if runs {
        format!("{test}: running the harness {bin:?}\n")
    } else {
        format!("{test}: SKIPPED, no harness {bin:?} (put it on PATH or set {HARNESS_ENV})\n")
    };
    std::io::stderr().write_all(note.as_bytes()).unwrap();
    runs
}

#[test]
fn elaborate_and_load_runs_the_harness() {
    if !harness_available("elaborate_and_load_runs_the_harness") {
        return;
    }
    let (s, report) = Session::elaborate_and_load(
        &fixture("picorv32_soc.f"),
        "picorv32_soc",
        &[],
        &fixture("traces/picorv32_soc.fst"),
        vec!["TOP".into(), "tb".into(), "soc_pkg".into()],
        repo_root(),
        &[], // no declared C sources (#222) ⇒ no --hls-map, pure-RTL path unchanged
    )
    .unwrap();
    assert_eq!(s.design_top(), "picorv32_soc");
    assert!(s.scope_graph("picorv32_soc.g_lane[0]").is_some());
    // Only the core has a time scale. That leaves no hole, so it is not an error.
    assert_eq!(report.errors, 0, "{}", report.messages);

    // A bad top must surface the harness error, not a silent empty design.
    let err = Session::elaborate_and_load(
        &fixture("picorv32_soc.f"),
        "no_such_top",
        &[],
        &fixture("traces/picorv32_soc.fst"),
        vec![],
        repo_root(),
        &[],
    );
    assert!(err.is_err(), "unknown top should fail loudly");
}

// The design loads all the same, so this report is the only sign of the hole (#338).
#[test]
fn elaborate_and_load_reports_a_missing_module() {
    if !harness_available("elaborate_and_load_reports_a_missing_module") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("svxprobe-gui-hole-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("soc.f");
    std::fs::write(&list, "soc.sv\n+libext+.v\n").unwrap();
    std::fs::write(
        dir.join("soc.sv"),
        "module soc(input clk);\n  gone u_gone(.clk);\nendmodule\n",
    )
    .unwrap();
    let list = list.to_str().unwrap();
    let (s, report) = Session::elaborate_and_load(list, "soc", &[], "", vec![], &dir, &[]).unwrap();
    assert_eq!(s.design_top(), "soc");
    assert_eq!(report.errors, 1);
    let messages = report.messages;
    assert!(messages.contains("unknown module 'gone'"), "{messages}");
    assert!(
        messages.contains("'+libext+.v' is not supported"),
        "{messages}"
    );
}

// The two sides once disagreed here: the harness wrote -1 and the loader refused it (#331).
#[test]
fn elaborate_and_load_names_a_negative_enum_value() {
    if !harness_available("elaborate_and_load_names_a_negative_enum_value") {
        return;
    }
    let (s, _) = Session::elaborate_and_load(
        &fixture("../neg_enum/neg_enum.f"),
        "neg_enum",
        &[],
        &fixture("../neg_enum/traces/neg_enum.vcd"),
        vec![],
        repo_root(),
        &[],
    )
    .unwrap();
    let wave = s.probe_node("neg_enum.state", None).unwrap().wave;
    let members = wave.enum_map.expect("the enum has a table");
    let shown: Vec<&str> = s
        .signal_values(wave.signal_ref)
        .unwrap()
        .values
        .iter()
        .map(|v| u64::from_str_radix(v, 2).unwrap())
        .map(|bits| members.iter().find(|m| m.value == bits).unwrap())
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(shown, ["IDLE", "BUSY", "ERR"]);
}

/// A session on `files`, which the harness elaborates (top `m`, the first file) just as
/// they are. Its trace is of another design.
fn session_on(test: &str, files: &[(&str, &[u8])], hls_src: &[&str]) -> (Session, PathBuf) {
    let root = std::env::temp_dir().join(format!("svxprobe-gui-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
    std::fs::write(root.join("m.f"), format!("\"{}\"\n", path(files[0].0))).unwrap();
    let hls_src: Vec<String> = hls_src.iter().map(|name| path(name)).collect();
    let trace = fixture("../neg_enum/traces/neg_enum.vcd");
    let s = Session::elaborate_and_load(&path("m.f"), "m", &[], &trace, vec![], &root, &hls_src);
    (s.unwrap().0, root)
}

/// The lines a source pane shows for `text`, as the characters a browser counts.
fn shown_lines(text: &str) -> Vec<Vec<u16>> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.split('\n')
        .map(|l| l.encode_utf16().collect())
        .collect()
}

/// Click on each `word` of `file` and return the paths that answer.
fn click(s: &Session, file: u32, word: &str) -> Vec<String> {
    let word: Vec<u16> = word.encode_utf16().collect();
    let mut paths = Vec::new();
    for (line, text) in (1..).zip(shown_lines(&s.source_text(file).unwrap())) {
        for (col, at) in (1..).zip(text.windows(word.len())) {
            if at == word {
                let probe = s.probe_source(file, line, col, None).unwrap();
                paths.push(probe.map(|r| r.anchor.path).unwrap_or_default());
            }
        }
    }
    paths
}

// Every line has a character that is not ASCII, so that a wrong count anywhere before a
// name moves its click to a neighbour.
const NON_ASCII_RTL: &str = "// \u{a9} Andr\u{e9}\u{e9}\u{e9}\u{e9}
module m(input logic clk, output logic q); // \u{e9}
/* \u{e9}\u{b1} */ logic early; /* \u{e9} */ logic late;
/* \u{e9} */ always_ff @(posedge clk) begin late <= early; /* \u{b5} */ q <= late; end
endmodule
";

#[test]
fn source_clicks_and_names_land_right_in_any_encoding() {
    if !harness_available("source_clicks_and_names_land_right_in_any_encoding") {
        return;
    }
    let utf8 = NON_ASCII_RTL.as_bytes().to_vec();
    let latin1: Vec<u8> = NON_ASCII_RTL.chars().map(|c| c as u8).collect();
    // Four bytes in UTF-8, but two characters to a browser and one to everybody else.
    let wide = NON_ASCII_RTL.replace('\u{e9}', "\u{1f600}").into_bytes();
    let ascii = NON_ASCII_RTL.replace(|c: char| !c.is_ascii(), "-");
    let bom = b"\xef\xbb\xbf";
    let texts = [
        ("utf8", utf8.clone()),
        ("latin1", latin1.clone()),
        ("wide", wide),
        ("bom", [bom, ascii.as_bytes()].concat()),
        ("bom-utf8", [bom, utf8.as_slice()].concat()),
        // Not a line end to slang, whatever Unicode says.
        (
            "separators",
            NON_ASCII_RTL
                .replace('\u{e9}', "\u{2028}\u{85}\x0c\x0b")
                .into_bytes(),
        ),
        // Cut off in the middle of a character.
        (
            "truncated",
            ascii
                .as_bytes()
                .iter()
                .flat_map(|&b| match b {
                    b'-' => b"\xf0\x9f\x98".to_vec(),
                    _ => vec![b],
                })
                .collect(),
        ),
    ];
    for (encoding, text) in texts {
        for (ends, end) in [("lf", "\n"), ("crlf", "\r\n"), ("cr", "\r")] {
            let test = format!("{encoding}-{ends}");
            let lines: Vec<&[u8]> = text.split(|&b| b == b'\n').collect();
            let text = lines.join(end.as_bytes());
            let (s, root) = session_on(&test, &[("m.sv", &text)], &[]);

            assert_eq!(click(&s, 0, "early"), ["m.early"; 2], "{test}");
            assert_eq!(click(&s, 0, "late"), ["m.late"; 3], "{test}");
            assert_eq!(click(&s, 0, "clk"), ["m.clk"; 2], "{test}");

            let lines = shown_lines(&s.source_text(0).unwrap());
            let refs = s.name_refs(0).unwrap();
            let mut names: Vec<String> = refs
                .iter()
                .map(|r| {
                    let start = r.col as usize - 1;
                    let name = &lines[r.line as usize - 1][start..start + r.len as usize];
                    String::from_utf16(name).unwrap()
                })
                .collect();
            names.sort();
            let expected = [
                "clk", "clk", "early", "early", "late", "late", "late", "m", "q", "q",
            ];
            assert_eq!(names, expected, "{test}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[test]
fn c_source_clicks_land_right_in_any_encoding() {
    if !harness_available("c_source_clicks_land_right_in_any_encoding") {
        return;
    }
    let rtl = "// \u{e9}\nmodule m(input a, output x, output y);\n\
        assign x = a; // \u{e9} foo.cpp:2\nassign y = ~a; // foo.cpp:3\nendmodule\n";
    let c = "// \u{a9} Andr\u{e9}\u{e9}\u{e9}\u{e9}\n\
        /* \u{e9}\u{e9}\u{e9}\u{e9} */ first();\n/* \u{e9} */ second();\n\n";
    let latin1 = |s: &str| s.chars().map(|c| c as u8).collect::<Vec<u8>>();
    for (test, rtl, c) in [
        ("c-utf8", rtl.as_bytes().to_vec(), c.as_bytes().to_vec()),
        ("c-latin1", latin1(rtl), latin1(c)),
        (
            "c-bom",
            rtl.as_bytes().to_vec(),
            format!("\u{feff}{c}").into_bytes(),
        ),
        (
            "c-crlf",
            latin1(&rtl.replace('\n', "\r\n")),
            latin1(&c.replace('\n', "\r\n")),
        ),
        (
            "c-cr",
            latin1(&rtl.replace('\n', "\r")),
            latin1(&c.replace('\n', "\r")),
        ),
    ] {
        let (s, root) = session_on(test, &[("m.sv", &rtl), ("foo.cpp", &c)], &["foo.cpp"]);
        let file = |s: &Session, name: &str| {
            let files = s.source_files();
            files.iter().find(|f| f.path.ends_with(name)).unwrap().id
        };
        let cpp = file(&s, "foo.cpp");
        // Each C line belongs to the RTL line that names it.
        for (word, line) in [("first", 3), ("second", 4)] {
            let text = s.source_text(cpp).unwrap();
            let lines = shown_lines(&text);
            let word: Vec<u16> = word.encode_utf16().collect();
            let at = |l: &Vec<u16>| l.windows(word.len()).position(|w| w == word);
            let (c_line, col) = (1..)
                .zip(&lines)
                .find_map(|(n, l)| Some((n, at(l)?)))
                .unwrap();
            // The end of the line, where a wrong count is off by the most.
            for col in [1, col + 1, lines[c_line as usize - 1].len() + 1] {
                let probe = s.probe_source(cpp, c_line, col as u32, None).unwrap();
                let probe = probe.unwrap_or_else(|| panic!("{test}: nothing at {c_line}:{col}"));
                assert_eq!(probe.source.unwrap().line, line, "{test} {c_line}:{col}");
                assert_eq!(probe.mapped_source.unwrap().line, c_line, "{test}");
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

// A pane shows the text it was given until the next load. The model is of that text too.
#[test]
fn source_clicks_are_places_in_the_text_that_was_shown() {
    let root = std::env::temp_dir().join(format!("svxprobe-gui-edited-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let s = Session::load(
        &fixture("golden/hierarchy.json"),
        &fixture("traces/picorv32_soc.fst"),
        vec![],
        &root,
    )
    .unwrap();
    let e = s.probe_source(0, 27, 29, None).unwrap_err();
    assert!(e.to_string().contains("has not been read"), "{e}");
    assert!(s.source_text(0).is_err());
    assert!(s.probe_source(0, 27, 29, None).is_err());
    assert!(s.probe_source(99, 1, 1, None).is_err(), "unknown file");

    // Reading works as soon as the file is there.
    let file = s.source_files().into_iter().find(|f| f.id == 0).unwrap();
    let path = root.join(file.path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(fixture("rtl/picorv32_soc.sv"), &path).unwrap();
    let text = s.source_text(0).unwrap();

    std::fs::write(&path, "// edited meanwhile\n").unwrap();
    assert_eq!(s.source_text(0).unwrap(), text);
    let probe = s.probe_source(0, 27, 29, None).unwrap().expect("resolves");
    assert_eq!(probe.anchor.path, "picorv32_soc.g_lane[0].lane_state");
    std::fs::remove_dir_all(root).unwrap();
}
