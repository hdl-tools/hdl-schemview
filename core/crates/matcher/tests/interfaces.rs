//! Signals seen through an interface port (#341): its connection in the model says which
//! interface they belong to, never a name.

mod common;

use common::{link, model, to, vcd_links};
use svxprobe_matcher::Rule;

/// Header written by Verilator 5.040 for
///
/// ```systemverilog
/// interface bus_if; parameter W = 4; logic valid, ready; modport s(…); endinterface
/// module leaf(bus_if.s r); logic valid; … endmodule
/// module cons(bus_if b); logic valid; leaf l(.r(b)); … endmodule
/// module arr(bus_if a [3:2]); logic valid; … endmodule
/// module top(input logic clk);
///   bus_if ifs(); bus_if ifa [0:1] (); cons u(.b(ifs)); arr v(.a(ifa)); …
/// endmodule
/// ```
const VERILATOR_VCD: &str = "\
$timescale 1ps $end
$scope module tb $end
$var wire 1 # clk $end
$scope module dut $end
$var wire 1 # clk $end
$scope module ifs $end
$var wire 32 % W [31:0] $end
$var wire 1 # valid $end
$var wire 1 & ready $end
$upscope $end
$scope module ifa[0] $end
$var wire 32 % W [31:0] $end
$var wire 1 $ valid $end
$var wire 1 ( ready $end
$upscope $end
$scope module ifa[1] $end
$var wire 32 % W [31:0] $end
$var wire 1 # valid $end
$var wire 1 ' ready $end
$upscope $end
$scope module u $end
$scope module b $end
$var wire 32 % W [31:0] $end
$var wire 1 # valid $end
$var wire 1 & ready $end
$upscope $end
$var wire 1 $ valid $end
$scope module l $end
$scope module r $end
$var wire 32 % W [31:0] $end
$var wire 1 # valid $end
$var wire 1 & ready $end
$upscope $end
$var wire 1 $ valid $end
$upscope $end
$upscope $end
$scope module v $end
$scope module a[2] $end
$var wire 32 % W [31:0] $end
$var wire 1 # valid $end
$var wire 1 ' ready $end
$upscope $end
$scope module a[3] $end
$var wire 32 % W [31:0] $end
$var wire 1 $ valid $end
$var wire 1 ( ready $end
$upscope $end
$var wire 1 # valid $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
";

const VERILATOR_MODEL: &[(&str, &str)] = &[
    ("Instance", "top"),
    ("Port", "top.clk"),
    ("Interface", "top.ifs"),
    ("Param", "top.ifs.W"),
    ("Var", "top.ifs.valid"),
    ("Var", "top.ifs.ready"),
    ("Interface", "top.ifa[0]"),
    ("Param", "top.ifa[0].W"),
    ("Var", "top.ifa[0].valid"),
    ("Var", "top.ifa[0].ready"),
    ("Interface", "top.ifa[1]"),
    ("Param", "top.ifa[1].W"),
    ("Var", "top.ifa[1].valid"),
    ("Var", "top.ifa[1].ready"),
    ("Instance", "top.u"),
    ("->top.ifs", "top.u.b"),
    ("Var", "top.u.valid"),
    ("Instance", "top.u.l"),
    ("->top.ifs", "top.u.l.r"),
    ("Var", "top.u.l.valid"),
    ("Instance", "top.v"),
    ("->top.ifa[1]", "top.v.a[2]"),
    ("->top.ifa[0]", "top.v.a[3]"),
    ("Var", "top.v.valid"),
];

#[test]
fn every_member_is_the_one_of_the_connected_interface() {
    let mut design = model(VERILATOR_MODEL);
    let (links, report) = vcd_links(&mut design, "interfaces.vcd", VERILATOR_VCD);

    assert_eq!(report.anchor, ["tb", "dut"]);
    assert_eq!((report.unmatched, report.mystery), (0, 0));
    // `W` of three interfaces, and of four ports.
    assert_eq!(report.excluded_parameter, 7);
    assert_eq!(report.matched_alias, 8);
    assert_eq!(report.rule_counts.get(&Rule::InterfaceAlias), Some(&8));
    for (signal, node) in [
        ("u.b.valid", "ifs.valid"),
        ("u.b.ready", "ifs.ready"),
        ("u.valid", "u.valid"),
        ("u.l.r.valid", "ifs.valid"),
        ("u.l.r.ready", "ifs.ready"),
        ("u.l.valid", "u.l.valid"),
        ("v.a[2].valid", "ifa[1].valid"),
        ("v.a[3].valid", "ifa[0].valid"),
        ("v.a[3].ready", "ifa[0].ready"),
        ("v.valid", "v.valid"),
    ] {
        let (signal, node) = (format!("tb.dut.{signal}"), format!("top.{node}"));
        assert_eq!(links[&signal], Some(node), "{signal}");
    }
}

/// Not even if the port has the interface's name, or the holder the member's.
#[test]
fn a_port_without_a_connection_is_unmatched() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.bus"),
        ("Var", "top.bus.valid"),
        ("Var", "top.bus.ready"),
        ("Instance", "top.u"),
        ("Interface", "top.u.bus"),
        ("Var", "top.u.valid"),
    ];
    let (got, report) = link(nodes, &["u.bus.valid", "u.bus.ready"]);
    assert_eq!(got, [None, None]);
    assert_eq!((report.matched(), report.unmatched), (0, 2));
}

/// The model has a struct as one node, the trace a signal per member.
#[test]
fn a_member_the_interface_lacks_is_unmatched() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.ifs"),
        ("Var", "top.ifs.st"),
        ("Var", "top.ifs.a"),
        ("Instance", "top.u"),
        ("->top.ifs", "top.u.b"),
        ("Var", "top.u.st"),
        ("Var", "top.u.a"),
    ];
    let (got, _) = link(nodes, &["u.b.st.a", "u.b.none", "u.st.a", "ifs.st.a"]);
    assert_eq!(got, [None, None, None, None]);
}

/// A port of an interface that is itself seen through a port, and what the interface holds
/// besides signals: an unnamed generate block, one level deeper in the trace (#323), and
/// the locals of unnamed procedural blocks (#322).
#[test]
fn everything_in_the_interface_is_found_through_any_number_of_ports() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.ifs"),
        ("Memory", "top.ifs.m"),
        ("GenBlock", "top.ifs.genblk1"),
        ("Var", "top.ifs.genblk1.hh"),
        ("Var", "top.ifs.$blk1.k"),
        ("Interface", "top.wi"),
        ("->top.ifs", "top.wi.b"),
        ("Var", "top.wi.q"),
        ("Instance", "top.u"),
        ("->top.wi", "top.u.w"),
    ];
    let members = ["m.[1]", "genblk1.genblk1.hh", "unnamedblk4.k"];
    let expected = ["m", "genblk1.hh", "$blk1.k"].map(|m| to(&format!("top.ifs.{m}")));
    for port in ["ifs", "wi.b", "u.w.b"] {
        let names = members.map(|m| format!("{port}.{m}"));
        let (got, _) = link(nodes, &names.each_ref().map(String::as_str));
        assert_eq!(got, expected, "{port}");
    }
    assert_eq!(link(nodes, &["u.w.q"]).0, [to("top.wi.q")]);
}

/// The trace leaves out the generate level, so only the port names the interface exactly.
/// That does not make its signals another one's.
#[test]
fn a_view_does_not_take_the_interfaces_own_signal() {
    let nodes = &[
        ("Instance", "top"),
        ("GenBlock", "top.genblk1"),
        ("Interface", "top.genblk1.ifs"),
        ("Var", "top.genblk1.ifs.d"),
        ("Instance", "top.u"),
        ("->top.genblk1.ifs", "top.u.b"),
    ];
    let (got, _) = link(nodes, &["ifs.d", "u.b.d"]);
    assert_eq!(got, [to("top.genblk1.ifs.d"), to("top.genblk1.ifs.d")]);
}

/// Whichever comes last in the trace.
#[test]
fn the_interfaces_own_signal_wins_over_a_view() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.ifs"),
        ("Var", "top.ifs.d"),
        ("Instance", "top.u"),
        ("->top.ifs", "top.u.b"),
    ];
    for names in [["ifs.d", "u.b.d"], ["u.b.d", "ifs.d"]] {
        let mut design = model(nodes);
        common::run(&mut design, &common::trace(&names));
        let shown = design.wave_index.signal_of(2).unwrap();
        assert_eq!(names[shown.0 as usize], "ifs.d");
    }
}
