//! Keeps the frontend's `app/src/types.ts` in step with the DTOs here (#362).
//!
//! The test writes a sample of everything the app's commands send or take to
//! `app/src/dto.samples.ts`, each marked with its TypeScript type. That file is committed,
//! and `tsc` checks it when the frontend is built. So a field that is renamed, added or
//! removed fails here first, and after an update also in `tsc` until `types.ts` agrees.
//!
//! The samples are struct literals on purpose: a new field does not compile until it has a
//! value here. Update the file with `UPDATE_DTO_SAMPLES=1 cargo test -p svxprobe-gui`.

use std::fmt::Write;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use svxprobe_gui::{
    ConeLimits, HarnessReport, NameRefDto, NodeRef, ProbeResponse, Projection, SchematicGraph,
    SignalEntry, SourceFile, SourceLoc, StartupArgs, TraceStepReq, TreeNode, WaveLink,
};
use svxprobe_model::{Dir, EnumMember, NodeKind};
use svxprobe_schematic::{PinRole, SchEdge, SchNode, SchPort, Side};
use svxprobe_wave::{SignalValues, TraceTimescale, ValueKind};

/// One line per sample; each entry is the TypeScript type and the samples of it.
#[derive(Default)]
struct Samples(String);

impl Samples {
    fn answer<T: Serialize>(&mut self, ts_type: &str, values: &[T]) {
        writeln!(self.0, "\n[").unwrap();
        for v in values {
            writeln!(self.0, "  {},", serde_json::to_string(v).unwrap()).unwrap();
        }
        writeln!(self.0, "] satisfies {ts_type}[];").unwrap();
    }

    /// What the frontend sends: written as is, and returned as the shell reads it.
    fn request<T: DeserializeOwned>(&mut self, ts_type: &str, values: &[Value]) -> Vec<T> {
        self.answer(ts_type, values);
        let read = |v: &Value| serde_json::from_value(v.clone()).unwrap();
        values.iter().map(read).collect()
    }
}

fn text(s: &str) -> Option<String> {
    Some(s.into())
}

fn port(side: Side, role: Option<PinRole>) -> SchPort {
    SchPort {
        id: 1,
        name: "d".into(),
        side,
        path: "top.d".into(),
        width: None,
        role,
        bundle: false,
        dangling: false,
        constant: None,
        more: None,
        stub: None,
    }
}

fn graph() -> SchematicGraph {
    use PinRole::*;
    let roles = [Clk, Reset, Enable, Addr, Din, Dout, Write, Read, Sel, Inv];
    // Does not compile when a role is added: list it above as well.
    let _ = |r| match r {
        Clk | Reset | Enable | Addr | Din | Dout | Write | Read | Sel | Inv => (),
    };
    let mut ports: Vec<SchPort> = roles.map(|r| port(Side::West, Some(r))).into();
    ports.push(SchPort {
        width: text("[31:0]"),
        bundle: true,
        dangling: true,
        constant: text("1'b0"),
        more: Some(3),
        stub: text("clk"),
        ..port(Side::East, None)
    });
    let plain = SchNode {
        id: 2,
        kind: NodeKind::Comb,
        label: "c".into(),
        path: "top.c".into(),
        expandable: false,
        ports: vec![],
        module: None,
        constant: None,
        modport: None,
        parent: None,
        mem_depth: None,
        mem_width: None,
        init_source: None,
        array_count: None,
        gate_count: None,
    };
    let full = SchNode {
        ports,
        module: text("m"),
        constant: text("32'd0"),
        modport: text("mem"),
        parent: Some(1),
        mem_depth: Some(512),
        mem_width: Some(32),
        init_source: text("a.hex"),
        array_count: Some(64),
        gate_count: Some(512),
        ..plain.clone()
    };
    let edge = SchEdge {
        id: 0,
        source: 1,
        target: 2,
        net: None,
        net_path: None,
        constant: None,
    };
    let full_edge = SchEdge {
        net: text("bus.valid"),
        net_path: text("top.bus.valid"),
        constant: text("1'b0"),
        ..edge.clone()
    };
    SchematicGraph {
        root: "top".into(),
        nodes: vec![plain, full],
        edges: vec![edge, full_edge],
        truncated: true,
        stubbed_nets: vec![svxprobe_gui::StubbedNet {
            name: "clk".into(),
            path: "top.clk".into(),
            fanout: 64,
        }],
        folded_arrays: vec![svxprobe_gui::FoldedArray {
            label: "g_tile[0..63]".into(),
            path: "top.g_tile".into(),
            count: 64,
        }],
        collapsed_blocks: vec![svxprobe_gui::CollapsedBlock {
            label: "comb".into(),
            path: "top.c".into(),
            gates: 512,
        }],
    }
}

fn probes() -> [ProbeResponse; 2] {
    let node = || NodeRef {
        id: 1,
        path: "top.a".into(),
        kind: "Var".into(),
    };
    let loc = || SourceLoc {
        file: 0,
        path: "a.sv".into(),
        line: 1,
        end_line: 2,
        col: 3,
        offset: 4,
        end_offset: 5,
    };
    let wave = |enum_map| WaveLink {
        in_trace: true,
        var_ref: 1,
        signal_ref: 2,
        full_name: "tb.a".into(),
        enum_map,
    };
    let member = EnumMember {
        name: "IDLE".into(),
        value: 0,
    };
    [
        ProbeResponse {
            anchor: node(),
            source: None,
            mapped_source: None,
            wave: wave(None),
            alternatives: vec![],
        },
        ProbeResponse {
            anchor: node(),
            source: Some(loc()),
            mapped_source: Some(loc()),
            wave: wave(Some(vec![member])),
            alternatives: vec![node()],
        },
    ]
}

fn samples() -> String {
    let mut s = Samples::default();
    // `top` is added by the shell, whose tests cover the whole answer.
    s.answer(
        "Omit<Loaded, \"top\">",
        &[HarnessReport {
            errors: 1,
            messages: "a.sv:1:1: error: x".into(),
        }],
    );
    s.answer("SchematicGraph", &[graph()]);
    s.answer("ProbeResponse", &probes());
    let file = |language| SourceFile {
        id: 0,
        path: "a.sv".into(),
        language,
    };
    s.answer("SourceFile", &[file(None), file(text("cpp"))]);
    s.answer(
        "NameRefDto",
        &[NameRefDto {
            line: 1,
            col: 2,
            len: 3,
            cls: "signal".into(),
        }],
    );
    let tree = |module, children| TreeNode {
        label: "a".into(),
        path: "top.a".into(),
        module,
        expandable: true,
        children,
    };
    s.answer("TreeNode", &[tree(text("m"), vec![tree(None, vec![])])]);
    // The kinds `scope_signals` lists.
    let signal = |kind, width| SignalEntry {
        path: "top.a".into(),
        name: "a".into(),
        kind,
        width,
        in_trace: true,
    };
    s.answer(
        "SignalEntry",
        &[
            signal(NodeKind::Port, None),
            signal(NodeKind::Net, None),
            signal(NodeKind::Var, None),
            signal(NodeKind::Memory, text("[31:0]")),
        ],
    );
    let values = |kind, value: &str| SignalValues {
        kind,
        times: vec![0],
        values: vec![value.into()],
    };
    s.answer(
        "SignalValues",
        &[
            values(ValueKind::Bits, "1"),
            values(ValueKind::Real, "1.5"),
            values(ValueKind::String, "a"),
            values(ValueKind::Event, ""),
        ],
    );
    s.answer(
        "TraceTimescale",
        &[TraceTimescale {
            factor: 1,
            unit: "ns".into(),
        }],
    );
    s.answer(
        "StartupArgs",
        &[StartupArgs {
            filelist: "a.f".into(),
            top: "top".into(),
            incdirs: vec!["inc".into()],
            trace: "a.vcd".into(),
            src_root: ".".into(),
        }],
    );

    // An optional field that is misspelled reads as absent, so check that each arrives.
    let full = json!({"path": "top.a", "dir": "in", "depth": 1, "fanout": 2});
    let steps = [
        full,
        json!({"path": "top.a", "dir": "out"}),
        json!({"path": "top.a", "dir": "inout"}),
    ];
    let steps: Vec<TraceStepReq> = s.request("TraceStep", &steps);
    assert_eq!((steps[0].depth, steps[0].fanout), (Some(1), Some(2)));
    assert_eq!((steps[1].depth, steps[1].fanout), (None, None));
    assert_eq!(
        [Dir::In, Dir::Out, Dir::Inout],
        [steps[0].dir, steps[1].dir, steps[2].dir]
    );
    let limits = [json!({"depth": 7, "fanout": 8, "boxes": 9}), json!({})];
    let limits: Vec<ConeLimits> = s.request("ConeLimits", &limits);
    let all = ConeLimits {
        depth: 7,
        fanout: 8,
        boxes: 9,
    };
    assert_eq!(limits, [all, ConeLimits::default()]);
    let views = [json!("process-level"), json!("gate-level")];
    let views: Vec<Projection> = s.request("Projection", &views);
    assert_eq!(views, [Projection::ProcessLevel, Projection::GateLevel]);

    s.answer(
        "MarkerValue",
        &[
            svxprobe_gui::MarkerValue {
                kind: ValueKind::Bits,
                value: "1010".into(),
                prev: Some("0000".into()),
            },
            svxprobe_gui::MarkerValue {
                kind: ValueKind::Real,
                value: "1.5".into(),
                prev: None,
            },
        ],
    );
    let slices = [json!({"hi": 7, "lo": 0})];
    let slices: Vec<svxprobe_gui::BitSlice> = s.request("BitSlice", &slices);
    assert_eq!(slices, [svxprobe_gui::BitSlice { hi: 7, lo: 0 }]);
    let queries = [
        json!({"signalRef": 1}),
        json!({"signalRef": 2, "slice": {"hi": 7, "lo": 0}}),
    ];
    let queries: Vec<svxprobe_gui::SignalQuery> = s.request("SignalQuery", &queries);
    assert_eq!(queries[0].slice, None);
    assert_eq!(
        queries[1].slice,
        Some(svxprobe_gui::BitSlice { hi: 7, lo: 0 })
    );
    let lods = [
        json!({
            "globalFanout": 24,
            "arrayFold": 12,
            "gateBudget": 500,
            "expandedNets": ["top.clk"],
            "expandedArrays": ["top.g_tile"],
            "expandedBlocks": ["top.comb0"],
        }),
        json!({}),
    ];
    let lods: Vec<svxprobe_gui::ScopeLod> = s.request("ScopeLod", &lods);
    assert_eq!(lods[0].global_fanout, 24);
    assert_eq!(lods[1], svxprobe_gui::ScopeLod::default());
    s.0
}

#[test]
fn the_frontend_s_samples_are_current() {
    let body = samples();
    let mut types: Vec<&str> = body
        .lines()
        .filter_map(|l| l.strip_prefix("] satisfies ")?.strip_suffix("[];"))
        .map(|t| if t.starts_with("Omit") { "Loaded" } else { t })
        .collect();
    types.sort_unstable();
    let new = format!(
        "// Written by core/crates/gui/tests/dto_samples.rs, which says what it is for. Do not \
         edit.\nimport type {{\n  {},\n}} from \"./types\";\n{body}",
        types.join(",\n  ")
    );
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/src/dto.samples.ts");
    if std::env::var_os("UPDATE_DTO_SAMPLES").is_some() {
        std::fs::write(&file, &new).unwrap();
    }
    assert!(
        std::fs::read_to_string(&file).unwrap() == new,
        "app/src/dto.samples.ts is out of date. Run this test with UPDATE_DTO_SAMPLES=1, then \
         `npx tsc` in app/, and make src/types.ts agree."
    );
}
