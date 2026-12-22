//! Escaped identifiers (#358): the model writes `\bus.valid `, a trace `bus.valid`.

mod common;

use common::{link, model, to, trace, vcd_links};
use svxprobe_matcher::detect_anchor;

/// Header written by Verilator 5.040 for
///
/// ```systemverilog
/// module top(input logic clk, output logic \bus.valid );
///   logic [3:0] \data[3] ; logic [3:0] \mem.a [0:1];
///   bi i(); sub \u.1 (.clk(clk), .\p.0 (i));
///   for (genvar i=0;i<2;i++) begin : \g.l  logic z; … end
/// endmodule
/// module tb; … top \d.ut (.clk(clk), .\bus.valid (o)); endmodule
/// ```
const VERILATOR_VCD: &str = "\
$timescale 1ps $end
$scope module tb $end
$var wire 1 # clk $end
$var wire 1 $ o $end
$scope module d.ut $end
$var wire 1 # clk $end
$var wire 1 $ bus.valid $end
$var wire 4 % data[3] [3:0] $end
$var wire 4 & mem.a[0] [3:0] $end
$var wire 4 ' mem.a[1] [3:0] $end
$scope module i $end
$var wire 1 # w $end
$upscope $end
$scope module g.l[0] $end
$var wire 1 # z $end
$upscope $end
$scope module g.l[1] $end
$var wire 1 # z $end
$upscope $end
$scope module u.1 $end
$var wire 1 # clk $end
$scope module 0 $end
$var wire 1 # w $end
$upscope $end
$var wire 1 ( r $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
";

const VERILATOR_MODEL: &[(&str, &str)] = &[
    ("Instance", "top"),
    ("Port", "top.clk"),
    ("Port", r"top.\bus.valid "),
    ("Var", r"top.\data[3] "),
    ("Memory", r"top.\mem.a "),
    ("Interface", "top.i"),
    ("Var", "top.i.w"),
    ("Instance", r"top.\u.1 "),
    ("Port", r"top.\u.1 .clk"),
    ("->top.i", r"top.\u.1 .\p.0 "),
    ("Var", r"top.\u.1 .r"),
    ("GenBlock", r"top.\g.l "),
    ("GenBlock", r"top.\g.l [0]"),
    ("Var", r"top.\g.l [0].z"),
    ("GenBlock", r"top.\g.l [1]"),
    ("Var", r"top.\g.l [1].z"),
];

#[test]
fn a_verilator_vcd_matches_the_escaped_names() {
    let mut design = model(VERILATOR_MODEL);
    let (links, report) = vcd_links(&mut design, "escaped.vcd", VERILATOR_VCD);

    assert_eq!(report.anchor, ["tb", "d", "ut"]);
    for (signal, node) in [
        ("clk", "clk"),
        ("bus.valid", r"\bus.valid "),
        ("data.[3]", r"\data[3] "),
        ("mem.a.[1]", r"\mem.a "),
        ("u.1.r", r"\u.1 .r"),
        ("g.l[1].z", r"\g.l [1].z"),
    ] {
        let (signal, node) = (format!("tb.d.ut.{signal}"), format!("top.{node}"));
        assert_eq!(links[&signal], Some(node), "{signal}");
    }
    // Verilator cuts the scope of the port `\p.0 ` to `0`, which names nothing.
    assert_eq!(links["tb.d.ut.u.1.0.w"], None);
    assert_eq!((report.unmatched, report.mystery), (1, 0));
}

#[test]
fn an_unescaped_path_of_the_same_text_wins() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", r"top.\bus.valid "),
        ("Var", r"top.\bus.ready "),
        ("Instance", "top.bus"),
        ("Var", "top.bus.valid"),
        // A scope, which is no signal and so not what the trace means.
        ("Interface", "top.bus.ready"),
    ];
    let (got, _) = link(nodes, &["bus.valid", "bus.ready"]);
    assert_eq!(got, [to("top.bus.valid"), to(r"top.\bus.ready ")]);
}

#[test]
fn two_escaped_paths_of_the_same_text_are_not_guessed() {
    let nodes = &[
        ("Instance", "top"),
        ("Instance", r"top.\a.b "),
        ("Var", r"top.\a.b .c"),
        ("Var", r"top.\a.b .d"),
        ("Instance", "top.a"),
        ("Var", r"top.a.\b.c "),
    ];
    let (got, report) = link(nodes, &["a.b.c", "a.b.d"]);
    assert_eq!(got, [None, to(r"top.\a.b .d")]);
    assert_eq!(report.unmatched, 1);
}

#[test]
fn an_escaped_parameter_is_excluded() {
    let nodes = &[("Instance", "top"), ("Param", r"top.\P.Q ")];
    let (_, report) = link(nodes, &["P.Q"]);
    assert_eq!((report.excluded_parameter, report.unmatched), (1, 0));
}

#[test]
fn an_interface_is_found_through_an_escaped_port() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", r"top.\i.f "),
        ("Var", r"top.\i.f .\v.x "),
        ("Instance", r"top.\u.1 "),
        (r"->top.\i.f ", r"top.\u.1 .\p.0 "),
    ];
    let (got, _) = link(nodes, &["u.1.p.0.v.x", "i.f.v.x"]);
    assert_eq!(got, [to(r"top.\i.f .\v.x "), to(r"top.\i.f .\v.x ")]);
}

/// The interface's member is also there under the port, by a path that names it exactly.
#[test]
fn a_member_behind_a_port_comes_before_an_escaped_name_of_the_same_text() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.i"),
        ("Var", "top.i.v"),
        ("Instance", "top.w"),
        ("->top.i", "top.w.b"),
        ("Var", r"top.w.\b.v "),
        ("Var", r"top.w.\b.x "),
    ];
    let (got, _) = link(nodes, &["w.b.v", "w.b.x"]);
    assert_eq!(got, [to("top.i.v"), to(r"top.w.\b.x ")]);
}

#[test]
fn a_name_with_several_indices_keeps_all_of_them() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", r"top.\m[0][1] "),
        ("Var", r"top.\m[1][1] "),
        ("Var", r"top.\m[1] "),
    ];
    // As the trace reader splits `m[0][1]`.
    let (got, _) = link(nodes, &["m.[0].[1]", "m.[1].[1]", "m.[1]", "m.[2]"]);
    let want = [r"top.\m[0][1] ", r"top.\m[1][1] ", r"top.\m[1] "].map(to);
    assert_eq!(got[..3], want);
    assert_eq!(got[3], None);
}

/// The signals of the DUT count for it whatever their names are.
#[test]
fn escaped_names_count_for_the_anchor() {
    let design = model(&[
        ("Instance", "top"),
        ("Var", r"top.\a.x "),
        ("Var", r"top.\a.y "),
        ("Instance", "top.sub"),
        ("Var", "top.sub.z"),
        ("Var", "top.z"),
    ]);
    let names = &["a.x", "a.y", "sub.z"];
    assert_eq!(detect_anchor(&design, &trace(names), "top"), ["tb", "dut"]);
}
