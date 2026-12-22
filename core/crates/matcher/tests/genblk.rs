//! Unnamed generate blocks (`genblkN`) in the matcher (#323). The committed fixture
//! traces hold no such scope, so the gate never reaches these rules.

use std::path::Path;

use svxprobe_matcher::{run_match, MatchOptions, MatchReport, Rule};
use svxprobe_model::{Design, WaveSignalRef};
use svxprobe_wave::{LoadedWave, WaveVar};

/// A model from `(kind, path)` pairs, parents first.
fn model(nodes: &[(&str, &str)]) -> Design {
    let id_of = |path: &str| nodes.iter().position(|&(_, p)| p == path);
    let nodes: Vec<String> = nodes
        .iter()
        .enumerate()
        .map(|(id, (kind, path))| {
            let (parent, name) = path.rsplit_once('.').unwrap_or(("", path));
            let parent = id_of(parent).map_or("null".to_string(), |p| p.to_string());
            format!(
                r#"{{"id":{id},"kind":"{kind}","name":"{name}","path":"{path}","parent":{parent},"symbol_key":"{path}"}}"#
            )
        })
        .collect();
    let doc = format!(
        r#"{{"schema_version":1,"design":"top","files":[],"nodes":[{}]}}"#,
        nodes.join(",")
    );
    svxprobe_ingest::from_slice(doc.as_bytes()).unwrap()
}

/// Trace signals under `tb.dut`, whose `var_ref` is their position in `names`.
fn trace(names: &[&str]) -> Vec<WaveVar> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| WaveVar {
            var_ref: i as u32,
            signal_ref: i as u32,
            full_name: format!("tb.dut.{name}"),
            is_parameter: false,
        })
        .collect()
}

fn run(design: &mut Design, signals: &[WaveVar]) -> MatchReport {
    let opts = MatchOptions {
        excluded_scopes: vec!["tb".into()],
        anchor: Some(vec!["tb".into(), "dut".into()]),
    };
    run_match(design, signals, &opts)
}

/// Path of the node each of `names` is linked to, `None` if it is not.
fn links(design: &Design, names: &[&str]) -> Vec<Option<String>> {
    (0..names.len() as u64)
        .map(|i| {
            let id = design.wave_index.node_of(WaveSignalRef(i))?;
            Some(design.node(id)?.path.clone())
        })
        .collect()
}

/// Match `names` in both orders, assert that the order does not matter, and return
/// the links in the order of `names`.
fn link(nodes: &[(&str, &str)], names: &[&str]) -> (Vec<Option<String>>, MatchReport) {
    let mut forward = model(nodes);
    let report = run(&mut forward, &trace(names));
    let got = links(&forward, names);

    let reversed: Vec<&str> = names.iter().rev().copied().collect();
    let mut backward = model(nodes);
    run(&mut backward, &trace(&reversed));
    let mut back = links(&backward, &reversed);
    back.reverse();
    assert_eq!(got, back, "links depend on the signal order");
    (got, report)
}

fn to(path: &str) -> Option<String> {
    Some(path.to_string())
}

/// Header written by Verilator 5.040 for a `top` with an outer `cnt`, an unnamed
/// `if` block declaring its own `cnt` and a memory, and an `if (E) if (F) begin`
/// whose inner `begin` Verilator gives a level of its own.
const VERILATOR_VCD: &str = "\
$timescale 1ps $end
$scope module tb $end
$scope module dut $end
$var wire 1 # clk $end
$var wire 8 $ cnt [7:0] $end
$scope module genblk1 $end
$var wire 4 % cnt [3:0] $end
$var wire 4 & mem[0] [3:0] $end
$var wire 4 ' mem[1] [3:0] $end
$upscope $end
$scope module genblk2 $end
$scope module genblk1 $end
$var wire 1 ( dn $end
$upscope $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
";

const VERILATOR_MODEL: &[(&str, &str)] = &[
    ("Instance", "top"),
    ("Port", "top.clk"),
    ("Var", "top.cnt"),
    ("GenBlock", "top.genblk1"),
    ("Var", "top.genblk1.cnt"),
    ("Memory", "top.genblk1.mem"),
    ("GenBlock", "top.genblk2"),
    ("Var", "top.genblk2.dn"),
];

#[test]
fn a_verilator_vcd_matches_at_the_path_it_names() {
    let vcd = Path::new(env!("CARGO_TARGET_TMPDIR")).join("genblk.vcd");
    std::fs::write(&vcd, VERILATOR_VCD).unwrap();
    let signals = LoadedWave::open(vcd.to_str().unwrap()).unwrap().signals();

    let mut design = model(VERILATOR_MODEL);
    let opts = MatchOptions {
        excluded_scopes: vec!["tb".into()],
        anchor: None,
    };
    let report = run_match(&mut design, &signals, &opts);

    assert_eq!(report.anchor, ["tb", "dut"]);
    assert_eq!(report.unmatched, 0, "{:?}", report.unmatched_samples);
    assert_eq!(report.matched_direct, signals.len());
    // Only the level Verilator adds needed the rule.
    assert_eq!(report.rule_counts.get(&Rule::GenBlockFlatten), Some(&1));
    for (signal, node) in [
        ("tb.dut.cnt", "top.cnt"),
        ("tb.dut.genblk1.cnt", "top.genblk1.cnt"),
        ("tb.dut.genblk1.mem.[1]", "top.genblk1.mem"),
        ("tb.dut.genblk2.genblk1.dn", "top.genblk2.dn"),
    ] {
        let var = signals.iter().find(|s| s.full_name == signal).unwrap();
        let id = design.wave_index.node_of(WaveSignalRef(var.var_ref.into()));
        let path = id.map(|id| design.node(id).unwrap().path.as_str());
        assert_eq!(path, Some(node), "{signal}");
    }
}

#[test]
fn a_trace_without_the_level_matches_the_only_signal_it_can_mean() {
    let (got, report) = link(
        &[
            ("Instance", "top"),
            ("GenBlock", "top.genblk1"),
            ("Var", "top.genblk1.cnt"),
            ("Memory", "top.genblk1.mem"),
            ("GenBlock", "top.genblk2"),
            ("Var", "top.genblk2.a"),
            ("GenBlock", "top.genblk3"),
            ("Var", "top.genblk3.a"),
        ],
        &["cnt", "mem.[0]", "mem.[1]", "a"],
    );
    let mem = to("top.genblk1.mem");
    // `a` is declared in two blocks, so nothing says which one it is.
    assert_eq!(got, [to("top.genblk1.cnt"), mem.clone(), mem, None]);
    assert_eq!(report.rule_counts.get(&Rule::GenBlockFlatten), Some(&3));
}

#[test]
fn a_level_the_model_lacks_is_dropped() {
    let (got, _) = link(
        &[("Instance", "top"), ("Var", "top.foo"), ("Var", "top.bar")],
        // Two blocks declaring `bar` cannot both be the one node.
        &["genblk1.foo", "genblk1.bar", "genblk2.bar"],
    );
    assert_eq!(got, [to("top.foo"), None, None]);
}

#[test]
fn a_block_signal_never_takes_a_traced_outer_signal() {
    let (got, report) = link(
        &[("Instance", "top"), ("Var", "top.cnt")],
        &["genblk1.cnt", "cnt", "genblk1.genblk1.cnt"],
    );
    assert_eq!(got, [None, to("top.cnt"), None]);
    assert_eq!(report.unmatched, 2);
    assert_eq!(report.matched_direct, 1);

    // The other direction: `cnt` is not the block's `cnt` when both are traced.
    let (got, _) = link(
        &[
            ("Instance", "top"),
            ("GenBlock", "top.genblk1"),
            ("Var", "top.genblk1.cnt"),
        ],
        &["cnt", "genblk1.cnt"],
    );
    assert_eq!(got, [None, to("top.genblk1.cnt")]);
}

#[test]
fn a_block_the_model_has_is_not_dropped() {
    // The model knows `genblk1` and that it declares no `cnt`; the outer one is a
    // different signal even though the trace does not hold it.
    let (got, _) = link(
        &[
            ("Instance", "top"),
            ("Var", "top.cnt"),
            ("GenBlock", "top.genblk1"),
            ("Var", "top.genblk1.x"),
        ],
        &["genblk1.x", "genblk1.cnt"],
    );
    assert_eq!(got, [to("top.genblk1.x"), None]);
}

#[test]
fn only_the_levels_the_model_lacks_are_dropped() {
    // `if (A) if (B) begin y; s; if (C) begin x; end end`, as Verilator 5.040 and
    // the harness name it: the trace has one level more throughout.
    let (got, report) = link(
        &[
            ("Instance", "top"),
            ("Var", "top.y"),
            ("GenBlock", "top.genblk1"),
            ("Var", "top.genblk1.y"),
            ("Instance", "top.genblk1.s"),
            ("Var", "top.genblk1.s.q"),
            ("GenBlock", "top.genblk1.genblk1"),
            ("Var", "top.genblk1.genblk1.x"),
        ],
        &[
            "genblk1.genblk1.y",
            "genblk1.genblk1.s.q",
            "genblk1.genblk1.genblk1.x",
        ],
    );
    assert_eq!(
        got,
        [
            to("top.genblk1.y"),
            to("top.genblk1.s.q"),
            to("top.genblk1.genblk1.x")
        ]
    );
    assert_eq!(report.hit_rate(), 1.0);
}

#[test]
fn a_block_parameter_is_excluded_rather_than_linked_outside() {
    let (got, report) = link(
        &[
            ("Instance", "top"),
            ("Var", "top.W"),
            ("GenBlock", "top.genblk1"),
            ("Param", "top.genblk1.W"),
            ("GenBlock", "top.genblk2"),
            ("Param", "top.genblk2.D"),
        ],
        // The second is a parameter behind a level only the trace has.
        &["genblk1.W", "genblk2.genblk1.D"],
    );
    assert_eq!(got, [None, None]);
    assert_eq!((report.excluded_parameter, report.unmatched), (2, 0));
}

#[test]
fn an_interface_seen_from_inside_a_block_still_matches() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.bus"),
        ("Var", "top.bus.d"),
        ("Param", "top.bus.W"),
        ("Var", "top.d"),
        ("GenBlock", "top.genblk1"),
        ("Instance", "top.genblk1.mem"),
        ("Interface", "top.genblk1.mem.bus"),
        ("Instance", "top.genblk1.cpu"),
        ("Interface", "top.genblk1.cpu.ibus"),
        ("Interface", "top.genblk1.ibus"),
        ("Var", "top.genblk1.ibus.d"),
    ];
    let bus = to("top.bus.d");
    let ibus = to("top.genblk1.ibus.d");

    let (got, report) = link(
        nodes,
        &["genblk1.mem.bus.d", "genblk1.cpu.ibus.d", "genblk1.d"],
    );
    // `genblk1.d` is no view, so it is not the outer `d` either.
    assert_eq!(got, [bus.clone(), ibus.clone(), None]);
    assert_eq!(report.matched_alias, 2);

    // Without the level, and with one level too many.
    let (got, _) = link(nodes, &["mem.bus.d", "cpu.ibus.d"]);
    assert_eq!(got, [bus.clone(), ibus.clone()]);
    let (got, _) = link(nodes, &["genblk1.genblk1.mem.bus.d"]);
    assert_eq!(got, [bus]);
    let (got, _) = link(nodes, &["genblk1.genblk1.cpu.ibus.d"]);
    assert_eq!(got, [ibus]);

    let (_, report) = link(nodes, &["genblk1.mem.bus.W"]);
    assert_eq!((report.excluded_parameter, report.unmatched), (1, 0));
}

/// The module and the interface both have a `clk`: the interface's is never the
/// module's, and the clash does not cost the link either.
#[test]
fn an_interface_member_is_not_the_holders_own_signal() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.bus"),
        ("Port", "top.bus.clk"),
        ("GenBlock", "top.genblk1"),
        ("Instance", "top.genblk1.a"),
        ("Port", "top.genblk1.a.clk"),
        ("Interface", "top.genblk1.a.bus"),
        ("Instance", "top.genblk1.b"),
        ("Port", "top.genblk1.b.clk"),
        ("Interface", "top.genblk1.b.p"),
    ];
    let (got, _) = link(nodes, &["genblk1.a.bus.clk", "genblk1.b.p.clk"]);
    // `b.p` views `bus` under another name, which only its connection can tell (#341).
    assert_eq!(got, [to("top.bus.clk"), None]);
}
