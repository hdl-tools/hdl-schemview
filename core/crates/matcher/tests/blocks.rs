//! Locals of unnamed procedural blocks in the matcher (#322). The committed fixture
//! traces hold no such scope, so the gate never reaches these rules.

mod common;

use common::{link, model, to, trace};
use svxprobe_matcher::{detect_anchor, Rule};

#[test]
fn a_name_only_one_block_declares_is_linked() {
    let nodes = &[
        ("Instance", "top"),
        ("Instance", "top.i"),
        ("Var", "top.$blk1.i"),
        ("Var", "top.$blk2.tmp"),
        ("Var", "top.nm.$blk1.j"),
    ];
    // The simulator's numbers are not the model's: it counts blocks of the whole module.
    let (got, report) = link(
        nodes,
        &["unnamedblk4.i", "unnamedblk7.tmp", "nm.unnamedblk9.j"],
    );
    assert_eq!(
        got,
        [to("top.$blk1.i"), to("top.$blk2.tmp"), to("top.nm.$blk1.j")]
    );
    assert_eq!((report.matched_direct, report.matched_alias), (3, 0));
    assert_eq!(report.rule_counts.get(&Rule::UnnamedBlock), Some(&3));
}

#[test]
fn same_named_locals_pair_in_source_order() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.$blk1.tmp"),
        ("Var", "top.$blk2.other"),
        ("Var", "top.$blk3.tmp"),
        ("Var", "top.$blk3.$blk1.tmp"),
        ("Var", "top.$blk3.$blk2.tmp"),
    ];
    // Block 10 comes after block 9, which text order would get wrong.
    let (got, _) = link(
        nodes,
        &[
            "unnamedblk9.tmp",
            "unnamedblk10.tmp",
            "unnamedblk10.unnamedblk11.tmp",
            "unnamedblk10.unnamedblk12.tmp",
        ],
    );
    assert_eq!(
        got,
        [
            to("top.$blk1.tmp"),
            to("top.$blk3.tmp"),
            to("top.$blk3.$blk1.tmp"),
            to("top.$blk3.$blk2.tmp"),
        ]
    );
}

/// The simulator left one of the blocks out, and nothing says which.
#[test]
fn same_named_locals_stay_unlinked_when_the_counts_differ() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.tmp"),
        ("Var", "top.$blk1.tmp"),
        ("Var", "top.$blk1.only"),
        ("Var", "top.$blk2.tmp"),
        ("Var", "top.$blk3.tmp"),
    ];
    let (got, report) = link(
        nodes,
        &[
            "tmp",
            "unnamedblk1.tmp",
            "unnamedblk1.only",
            "unnamedblk3.tmp",
        ],
    );
    assert_eq!(got, [to("top.tmp"), None, to("top.$blk1.only"), None]);
    assert_eq!((report.matched(), report.unmatched), (2, 2));
}

/// A block's local is never the scope's own signal, nor the other way round.
#[test]
fn a_local_never_takes_the_scopes_signal() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.tmp"),
        ("Var", "top.$blk1.k"),
        ("GenBlock", "top.g"),
        ("Var", "top.g.$blk1.tmp"),
    ];
    let (got, _) = link(nodes, &["unnamedblk1.tmp", "k", "g.unnamedblk2.tmp"]);
    assert_eq!(got, [None, None, to("top.g.$blk1.tmp")]);
}

#[test]
fn a_block_parameter_is_excluded() {
    let nodes = &[
        ("Instance", "top"),
        ("Param", "top.$blk1.W"),
        ("Var", "top.$blk1.a"),
    ];
    let (got, report) = link(nodes, &["unnamedblk1.W", "unnamedblk1.a"]);
    assert_eq!(got, [None, to("top.$blk1.a")]);
    assert_eq!((report.excluded_parameter, report.unmatched), (1, 0));
}

/// Verilator adds a level for the inner block of `if (A) if (B) begin` (#323).
#[test]
fn a_block_is_found_across_an_unnamed_generate_level() {
    let nodes = &[
        ("Instance", "top"),
        ("GenBlock", "top.genblk1"),
        ("Var", "top.genblk1.$blk1.tmp"),
    ];
    let (got, _) = link(nodes, &["genblk1.genblk1.unnamedblk1.tmp"]);
    assert_eq!(got, [to("top.genblk1.$blk1.tmp")]);
    // Two trace scopes cannot both be that one block.
    let names = &["genblk1.genblk1.unnamedblk1.tmp", "genblk1.unnamedblk2.tmp"];
    let (got, _) = link(nodes, names);
    assert_eq!(got, [None, None]);
}

/// `genblk1.genblk1` can be the model's block of that path, or its outer block with a level
/// added. Where both declare the name, only the outer one's own trace tells.
#[test]
fn an_ambiguous_generate_scope_is_not_guessed() {
    let nodes = &[
        ("Instance", "top"),
        ("GenBlock", "top.genblk1"),
        ("Var", "top.genblk1.$blk1.i"),
        ("GenBlock", "top.genblk1.genblk1"),
        ("Var", "top.genblk1.genblk1.$blk1.i"),
        ("Var", "top.genblk1.genblk1.$blk1.j"),
    ];
    let inner = "genblk1.genblk1.unnamedblk2";
    let (got, _) = link(nodes, &[&format!("{inner}.i"), &format!("{inner}.j")]);
    assert_eq!(got, [None, to("top.genblk1.genblk1.$blk1.j")]);

    let (got, _) = link(nodes, &["genblk1.unnamedblk1.i", &format!("{inner}.i")]);
    assert_eq!(
        got,
        [to("top.genblk1.$blk1.i"), to("top.genblk1.genblk1.$blk1.i")]
    );
}

/// A local that could be either of two outer blocks' is linked to neither of them.
#[test]
fn a_local_of_an_added_generate_level_is_not_guessed() {
    let nodes = &[
        ("Instance", "top"),
        ("GenBlock", "top.genblk1"),
        ("Var", "top.genblk1.$blk1.i"),
        ("GenBlock", "top.genblk1.genblk1"),
        ("Var", "top.genblk1.genblk1.$blk1.i"),
    ];
    let names = &[
        "genblk1.genblk1.genblk1.unnamedblk3.i",
        "genblk1.genblk1.unnamedblk2.i",
        "genblk1.unnamedblk1.i",
    ];
    let (got, _) = link(nodes, names);
    assert_eq!(
        got,
        [
            None,
            to("top.genblk1.genblk1.$blk1.i"),
            to("top.genblk1.$blk1.i")
        ]
    );
}

/// Verilator gives the loop variable of `lb: for (int k …)` a block below the label, and
/// a block with nothing but a type no level at all.
#[test]
fn the_nesting_may_differ() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.lb.k"),
        ("Var", "top.lb.$blk1.k"),
        ("Var", "top.$blk1.$blk1.x"),
    ];
    let names = &[
        "lb.unnamedblk1.unnamedblk2.k",
        "lb.unnamedblk1.k",
        "unnamedblk3.x",
    ];
    let (got, _) = link(nodes, names);
    assert_eq!(
        got,
        [
            to("top.lb.$blk1.k"),
            to("top.lb.k"),
            to("top.$blk1.$blk1.x")
        ]
    );

    // `x` is one block's or the other's, whatever its level says.
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.$blk1.$blk1.x"),
        ("Var", "top.$blk2.x"),
    ];
    assert_eq!(link(nodes, &["unnamedblk1.x"]).0, [None]);
}

/// Verilator numbers the `else` clause of an assertion before the pass clause.
#[test]
fn the_clauses_of_an_assertion_are_not_paired_by_order() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.chk.$blk1.seen"),
        ("Var", "top.chk.$else2.seen"),
        ("Var", "top.chk.$else2.only"),
    ];
    let names = &[
        "chk.unnamedblk1.seen",
        "chk.unnamedblk1.only",
        "chk.unnamedblk2.seen",
    ];
    let (got, _) = link(nodes, names);
    assert_eq!(got, [None, to("top.chk.$else2.only"), None]);
}

/// The model has the struct as one node, the trace a signal per member.
#[test]
fn a_struct_member_is_not_a_local_of_a_named_block() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.$blk1.s"),
        ("Var", "top.$blk2.s.a"),
        ("Var", "top.$blk2.n.a"),
    ];
    let (got, _) = link(nodes, &["unnamedblk1.s.a", "unnamedblk2.n.a"]);
    assert_eq!(got, [None, to("top.$blk2.n.a")]);

    // The struct is the outer block's, if the inner level is one Verilator added.
    let nodes = &[
        ("Instance", "top"),
        ("GenBlock", "top.genblk1"),
        ("Var", "top.genblk1.$blk1.s"),
        ("GenBlock", "top.genblk1.genblk1"),
        ("Var", "top.genblk1.genblk1.$blk1.s.a"),
    ];
    let (got, _) = link(nodes, &["genblk1.genblk1.unnamedblk1.s.a"]);
    assert_eq!(got, [None]);
}

/// The design may use Verilator's names itself. Then no segment tells what it is.
#[test]
fn a_design_with_such_names_gets_no_guess() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.unnamedblk7.a"),
        ("Var", "top.unnamedblk7.$blk1.tmp"),
        ("Var", "top.$blk1.tmp"),
    ];
    let names = &["unnamedblk7.a", "unnamedblk7.unnamedblk2.tmp"];
    assert_eq!(link(nodes, names).0, [to("top.unnamedblk7.a"), None]);
}

/// The trace names the local of a named block exactly, so it is not one of those counted.
#[test]
fn a_named_blocks_own_local_is_not_counted() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.nm.x"),
        ("Var", "top.nm.$blk1.x"),
    ];
    let (got, _) = link(nodes, &["nm.x", "nm.unnamedblk1.x"]);
    assert_eq!(got, [to("top.nm.x"), to("top.nm.$blk1.x")]);
}

#[test]
fn a_block_in_an_interface_is_found() {
    let nodes = &[
        ("Instance", "top"),
        ("Interface", "top.bus"),
        ("Var", "top.bus.$blk1.i"),
    ];
    let (got, _) = link(nodes, &["bus.unnamedblk1.i"]);
    assert_eq!(got, [to("top.bus.$blk1.i")]);
}

/// A named block can hold its local before or after an unnamed block in the same parent.
#[test]
fn a_named_block_is_not_ordered_against_its_neighbours() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.$blk1.$blk1.nm.x"),
        ("Var", "top.$blk1.nm.x"),
    ];
    let (got, _) = link(nodes, &["unnamedblk1.nm.x", "unnamedblk1.unnamedblk2.nm.x"]);
    assert_eq!(got, [None, None]);

    // In blocks that follow one another the order is clear.
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.$blk1.nm.x"),
        ("Var", "top.$blk2.nm.x"),
    ];
    let (got, _) = link(nodes, &["unnamedblk4.nm.x", "unnamedblk2.nm.x"]);
    assert_eq!(got, [to("top.$blk2.nm.x"), to("top.$blk1.nm.x")]);
}

/// Verilator wraps the body of a `repeat` in a block of its own, numbered separately.
#[test]
fn a_block_that_the_simulator_adds_is_skipped() {
    let nodes = &[
        ("Instance", "top"),
        ("Var", "top.$blk1.k"),
        ("Var", "top.$blk2.k"),
    ];
    let (got, _) = link(nodes, &["unnamedblk1_1.unnamedblk4.k", "unnamedblk3.k"]);
    assert_eq!(got, [to("top.$blk2.k"), to("top.$blk1.k")]);

    let (got, _) = link(nodes, &["unnamedblk1_1.k", "unnamedblk3.k"]);
    assert_eq!(got, [None, None]);
}

/// A memory local is one node, traced as one signal per element.
#[test]
fn every_element_of_a_local_array_is_linked() {
    let nodes = &[("Instance", "top"), ("Memory", "top.$blk1.m")];
    let (got, report) = link(nodes, &["unnamedblk1.m.[0]", "unnamedblk1.m.[1]"]);
    assert_eq!(got, [to("top.$blk1.m"), to("top.$blk1.m")]);
    assert_eq!(report.unmatched, 0);
}

/// A block with a large local array holds more signals than a small design has ports.
#[test]
fn the_dut_is_never_a_block() {
    let design = model(&[
        ("Instance", "top"),
        ("Port", "top.clk"),
        ("Memory", "top.$blk1.m"),
    ]);
    let names = &[
        "clk",
        "unnamedblk1.m.[0]",
        "unnamedblk1.m.[1]",
        "unnamedblk1.m.[2]",
    ];
    assert_eq!(detect_anchor(&design, &trace(names), "top"), ["tb", "dut"]);
}
