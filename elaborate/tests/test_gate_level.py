"""Tests for the optional gate-level projection extraction pass (#157, PR1).

The harness gains an opt-in `--gate-level` mode that decomposes process/assign
RHS expressions into gate/mux primitive nodes (ADR 0005). With the flag off the
output is byte-identical to the process-level default; these tests exercise the
flag *on* against small inline modules.
"""
from __future__ import annotations

from pathlib import Path

import pytest

from svxprobe_elaborate.elaborate import build_model
from svxprobe_elaborate.validate import _check_invariants, validate_model

GATE_KINDS = {
    "And", "Or", "Xor", "Xnor", "Nand", "Nor", "Not", "Buf",
    "Add", "Sub", "Mul", "Cmp", "Shift", "Mux",
}


def _model(tmp_path: Path, body: str, gate_level: bool = True) -> dict:
    """Elaborate a one-module design wrapping `body` (the module's contents)."""
    src = tmp_path / "m.sv"
    src.write_text(f"module m(\n{body}\nendmodule\n")
    return build_model([str(src)], top="m", gate_level=gate_level)


def _by_id(model: dict) -> dict[int, dict]:
    return {n["id"]: n for n in model["nodes"]}


def _inputs(model: dict, gate_id: int) -> list[dict]:
    """Endpoint nodes wired into `gate_id` as inputs."""
    by = _by_id(model)
    return [by[e["endpoint"]] for e in model["edges"]
            if e["port"] == gate_id and e["dir"] == "in"]


def _outputs(model: dict, gate_id: int) -> list[dict]:
    by = _by_id(model)
    return [by[e["endpoint"]] for e in model["edges"]
            if e["port"] == gate_id and e["dir"] == "out"]


def _gates(model: dict, kind: str) -> list[dict]:
    return [n for n in model["nodes"] if n["kind"] == kind]


def test_and_chain_collapses_to_one_gate(tmp_path: Path) -> None:
    """`a & b & c` is one 3-input And gate, not two chained 2-input ANDs."""
    model = _model(
        tmp_path,
        "  input logic a, b, c, output logic y);\n"
        "  assign y = a & b & c;",
    )
    gates = _gates(model, "And")
    assert len(gates) == 1, [n["kind"] for n in model["nodes"]]
    g = gates[0]
    # Sub-expression source range → cross-probe stays a lookup.
    assert g["def_range"] is not None
    # Flat child of the logic (assign) node, with a synthetic path segment.
    assert "$and" in g["path"]
    assert {n["name"] for n in _inputs(model, g["id"])} == {"a", "b", "c"}
    assert {n["name"] for n in _outputs(model, g["id"])} == {"y"}
    # Referential integrity holds for the augmented model.
    assert _check_invariants(model) == []


def _mux_edge(model: dict, gate_id: int, port: str) -> dict | None:
    for e in model["edges"]:
        if e["port"] == gate_id and e.get("mux_port") == port:
            return e
    return None


def test_gate_def_range_is_a_subexpression(tmp_path: Path) -> None:
    """A primitive's def_range is its own sub-expression span (within one line),
    not the whole assign construct — the scoped ADR-0004 relaxation of ADR 0005."""
    model = _model(
        tmp_path,
        "  input logic a, b, output logic y);\n"
        "  assign y = a & b;",
    )
    g = _gates(model, "And")[0]
    r = g["def_range"]
    assert r is not None and r["start"]["line"] == r["end"]["line"]
    # `a & b` starts after the `assign y = ` prefix, so past column 1.
    assert r["start"]["col"] > 1


def test_ternary_becomes_mux(tmp_path: Path) -> None:
    """`sel ? p : q` is one Mux: select on its own port, true→D1, false→D0."""
    model = _model(
        tmp_path,
        "  input logic sel, p, q, output logic y);\n"
        "  assign y = sel ? p : q;",
    )
    muxes = _gates(model, "Mux")
    assert len(muxes) == 1
    m = muxes[0]
    by = _by_id(model)
    assert by[_mux_edge(model, m["id"], "sel")["endpoint"]]["name"] == "sel"
    assert by[_mux_edge(model, m["id"], "d1")["endpoint"]]["name"] == "p"
    assert by[_mux_edge(model, m["id"], "d0")["endpoint"]]["name"] == "q"
    assert {n["name"] for n in _outputs(model, m["id"])} == {"y"}


def _consts(model: dict) -> list[dict]:
    return [n for n in model["nodes"] if n["kind"] == "Const"]


def test_literal_operand_becomes_const_tie(tmp_path: Path) -> None:
    """A hard-coded literal operand (`a & 8'hFF`, #199) surfaces as a `Const` tie
    node carrying the value, wired into the gate alongside the real signal."""
    model = _model(
        tmp_path,
        "  input logic [7:0] a, output logic [7:0] y);\n"
        "  assign y = a & 8'hFF;",
    )
    g = _gates(model, "And")[0]
    ins = _inputs(model, g["id"])
    consts = [n for n in ins if n["kind"] == "Const"]
    assert len(consts) == 1, [(n["kind"], n["name"]) for n in ins]
    assert consts[0]["const"], "Const node carries the literal value"
    assert consts[0]["def_range"] is not None
    # The real signal operand is still wired.
    assert any(n["name"] == "a" for n in ins)
    assert _check_invariants(model) == []


def test_parameter_operand_carries_value(tmp_path: Path) -> None:
    """A parameter operand (`a & MASK`, #199) wires to its real `Param` node —
    preserving cross-probe — now stamped with its resolved value."""
    model = _model(
        tmp_path,
        "  input logic [7:0] a, output logic [7:0] y);\n"
        "  localparam logic [7:0] MASK = 8'hAA;\n"
        "  assign y = a & MASK;",
    )
    g = _gates(model, "And")[0]
    ins = _inputs(model, g["id"])
    params = [n for n in ins if n["kind"] == "Param"]
    assert len(params) == 1, [(n["kind"], n["name"]) for n in ins]
    assert params[0]["name"] == "MASK"
    assert params[0]["const"], "Param node carries its resolved value"
    assert any(n["name"] == "a" for n in ins)
    assert _check_invariants(model) == []


def test_x_default_mux_branch_ties_not_dropped(tmp_path: Path) -> None:
    """A `sel ? a : 'x` don't-care branch (#199) ties as a Const instead of
    vanishing, so the Mux keeps all three inputs. slang leaves `.constant` unset
    for an `'x` literal, so the value comes from `.value`."""
    model = _model(
        tmp_path,
        "  input logic sel, a, output logic y);\n"
        "  assign y = sel ? a : 1'bx;",
    )
    mux = _gates(model, "Mux")[0]
    ins = _inputs(model, mux["id"])
    assert len(ins) == 3, [(n["kind"], n["name"]) for n in ins]
    consts = [n for n in ins if n["kind"] == "Const"]
    assert len(consts) == 1 and consts[0]["const"], "x-branch tied as a Const"


def test_concat_operand_becomes_concat_box(tmp_path: Path) -> None:
    """A concatenation data branch (`{a[31:2], 2'b00}`, #199) becomes a `Concat`
    primitive gathering its elements, so the Mux keeps all three inputs (matches
    picorv32's `mem_la_addr`)."""
    model = _model(
        tmp_path,
        "  input logic [31:0] a, input logic sel, output logic [31:0] y);\n"
        "  assign y = sel ? {a[31:2], 2'b00} : a;",
    )
    mux = _gates(model, "Mux")[0]
    ins = _inputs(model, mux["id"])
    assert len(ins) == 3, [(n["kind"], n["name"]) for n in ins]
    assert any(n["kind"] == "Concat" for n in ins), "the concat branch is a Concat box"
    # The Concat gathers its elements: the signal slice and the 2'b00 const tie.
    concat = _gates(model, "Concat")[0]
    assert any(n["kind"] == "Const" for n in _inputs(model, concat["id"])), "concat const"


def test_const_operand_off_flag_stays_process_level(tmp_path: Path) -> None:
    """With the flag off, a literal operand emits no `Const` node (byte-identical)."""
    model = _model(
        tmp_path,
        "  input logic [7:0] a, output logic [7:0] y);\n"
        "  assign y = a & 8'hFF;",
        gate_level=False,
    )
    assert _consts(model) == []


def test_not_over_gate_folds_to_nand(tmp_path: Path) -> None:
    """`~(a & b)` folds the bubble onto the gate: one Nand, no separate And+Not."""
    model = _model(
        tmp_path,
        "  input logic a, b, output logic y);\n"
        "  assign y = ~(a & b);",
    )
    assert len(_gates(model, "Nand")) == 1
    assert _gates(model, "And") == []
    assert _gates(model, "Not") == []
    n = _gates(model, "Nand")[0]
    assert {x["name"] for x in _inputs(model, n["id"])} == {"a", "b"}


def test_not_over_signal_is_a_standalone_inverter(tmp_path: Path) -> None:
    """`~a` over a bare signal stays a standalone Not (inverter triangle+bubble)."""
    model = _model(
        tmp_path,
        "  input logic a, output logic y);\n"
        "  assign y = ~a;",
    )
    assert len(_gates(model, "Not")) == 1
    assert {x["name"] for x in _inputs(model, _gates(model, "Not")[0]["id"])} == {"a"}


def test_reduction_and_is_a_single_input_and(tmp_path: Path) -> None:
    """A reduction-AND (`&a`) is an And gate with one wide input."""
    model = _model(
        tmp_path,
        "  input logic [3:0] a, output logic y);\n"
        "  assign y = &a;",
    )
    ands = _gates(model, "And")
    assert len(ands) == 1
    assert {x["name"] for x in _inputs(model, ands[0]["id"])} == {"a"}


def test_negated_reductions_fold_to_bubbled_gates(tmp_path: Path) -> None:
    """`~&a` / `~|a` / `~^a` are single-input Nand/Nor/Xnor (base gate + bubble),
    per ADR 0005 §2 — not silently dropped."""
    model = _model(
        tmp_path,
        "  input logic [3:0] a, output logic n, o, x);\n"
        "  assign n = ~&a;\n"
        "  assign o = ~|a;\n"
        "  assign x = ~^a;",
    )
    assert len(_gates(model, "Nand")) == 1
    assert len(_gates(model, "Nor")) == 1
    assert len(_gates(model, "Xnor")) == 1
    # Each is a reduction over the one wide input `a`.
    assert {n["name"] for n in _inputs(model, _gates(model, "Nand")[0]["id"])} == {"a"}


def test_unary_plus_is_a_buffer(tmp_path: Path) -> None:
    """Unary `+` is identity → a Buf (bare triangle, ADR 0005 §2)."""
    model = _model(
        tmp_path,
        "  input logic [3:0] a, output logic [3:0] y);\n"
        "  assign y = +a;",
    )
    assert len(_gates(model, "Buf")) == 1
    assert {n["name"] for n in _inputs(model, _gates(model, "Buf")[0]["id"])} == {"a"}


def test_datapath_kinds_carry_operator_label(tmp_path: Path) -> None:
    """`+`/`-`/`*`/compare/shift map to distinct datapath kinds, each keeping the
    exact operator on `op` (the coarse kind can't tell `==` from `<`)."""
    model = _model(
        tmp_path,
        "  input logic [3:0] a, b, output logic [3:0] s, d, p, sh,"
        " output logic c);\n"
        "  assign s = a + b;\n"
        "  assign d = a - b;\n"
        "  assign p = a * b;\n"
        "  assign c = a < b;\n"
        "  assign sh = a << b;",
    )
    kinds = {n["kind"] for n in model["nodes"] if n["kind"] in GATE_KINDS}
    assert {"Add", "Sub", "Mul", "Cmp", "Shift"} <= kinds
    cmp_node = _gates(model, "Cmp")[0]
    assert cmp_node["op"] == "LessThan"
    assert _gates(model, "Shift")[0]["op"] == "LogicalShiftLeft"


def test_mux_composes_with_gates(tmp_path: Path) -> None:
    """`sel ? a & b : c & d` -> a Mux whose two data inputs are each an And."""
    model = _model(
        tmp_path,
        "  input logic sel, a, b, c, dd, output logic y);\n"
        "  assign y = sel ? a & b : c & dd;",
    )
    assert len(_gates(model, "Mux")) == 1
    assert len(_gates(model, "And")) == 2
    m = _gates(model, "Mux")[0]
    by = _by_id(model)
    # D1 and D0 endpoints are And nodes (gate-to-gate wiring), not raw signals.
    assert by[_mux_edge(model, m["id"], "d1")["endpoint"]]["kind"] == "And"
    assert by[_mux_edge(model, m["id"], "d0")["endpoint"]]["kind"] == "And"
    assert by[_mux_edge(model, m["id"], "sel")["endpoint"]]["name"] == "sel"
    assert _check_invariants(model) == []


def test_gates_are_children_of_the_logic_block(tmp_path: Path) -> None:
    """Primitives are flat children of their process/assign node, so a gate-level
    schematic can expand exactly that block into its network."""
    model = _model(
        tmp_path,
        "  input logic a, b, output logic y);\n"
        "  assign y = a & b;",
    )
    by = _by_id(model)
    g = _gates(model, "And")[0]
    parent = by[g["parent"]]
    assert parent["kind"] == "Assign"
    assert g["id"] in parent["children"]


# --- case -> mux tree lowering (#207) -----------------------------------------


def _root_mux_for(model: dict, sig_name: str) -> dict:
    """The Mux whose output drives the signal named `sig_name` (the chain root)."""
    for m in _gates(model, "Mux"):
        if any(n["name"] == sig_name for n in _outputs(model, m["id"])):
            return m
    raise AssertionError(f"no root Mux drives {sig_name}: "
                         f"{[n['kind'] for n in model['nodes']]}")


def test_onehot_case_becomes_priority_mux_chain(tmp_path: Path) -> None:
    """A `case (1'b1)` priority encoder lowers to a right-leaning Mux chain: each
    item predicate is the Mux select directly (no comparator), the branch value is
    D1, and the fall-through (next item, then the `'bx` default) is D0."""
    model = _model(
        tmp_path,
        "  input logic s0, s1, a, b, output logic y);\n"
        "  always_comb begin\n"
        "    y = 1'bx;\n"
        "    case (1'b1)\n"
        "      s0: y = a;\n"
        "      s1: y = b;\n"
        "    endcase\n"
        "  end",
    )
    assert len(_gates(model, "Mux")) == 2, [n["kind"] for n in model["nodes"]]
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    # Outer mux: sel = first predicate, D1 = its value, D0 = the inner mux.
    assert by[_mux_edge(model, root["id"], "sel")["endpoint"]]["name"] == "s0"
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["name"] == "a"
    inner = by[_mux_edge(model, root["id"], "d0")["endpoint"]]
    assert inner["kind"] == "Mux"
    assert by[_mux_edge(model, inner["id"], "sel")["endpoint"]]["name"] == "s1"
    assert by[_mux_edge(model, inner["id"], "d1")["endpoint"]]["name"] == "b"
    # The `y = 1'bx;` default ties as a Const on the innermost D0 (not dropped).
    assert by[_mux_edge(model, inner["id"], "d0")["endpoint"]]["kind"] == "Const"
    assert _check_invariants(model) == []


def test_case_branch_read_wires_its_producer(tmp_path: Path) -> None:
    """The #207 regression: a signal read *only* inside a case branch is now wired
    into the Mux (D1), so its producer is no longer a readerless dangling output —
    exactly picorv32's `alu_out = alu_add_sub;`."""
    model = _model(
        tmp_path,
        "  input logic s, a, b, c, output logic y);\n"
        "  logic prod;\n"
        "  assign prod = a & b;\n"
        "  always_comb begin\n"
        "    y = c;\n"
        "    case (1'b1)\n"
        "      s: y = prod;\n"
        "    endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["name"] == "prod"
    # The prior `y = c;` becomes the fall-through default.
    assert by[_mux_edge(model, root["id"], "d0")["endpoint"]]["name"] == "c"
    # `prod`'s And producer drives it, so `prod` now has both a driver and a reader.
    prod = next(n for n in model["nodes"] if n["name"] == "prod")
    assert any(e["endpoint"] == prod["id"] and e["dir"] == "out"
               and by[e["port"]]["kind"] == "And" for e in model["edges"])
    assert _check_invariants(model) == []


def test_general_case_uses_equality_selects(tmp_path: Path) -> None:
    """A general `case (expr)` (controlling expr is not `1'b1`) selects each branch
    by an equality `Cmp` of the controlling expr against the item label."""
    model = _model(
        tmp_path,
        "  input logic [1:0] op, input logic a, b, output logic z);\n"
        "  always_comb begin\n"
        "    z = 1'b0;\n"
        "    case (op)\n"
        "      2'b00: z = a;\n"
        "      2'b01: z = b;\n"
        "    endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "z")
    sel = by[_mux_edge(model, root["id"], "sel")["endpoint"]]
    assert sel["kind"] == "Cmp" and sel["op"] == "Equality"
    # The comparator reads the controlling expression `op`.
    assert any(n["name"] == "op" for n in _inputs(model, sel["id"]))
    assert _check_invariants(model) == []


def test_multi_label_case_item_ors_its_selects(tmp_path: Path) -> None:
    """A comma-list case item (`2'b00, 2'b01:`) ORs the per-label equality selects
    into the Mux select — the branch matches if *any* label matches."""
    model = _model(
        tmp_path,
        "  input logic [1:0] op, input logic a, output logic z);\n"
        "  always_comb begin\n"
        "    z = 1'b0;\n"
        "    case (op)\n"
        "      2'b00, 2'b01: z = a;\n"
        "    endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "z")
    sel = by[_mux_edge(model, root["id"], "sel")["endpoint"]]
    assert sel["kind"] == "Or"
    cmps = [n for n in _inputs(model, sel["id"]) if n["kind"] == "Cmp"]
    assert len(cmps) == 2, [(n["kind"], n["name"]) for n in _inputs(model, sel["id"])]
    assert _check_invariants(model) == []


# --- if/else -> mux tree lowering (#215) --------------------------------------


def test_if_else_becomes_mux(tmp_path: Path) -> None:
    """`if (c) y = a; else y = b;` lowers to one Mux — the condition is the select,
    the true branch D1 and the false branch D0. Before #215 the flat pass collected
    both branch assignments independently and dropped `c` entirely."""
    model = _model(
        tmp_path,
        "  input logic c, a, b, output logic y);\n"
        "  always_comb begin\n"
        "    if (c) y = a;\n"
        "    else y = b;\n"
        "  end",
    )
    assert len(_gates(model, "Mux")) == 1, [n["kind"] for n in model["nodes"]]
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "sel")["endpoint"]]["name"] == "c"
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["name"] == "a"
    assert by[_mux_edge(model, root["id"], "d0")["endpoint"]]["name"] == "b"
    assert _check_invariants(model) == []


def test_else_if_chain_nests_right_leaning(tmp_path: Path) -> None:
    """An `else if` cascade nests into a right-leaning Mux chain, the same shape
    `_emit_case_chain` builds for a priority `case`."""
    model = _model(
        tmp_path,
        "  input logic c0, c1, a, b, d, output logic y);\n"
        "  always_comb begin\n"
        "    if (c0) y = a;\n"
        "    else if (c1) y = b;\n"
        "    else y = d;\n"
        "  end",
    )
    assert len(_gates(model, "Mux")) == 2, [n["kind"] for n in model["nodes"]]
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "sel")["endpoint"]]["name"] == "c0"
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["name"] == "a"
    inner = by[_mux_edge(model, root["id"], "d0")["endpoint"]]
    assert inner["kind"] == "Mux"
    assert by[_mux_edge(model, inner["id"], "sel")["endpoint"]]["name"] == "c1"
    assert by[_mux_edge(model, inner["id"], "d1")["endpoint"]]["name"] == "b"
    assert by[_mux_edge(model, inner["id"], "d0")["endpoint"]]["name"] == "d"
    assert _check_invariants(model) == []


def test_if_without_else_folds_the_prior_assignment(tmp_path: Path) -> None:
    """An `if` with no `else` takes the most-recent prior write as its D0, so a
    combinational `if` does not imply a latch in the view — the same fall-through
    default model #207 uses for a `case` with no `default:`."""
    model = _model(
        tmp_path,
        "  input logic s, a, c, output logic y);\n"
        "  always_comb begin\n"
        "    y = c;\n"
        "    if (s) y = a;\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "sel")["endpoint"]]["name"] == "s"
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["name"] == "a"
    assert by[_mux_edge(model, root["id"], "d0")["endpoint"]]["name"] == "c"
    assert _check_invariants(model) == []


def test_if_branch_read_wires_its_producer(tmp_path: Path) -> None:
    """The #202/#207 regression in its `if` form: a signal read *only* inside an
    `if` branch is wired into the Mux, so its producer is no longer a readerless
    dangling output."""
    model = _model(
        tmp_path,
        "  input logic s, a, b, c, output logic y);\n"
        "  logic prod;\n"
        "  assign prod = a & b;\n"
        "  always_comb begin\n"
        "    y = c;\n"
        "    if (s) y = prod;\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["name"] == "prod"
    prod = next(n for n in model["nodes"] if n["name"] == "prod")
    assert any(e["endpoint"] == prod["id"] and e["dir"] == "out"
               and by[e["port"]]["kind"] == "And" for e in model["edges"])
    assert _check_invariants(model) == []


def test_lowered_branch_gate_is_not_also_wired_out(tmp_path: Path) -> None:
    """The `consumed` guard: a branch RHS that *does* build a gate feeds the Mux
    and must not additionally be wired straight to the l-value by the flat pass —
    otherwise the signal would show two drivers, which is what the pre-#215 output
    did for every `if`/`else`."""
    model = _model(
        tmp_path,
        "  input logic c, a, b, d, output logic y);\n"
        "  always_comb begin\n"
        "    if (c) y = a & b;\n"
        "    else y = d;\n"
        "  end",
    )
    by = _by_id(model)
    # Keyed on the endpoint's *name*: a port and its backing net are two nodes
    # (the whitelisted dual-node pattern) and the gate edge lands on the net.
    # The process-level `Comb` edge coexists by design — only gate drivers matter.
    drivers = [by[e["port"]] for e in model["edges"]
               if e["dir"] == "out" and by[e["endpoint"]]["name"] == "y"]
    gate_drivers = [n["kind"] for n in drivers if n["kind"] in GATE_KINDS]
    assert gate_drivers == ["Mux"], [(n["kind"], n["path"]) for n in drivers]
    # The And still exists — it feeds the Mux's D1 rather than the signal.
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "d1")["endpoint"]]["kind"] == "And"
    assert _check_invariants(model) == []


def test_case_nested_inside_if_is_lowered(tmp_path: Path) -> None:
    """#207's pre-pass was top-level only, so a `case` inside an `if` was never
    lowered. Descending into the branches makes it reachable."""
    model = _model(
        tmp_path,
        "  input logic en, s0, a, b, output logic y);\n"
        "  always_comb begin\n"
        "    y = 1'b0;\n"
        "    if (en) begin\n"
        "      case (1'b1)\n"
        "        s0: y = a;\n"
        "      endcase\n"
        "    end else y = b;\n"
        "  end",
    )
    by = _by_id(model)
    # Outer if-mux on `en`, inner case-mux on `s0`.
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "sel")["endpoint"]]["name"] == "en"
    assert by[_mux_edge(model, root["id"], "d0")["endpoint"]]["name"] == "b"
    inner = by[_mux_edge(model, root["id"], "d1")["endpoint"]]
    assert inner["kind"] == "Mux", [n["kind"] for n in model["nodes"]]
    assert by[_mux_edge(model, inner["id"], "sel")["endpoint"]]["name"] == "s0"
    assert by[_mux_edge(model, inner["id"], "d1")["endpoint"]]["name"] == "a"
    assert _check_invariants(model) == []


# --- case arms lower like if/else branches (#329) ------------------------------


def _picks(model: dict, sig_name: str, matches) -> str | None:
    """Follow the Mux chain driving `sig_name` and name the value it selects.
    `matches(label)` answers a `Cmp` select by its constant label; a missing input
    (a held value) is None."""
    by = _by_id(model)
    node = _root_mux_for(model, sig_name)
    while node["kind"] == "Mux":
        sel = by[_mux_edge(model, node["id"], "sel")["endpoint"]]
        labels = [n["const"] for n in _inputs(model, sel["id"]) if n["const"]]
        edge = _mux_edge(model, node["id"], "d1" if matches(labels[0]) else "d0")
        if edge is None:
            return None
        node = by[edge["endpoint"]]
    return node["const"] or node["name"]


def test_case_arm_not_writing_a_signal_keeps_its_prior_value(tmp_path: Path) -> None:
    """An arm that does not assign `y` leaves it at the value from before the
    `case`, not at the `default:` arm's."""
    model = _model(
        tmp_path,
        "  input logic [1:0] s, input logic a, b, c, d, output logic y, z);\n"
        "  always_comb begin\n"
        "    y = a; z = 1'b0;\n"
        "    case (s) 0: y = b; 1: z = c; default: y = d; endcase\n"
        "  end",
    )
    assert _picks(model, "y", lambda lbl: lbl == "0") == "b"
    assert _picks(model, "y", lambda lbl: lbl == "1") == "a"
    assert _picks(model, "y", lambda lbl: False) == "d"
    assert _picks(model, "z", lambda lbl: lbl == "1") == "c"
    assert _picks(model, "z", lambda lbl: False) == "1'b0"
    # One comparator per arm, shared by the signals the case writes.
    assert len(_gates(model, "Cmp")) == 2
    assert _check_invariants(model) == []


def test_state_machine_shows_every_arm(tmp_path: Path) -> None:
    """Arms with `begin`/`end` bodies and nested `if`s all reach the Mux chain."""
    model = _model(
        tmp_path,
        "  input logic clk, go, stop, a, output logic busy);\n"
        "  typedef enum logic [1:0] {IDLE, RUN, DONE} state_t;\n"
        "  state_t state;\n"
        "  always_ff @(posedge clk) begin\n"
        "    case (state)\n"
        "      IDLE: begin busy <= 1'b0; if (go) state <= RUN; end\n"
        "      RUN: begin\n"
        "        busy <= a;\n"
        "        if (stop) begin state <= DONE; end\n"
        "        else if (a) state <= IDLE;\n"
        "      end\n"
        "      DONE: state <= IDLE;\n"
        "    endcase\n"
        "  end",
    )
    by = _by_id(model)
    # Each comparator carries its state's value.
    labels = [
        n["const"] for c in _gates(model, "Cmp") for n in _inputs(model, c["id"])
        if n["const"]
    ]
    assert sorted(labels) == ["2'b0", "2'b1", "2'b10"]
    # state: one Mux per arm, plus the nested ifs' one and two.
    chain = [_root_mux_for(model, "state")]
    while (e := _mux_edge(model, chain[-1]["id"], "d0")) is not None:
        chain.append(by[e["endpoint"]])
    assert [n["kind"] for n in chain] == ["Mux"] * 3
    arms = [by[_mux_edge(model, m["id"], "d1")["endpoint"]] for m in chain]
    assert [n["kind"] for n in arms[:2]] == ["Mux", "Mux"]
    assert by[_mux_edge(model, arms[0]["id"], "sel")["endpoint"]]["name"] == "go"
    assert by[_mux_edge(model, arms[1]["id"], "sel")["endpoint"]]["name"] == "stop"
    # busy: `RUN` reads `a`. `DONE` leaves it held, like no arm at all, so has no Mux.
    d1s = []
    node = _root_mux_for(model, "busy")
    while node is not None:
        e1, e0 = (_mux_edge(model, node["id"], p) for p in ("d1", "d0"))
        d1s.append(by[e1["endpoint"]] if e1 else None)
        node = by[e0["endpoint"]] if e0 else None
    assert [d and (d["const"] or d["name"]) for d in d1s] == ["1'b0", "a"]
    assert _check_invariants(model) == []


def test_case_nested_in_a_case_arm_is_lowered(tmp_path: Path) -> None:
    model = _model(
        tmp_path,
        "  input logic [1:0] s, t, input logic a, b, c, output logic y);\n"
        "  always_comb begin\n"
        "    y = c;\n"
        "    case (s)\n"
        "      2'd1: begin case (t) 2'd2: y = a; default: y = b; endcase end\n"
        "    endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    inner = by[_mux_edge(model, root["id"], "d1")["endpoint"]]
    assert by[_mux_edge(model, root["id"], "d0")["endpoint"]]["name"] == "c"
    assert inner["kind"] == "Mux"
    assert by[_mux_edge(model, inner["id"], "d1")["endpoint"]]["name"] == "a"
    assert by[_mux_edge(model, inner["id"], "d0")["endpoint"]]["name"] == "b"


def test_wildcard_case_labels_use_wildcard_equality(tmp_path: Path) -> None:
    """`casez`/`casex`/`case inside` labels carry don't-care bits, which a plain
    equality comparator would get wrong."""
    for head in ("casez (s)", "casex (s)", "case (s) inside"):
        model = _model(
            tmp_path,
            "  input logic [3:0] s, input logic a, b, output logic y);\n"
            "  always_comb begin\n"
            f"    {head} 4'b1??0: y = a; default: y = b; endcase\n"
            "  end",
        )
        cmps = _gates(model, "Cmp")
        assert [n["op"] for n in cmps] == ["WildcardEquality"], head
        assert "4'b1zz0" in {n["const"] for n in _inputs(model, cmps[0]["id"])}


def test_case_inside_range_becomes_two_comparisons(tmp_path: Path) -> None:
    """`[2:5]` is `>= 2 && <= 5`; an open end (`$`) needs only the other bound."""
    model = _model(
        tmp_path,
        "  input logic [3:0] s, input logic a, b, c, output logic y);\n"
        "  always_comb begin\n"
        "    case (s) inside [2:5]: y = a; [9:$]: y = b; default: y = c; endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    sel = by[_mux_edge(model, root["id"], "sel")["endpoint"]]
    assert sel["kind"] == "And"
    assert sorted(n["op"] for n in _inputs(model, sel["id"])) == [
        "GreaterThanEqual", "LessThanEqual",
    ]
    inner = by[_mux_edge(model, root["id"], "d0")["endpoint"]]
    sel = by[_mux_edge(model, inner["id"], "sel")["endpoint"]]
    assert (sel["kind"], sel["op"]) == ("Cmp", "GreaterThanEqual")


def test_wide_label_of_a_case_true_is_compared(tmp_path: Path) -> None:
    """`case (1'b1)` uses a one-bit label as the select itself, but a wider label
    matches only when it equals 1."""
    model = _model(
        tmp_path,
        "  input logic [3:0] w, input logic p, a, b, c, output logic y);\n"
        "  always_comb begin\n"
        "    case (1'b1) p: y = a; w: y = b; default: y = c; endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    assert by[_mux_edge(model, root["id"], "sel")["endpoint"]]["name"] == "p"
    inner = by[_mux_edge(model, root["id"], "d0")["endpoint"]]
    assert by[_mux_edge(model, inner["id"], "sel")["endpoint"]]["kind"] == "Cmp"


def test_blocking_value_read_before_a_later_write(tmp_path: Path) -> None:
    """A blocking read sees the value at that point. The net carries the last one,
    so wiring the net would close a loop (`y = y ^ b`) or show a later value."""
    model = _model(
        tmp_path,
        "  input logic [1:0] s, input logic a, b, c, output logic y, z);\n"
        "  always_comb begin\n"
        "    y = a; z = c;\n"
        "    case (s) 0: y = y ^ b; 1: begin z = y; y = b; end endcase\n"
        "  end",
    )
    xor = _gates(model, "Xor")[0]
    assert {n["name"] for n in _inputs(model, xor["id"])} == {"a", "b"}
    assert _picks(model, "z", lambda lbl: lbl == "1") == "a"
    assert _check_invariants(model) == []


def test_nonblocking_read_stays_on_the_register(tmp_path: Path) -> None:
    model = _model(
        tmp_path,
        "  input logic clk, s, a, output logic q, r);\n"
        "  always_ff @(posedge clk) begin\n"
        "    q <= a;\n"
        "    case (s) 1'b0: begin r <= q; q <= ~q; end endcase\n"
        "  end",
    )
    assert {n["name"] for n in _inputs(model, _gates(model, "Not")[0]["id"])} == {"q"}
    assert _picks(model, "r", lambda lbl: True) == "q"


def test_part_writes_in_an_arm_gather_into_a_concat(tmp_path: Path) -> None:
    """Two part writes leave both values in the signal, so neither may stand for
    the whole of it."""
    model = _model(
        tmp_path,
        "  input logic s, input logic [1:0] a, b, input logic [3:0] c,"
        " output logic [3:0] y);\n"
        "  always_comb begin\n"
        "    y = c;\n"
        "    case (s) 1'b1: begin y[1:0] = a; y[3:2] = b; end endcase\n"
        "  end",
    )
    by = _by_id(model)
    root = _root_mux_for(model, "y")
    arm = by[_mux_edge(model, root["id"], "d1")["endpoint"]]
    assert arm["kind"] == "Concat"
    assert {"a", "b"} <= {n["name"] for n in _inputs(model, arm["id"])}


def test_loop_in_an_arm_leaves_the_value_unwired(tmp_path: Path) -> None:
    """A loop is not lowered, so what it writes must not read as held."""
    model = _model(
        tmp_path,
        "  input logic s, input logic [3:0] a, c, output logic [3:0] y);\n"
        "  always_comb begin\n"
        "    y = c;\n"
        "    case (s)\n"
        "      1'b1: for (int i = 0; i < 4; i++) y[i] = a[3 - i];\n"
        "    endcase\n"
        "  end",
    )
    root = _root_mux_for(model, "y")
    assert _mux_edge(model, root["id"], "d1") is None
    assert _mux_edge(model, root["id"], "d0") is not None


def _formulas(model: dict, sig_name: str) -> list[str]:
    """The logic of each gate driving `sig_name`, as text. `_` is a missing Mux input."""
    by = _by_id(model)

    def show(node: dict) -> str:
        if node["kind"] not in (*GATE_KINDS, "Concat"):
            return node["const"] or node["name"]
        if node["kind"] == "Mux":
            edges = [_mux_edge(model, node["id"], p) for p in ("sel", "d1", "d0")]
            return "({} ? {} : {})".format(*(show(by[e["endpoint"]]) if e else "_" for e in edges))
        return f"{node['kind']}({', '.join(sorted(show(n) for n in _inputs(model, node['id'])))})"

    return [
        show(by[e["port"]])
        for e in model["edges"]
        if e["dir"] == "out" and by[e["endpoint"]]["name"] == sig_name
        and by[e["port"]]["kind"] in (*GATE_KINDS, "Concat")
    ]


PORTS = (
    "  input logic clk, s, a, b, c, input logic [1:0] i, input logic [3:0] v, w,"
    " output logic y, z, output logic [3:0] q);\n"
)


GET = "function automatic logic get(input logic x, output logic o); o = x; return 1; endfunction\n"
SET = "task set(); y = b & c; endtask\n"


@pytest.mark.parametrize(
    ("body", "expected"),
    [
        # A read of a part this block does not write comes off the net: another block
        # drives it.
        ("always_comb begin q[0] = a; z = q[1] & s; q[0] = q[0] ^ b; end\n"
         "assign q[1] = c;",
         {"z": ["And(q, s)"], "q": ["Xor(a, b)"]}),
        ("struct packed {logic f; logic g;} r; assign r.g = c;\n"
         "always_comb begin r.f = a; if (s) r.f = r.g; end",
         {"r": ["(s ? r : a)"]}),
        # … and one of a part it does write takes that part's value only.
        ("always_comb begin q[0] = a; q[1] = b; z = ~q[0]; q[0] = c; q[1] = s & c; end",
         {"z": ["Not(a)"]}),
        # A wider read needs both.
        ("always_comb begin q[0] = a; y = ^q; q[0] = b & c; end",
         {"y": ["Xor(Concat(a, q))"]}),
        # A variable index is the same bit again as long as the block leaves it alone.
        ("always_comb begin q[i] = a; q[i] = q[i] ^ b; end", {"q": ["Xor(a, b)"]}),
        ("always_comb begin q[i] = a; q[2] = b; z = ~q[i]; q[2] = c; end",
         {"z": ["Not(Concat(a, b))"]}),
        # A loop's own gates do not drive a signal that has its Mux.
        ("always_comb begin q = w; if (s) for (int k = 0; k < 4; k++) q[k] = v[k] & w[k]; end",
         {"q": ["(s ? _ : w)"], "k": []}),
        ("always_comb begin for (int k = 0; k < 4; k++) q[k] = v[k] & w[k]; end",
         {"q": ["And(v, w)"]}),
        # Nor do values that a later statement replaces.
        ("always_comb begin y = a & b; y = a | c; if (s) z = a; else z = b; end",
         {"y": ["Or(a, c)"]}),
        ("always_comb begin {y, z} = {a & b, c}; y = a | c; end",
         {"y": ["Or(a, c)"], "z": ["Concat(And(a, b), c)"]}),
        # What an expression stores on the side is not followed, so not shown as held.
        (f"{GET}always_comb begin z = 0; y = 0; if (s) y = get(a, z); end",
         {"z": ["(s ? _ : 0)"]}),
        ("always_comb begin z = 0; y = 0; if (s) y = (z = a & b); end", {"z": ["(s ? _ : 0)"]}),
        # Not even if a function or task names the signal itself, here or in one it calls.
        (f"{SET}always_comb begin y = a; if (s) set(); else y = b; end", {"y": ["(s ? _ : b)"]}),
        (f"{SET}task outer(); set(); if (c) outer(); endtask\n"
         "always_comb begin y = a ^ c; outer(); z = y | s; y = 0; end",
         {"z": ["Or(Concat(Xor(a, c)), s)"]}),
        ("task automatic put(ref logic o); o = b; endtask\n"
         "always_comb begin y = a; if (s) put(y); else y = c; end",
         {"y": ["(s ? _ : c)"]}),
        # An output argument leaves nothing of the old value, if the call surely runs.
        (f"{GET}always_comb begin y = 0; z = a ^ b; if (get(s, z)) y = z; z = z & c; end",
         {"y": ["(_ ? _ : 0)"], "z": ["And(c)"]}),
        *(
            (f"{GET}always_comb begin z = a ^ b; {maybe} y = z | s; z = c; end",
             {"y": ["Or(Concat(Xor(a, b)), s)"]})
            for maybe in [
                "y = s && get(a, z);",
                "y = s ? get(a, z) : b;",
                "for (int k = 0; k < i; k++) void'(get(a, z));",
                "if (s) q = v; else if (get(a, z)) q = w;",
                "case (1'b1) s: q = v; get(a, z): q = w; endcase",
            ]
        ),
        ("always_comb begin q = v & w; y = v[q++]; z = ^q; q = 0; end",
         {"z": ["Xor(Concat(And(v, w)))"]}),
        ("task automatic look(const ref logic o); endtask\n"
         "always_comb begin y = a; if (s) look(y); else y = c; end",
         {"y": ["(s ? a : c)"]}),
        ("task load(); q <= v; endtask\n"
         "always_ff @(posedge clk) begin load(); z <= ^q; load(); end",
         {"z": ["Xor(q)"]}),
        # What a loop stores last does not take the drivers of the rest away.
        ("always_comb begin q = 0; if (s) q = v & w;\n"
         "for (int k = 0; k < 4; k++) if (v[k]) q[k] = w[k]; end",
         {"q": ["Concat((s ? And(v, w) : 0))"]}),
        ("always_comb begin q = 0; if (s) q = v & w;\n"
         "for (int k = 0; k < 4; k++) q[k] = v[k]; if (a) q = v; end",
         {"q": ["(a ? v : Concat((s ? And(v, w) : 0)))"]}),
        ("always_comb begin q = v & w; z = ^q; for (int k = 0; k < 4; k++) q[k] = v[k]; end",
         {"q": ["Concat(And(v, w))"], "z": ["Xor(And(v, w))"]}),
        # … nor does a plain write that one of them replaces in its branch become a driver
        # for every case.
        ("always_comb begin q = 0; if (s) begin q = v & w;\n"
         "for (int k = 0; k < 4; k++) q[k] = v[k]; end end", {"q": ["(s ? _ : 0)"]}),
        (f"{SET}always_comb begin y = c; if (s) begin y = a & b; set(); end end",
         {"y": ["(s ? _ : c)"]}),
        # A call may write several parts, in either way.
        ("task two(); q[0] = a; q[1] = b; endtask\n"
         "always_comb begin q = v & w; two(); z = ~q[0]; q = 0; end",
         {"z": ["Not(Concat(And(v, w)))"]}),
        ("logic x; if (1) begin : g logic x; task one(); x = 1; endtask end\n"
         "task both(); g.one(); x = b; g.one(); endtask\n"
         "always_comb begin x = a & c; both(); z = ~x; x = 0; end",
         {"z": ["Not(Concat(And(a, c)))"]}),
        ("task mix(); q = w; q <= v; endtask\n"
         "always_ff @(posedge clk) begin mix(); z <= ^q; mix(); end", {"z": ["Xor(Concat(q))"]}),
        # A call that surely writes all of a signal leaves nothing of what came before it.
        ("function automatic logic fill(output logic [3:0] o); o = v; return 1; endfunction\n"
         "always_comb begin y = fill(q); q[0] = a; y = fill(q); z = ^q; q = 0; end",
         {"z": ["Xor()"]}),
        # The index of a non-blocking write to itself has not moved yet.
        ("logic [1:0] j; always_ff @(posedge clk) begin j <= i; q[j] = a; y = ~q[j]; q[0] = c; end",
         {"y": ["Not(a)"]}),
        # A `default:` that comes first in the text is not the last to write.
        ("always_comb begin z = 0; case (i) default: y = a; 1: begin y = b; z = ~y; y = c; end\n"
         "endcase end",
         {"z": ["(Cmp(1, i) ? Not(b) : 0)"]}),
        ("always_comb begin y = b; case (1'b1) default: y = a; (y & s): z = a; endcase end",
         {"y": ["(And(b, s) ? b : a)"]}),
        # `y++` is `y + 1`, and `+=` reads its target back.
        ("always_comb begin q = w; if (s) q++; end", {"q": ["(s ? Add(1, w) : w)"]}),
        ("always_ff @(posedge clk) if (s) q <= 0; else if (a) q--;",
         {"q": ["(s ? 0 : (a ? Sub(1, q) : _))"]}),
        ("always_comb begin q = v & w; q += v; end", {"q": ["Add(And(v, w), v)"]}),
        ("always_ff @(posedge clk) if (s) q += v;", {"q": ["(s ? Add(q, v) : _)"]}),
        # A condition reads the value of its moment too.
        ("always_comb begin y = a; if (y) y = b; else y = c; end", {"y": ["(a ? b : c)"]}),
        ("always_comb begin y = a; case (y) 1'b1: y = b; default: y = c; endcase end",
         {"y": ["(Cmp(1'b1, a) ? b : c)"]}),
        # … or changes, on the side, the value read next: a gate short of an input.
        (f"{GET}always_comb begin z = 0; y = 0; if (get(a, z)) y = b; y = y | ~z; z = c; end",
         {"y": ["Or((_ ? b : 0), Not())"]}),
        (f"{GET}always_comb begin z = 0; case (get(a, z)) 1'b1: y = b; endcase\n"
         "y = y | ~z; z = c; end",
         {"y": ["Or((Cmp(1'b1) ? b : _), Not())"]}),
        ("always_comb if (s) y = a; else begin if (b) y = c; y = y ^ a; end",
         {"y": ["(s ? a : Xor((b ? c : _), a))"]}),
        # Two targets have no single old value for `+=` to read.
        ("always_comb begin y = a; z = b; if (s) {y, z} += i; end",
         {"y": ["(s ? _ : a)"], "z": ["(s ? _ : b)"]}),
        # A value already used for a read still drives its signal.
        ("always_comb begin q[0] = a & b; y = q[0]; q[1] = c & s; end",
         {"q": ["Concat(And(a, b), And(c, s))"]}),
        # A read after the last write is the net's.
        ("always_comb begin y = a & b; z = ~y; end", {"z": ["Not(y)"]}),
        # The index moved, so the second select may be another bit.
        ("int j; always_comb begin j = i; q[j] = a; j = j + 1; z = ~q[j]; q[0] = c; end",
         {"z": ["Not(Concat(a, q))"]}),
        # An inner `i` is another index.
        ("always_comb begin q = 0; q[i] = a; begin automatic logic [1:0] i = v[1:0]; z = q[i] & s;\n"
         "end q[0] = b; end",
         {"z": ["And(Concat(0, a), s)"]}),
        # Both branches count when asking which parts are written.
        ("always_comb begin if (s) q[0] = a; else q[1] = b; z = ~q[1]; q[1] = c; end",
         {"z": ["Not((s ? a : b))"]}),
        # A part that cannot be drawn is a missing input, not a value left alone.
        ("always_comb begin q = w; if (s) q[1:0] = $signed(i); end",
         {"q": ["(s ? Concat(w) : w)"]}),
        # An arm that leaves the signal alone needs no Mux if the rest does so too …
        ("always_comb begin y = a; z = c; case (i) 0: z = b; 1: y = b; 2: ; endcase end",
         {"y": ["(Cmp(1, i) ? b : a)"], "z": ["(Cmp(0, i) ? b : c)"]}),
        ("always_comb begin y = a; z = c; if (s) z = b; else if (b) y = b; else if (c) z = a; end",
         {"y": ["(s ? a : (b ? b : a))"], "z": ["(s ? b : (b ? c : (c ? a : c)))"]}),
        # … but it must hide a `default:` that writes it, and later arms it can overlap.
        ("always_comb begin y = a; case (i) 0: z = b; 1: y = b; default: y = c; endcase end",
         {"y": ["(Cmp(0, i) ? a : (Cmp(1, i) ? b : c))"]}),
        *(
            (f"always_comb begin y = a; z = c; {case} {one}: z = b; {two}: y = b; endcase end",
             {"y": [f"({sel} ? a : ({sel2} ? b : a))"]})
            for case, one, two, sel, sel2 in [
                ("case (1'b1)", "s", "c", "s", "c"),
                ("case (i)", "1", "2'b01", "Cmp(1, i)", "Cmp(2'b1, i)"),
                ("case (i)", "1", "v[1:0]", "Cmp(1, i)", "Cmp(i, v)"),
                ("casez (i)", "2'b1?", "2'b10", "Cmp(2'b1z, i)", "Cmp(2'b10, i)"),
                ("casez (i)", "2'b1?", "2'b?0", "Cmp(2'b1z, i)", "Cmp(2'bz0, i)"),
                ("casez (i)", "2'b?0", "2'b1?", "Cmp(2'bz0, i)", "Cmp(2'b1z, i)"),
                ("casez (i)", "2'b1x", "2'b01", "Cmp(2'b1x, i)", "Cmp(2'b1, i)"),
                ("casex (i)", "2'b1x", "2'b10", "Cmp(2'b1x, i)", "Cmp(2'b10, i)"),
                ("casez (i)", "v[1:0]", "2'b10", "Cmp(i, v)", "Cmp(2'b10, i)"),
                ("case (i) inside", "[1:2]", "3", "And(Cmp(1, i), Cmp(2, i))", "Cmp(3, i)"),
            ]
        ),
        # Don't-care labels that differ in a bit both of them fix do not overlap.
        *(
            (f"always_comb begin y = a; z = c; {case} {one}: z = b; {two}: y = b; endcase end",
             {"y": [f"({sel} ? b : a)"]})
            for case, one, two, sel in [
                ("casez (v)", "4'b1??0", "4'b0???", "Cmp(4'b0zzz, v)"),
                ("casex (v)", "4'bx1x0", "4'bxxx1", "Cmp(4'bxxx1, v)"),
                ("case (v) inside", "4'b1x??", "4'b01?1", "Cmp(4'b1z1, v)"),
            ]
        ),
        ("always_comb case (i & v[1:0]) default: y = a & b; endcase", {"y": ["And(a, b)"]}),
        # Two selects of one signal look alike here, so equal inputs prove nothing.
        ("always_comb case (i) 0: y = v[0]; 1: y = a; default: y = v[1]; endcase",
         {"y": ["(Cmp(0, i) ? v : (Cmp(1, i) ? a : v))"]}),
    ],
)
def test_values_within_a_block(tmp_path: Path, body: str, expected: dict) -> None:
    model = _model(tmp_path, PORTS + body)
    assert {sig: sorted(_formulas(model, sig)) for sig in expected} == expected
    assert _check_invariants(model) == []
    read = {e["endpoint"] for e in model["edges"]} | {e["port"] for e in model["edges"] if e["dir"] == "out"}
    assert [n["path"] for n in model["nodes"] if n["kind"] in GATE_KINDS and n["id"] not in read] == []


def test_generate_chain_reads_the_previous_stage(tmp_path: Path) -> None:
    model = _model(
        tmp_path,
        PORTS + "for (genvar g = 1; g < 3; g++) begin : gen\n"
        "  always_comb begin q[g] = v[g]; if (s) q[g] = q[g-1]; end\n"
        "end",
    )
    assert _formulas(model, "q") == ["(s ? q : v)"] * 2


def test_assignment_pattern_is_not_an_assignment(tmp_path: Path) -> None:
    """slang calls `'{…}` an assignment pattern; it has no target."""
    model = _model(
        tmp_path,
        PORTS + "logic r [2]; struct packed {logic f; logic g;} t;\n"
        "always_ff @(posedge clk) if (s) r <= '{default: '0}; else r[0] <= a;\n"
        "always_comb begin t = '{f: a, g: b}; case (s) 1'b1: t = '{default: c}; endcase end",
    )
    assert _formulas(model, "t") == ["(Cmp(1'b1, s) ? _ : _)"]
    assert _check_invariants(model) == []


def test_undrawable_label_leaves_the_select_out(tmp_path: Path) -> None:
    model = _model(
        tmp_path,
        PORTS + "always_comb case (v) inside 1, [4 +/- 1]: y = a; default: y = b; endcase",
    )
    assert _formulas(model, "y") == ["(_ ? a : b)"]


def test_macro_used_twice_is_lowered_twice(tmp_path: Path) -> None:
    """Both uses share the macro's source text, but they are two assignments."""
    model = _model(
        tmp_path,
        PORTS + "`define FLIP(x) if (s) x = ~x;\n"
        "always_comb begin y = a; z = b; `FLIP(y) `FLIP(z) end",
    )
    assert _formulas(model, "y") == ["(s ? Not(a) : a)"]
    assert _formulas(model, "z") == ["(s ? Not(b) : b)"]


def test_a_shared_value_is_emitted_once(tmp_path: Path) -> None:
    model = _model(
        tmp_path,
        PORTS + "always_comb begin y = a & b; case (i) 0: y = c; 1: z = c; 2: y = s; endcase end",
    )
    assert len(_gates(model, "And")) == 1
    model = _model(tmp_path, PORTS + "always_comb begin y = a & b; z = y; y = y | c; end")
    assert len(_gates(model, "And")) == 1


def test_register_decoder_grows_with_its_registers_only(tmp_path: Path) -> None:
    n = 40
    regs = "\n".join(f"  logic r{k};" for k in range(n))
    arms = " ".join(f"{k}: r{k} <= a;" for k in range(n))
    model = _model(
        tmp_path,
        f"  input logic clk, s, a, input logic [7:0] addr);\n{regs}\n"
        f"always_ff @(posedge clk) if (s) case (addr) {arms} endcase",
    )
    assert _formulas(model, "r7") == ["(s ? (Cmp(7, addr) ? a : _) : _)"]
    assert len(_gates(model, "Mux")) == 2 * n


def test_instruction_decoder_grows_with_its_signals_only(tmp_path: Path) -> None:
    n = 40
    ops = "\n".join(f"  logic op{k};" for k in range(n))
    clear = " ".join(f"op{k} = 0;" for k in range(n))
    arms = " ".join(f"8'b??{k:06b}: op{k} = 1;" for k in range(n))
    model = _model(
        tmp_path,
        f"  input logic [7:0] insn);\n{ops}\nalways_comb begin {clear} casez (insn) {arms} endcase end",
    )
    assert len(_gates(model, "Mux")) == n


def test_calls_do_not_pile_up(tmp_path: Path) -> None:
    """A signal's value lists what one call may do to it once, however often it is made,
    and the variables of the call not at all."""
    from svxprobe_elaborate import elaborate

    n, longest, stores = 30, 0, 0
    store = elaborate.Elaborator._store

    def counted(self, values, lp, new):
        nonlocal longest, stores
        store(self, values, lp, new)
        assert not lp.endswith(".tmp")
        longest = max(longest, len(values[lp]))
        stores += 1

    body = " ".join("tmp = x; q[x[1:0]] = tmp[0]; tmp++;" for _ in range(n))
    calls = " ".join(f"put({k});" for k in range(n))
    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(elaborate.Elaborator, "_store", counted)
        model = _model(
            tmp_path,
            PORTS + f"task automatic put(input int x); int tmp; {body} endtask\n"
            f"always_ff @(posedge clk) begin q <= w; {calls} if (s) put(0); end",
        )
    assert longest == 2
    assert stores == n + 2
    assert _formulas(model, "q") == ["(s ? _ : _)"]


def test_enum_labels_exclude_each_other(tmp_path: Path) -> None:
    model = _model(
        tmp_path,
        PORTS + "typedef enum logic [1:0] {A, B, C} t; t st;\n"
        "always_comb begin y = a; z = c; case (st) A: z = b; B: y = b; default: ; endcase end",
    )
    assert _formulas(model, "y") == ["(Cmp(2'b1, st) ? b : a)"]


@pytest.mark.parametrize("nest", ["if (v[{0}]) begin q = {0};", "if (v == {0}) q = {0}; else begin"])
def test_deeply_nested_ifs_do_not_overflow_the_stack(tmp_path: Path, nest: str) -> None:
    n = 400
    body = " ".join(nest.format(k % 4) for k in range(n))
    model = _model(tmp_path, PORTS + f"always_comb begin\n"
                   f"if (s) y = a & b; else y = c; {body} {'end ' * n} end")
    # Beyond what the lowering can follow, the plain gates are still drawn, once.
    lowered = "else" in nest
    assert _formulas(model, "y") == ["(s ? And(a, b) : c)" if lowered else "And(a, b)"]
    assert len(_gates(model, "Mux")) == (n + 1 if lowered else 0)
    assert _check_invariants(model) == []


def test_include_inside_a_block_keeps_statement_order(tmp_path: Path) -> None:
    # The padding puts the read at a higher offset than the write that follows it.
    (tmp_path / "inc.svh").write_text(" " * 999 + "y = a; z = y & c;\n")
    model = _model(tmp_path, PORTS + 'always_comb begin\n`include "inc.svh"\ny = b; end')
    assert _formulas(model, "z") == ["And(a, c)"]


def test_many_part_writes_do_not_overflow_the_stack(tmp_path: Path) -> None:
    n = 1500
    writes = " ".join(f"o[{k}] = p[{(k * 7) % n}];" for k in range(n))
    model = _model(
        tmp_path,
        f"  input logic [{n - 1}:0] p, output logic [{n - 1}:0] o);\n"
        f"always_comb begin {writes} if (p[0]) o[3] = p[2]; end",
    )
    assert _formulas(model, "o") == ["(p ? Concat(Concat(p), p) : Concat(p))"]


# --- the byte-identical guarantee: flag OFF changes nothing --------------------

REPO = Path(__file__).resolve().parents[2]
RTL = REPO / "fixtures" / "picorv32_soc" / "rtl"
SOURCES = [
    str(RTL / "picorv32.v"),
    str(RTL / "soc_pkg.sv"),
    str(RTL / "mem_if.sv"),
    str(RTL / "soc_mem.sv"),
    str(RTL / "picorv32_soc.sv"),
]


def test_default_output_has_no_gate_primitives() -> None:
    """With the flag off the fixture carries no gate/mux kinds and no mux_port
    edges — the process-level default is untouched."""
    model = build_model(SOURCES, top="picorv32_soc")
    assert not (GATE_KINDS & {n["kind"] for n in model["nodes"]})
    assert all("mux_port" not in e for e in model["edges"])


def test_gate_level_output_validates_against_schema(tmp_path: Path) -> None:
    """The gate-level projection is part of the model contract (PR2): the new
    gate/mux `kind`s, the `op` node field, and `mux_port` edges all pass the JSON
    schema. (PR1 only asserted referential integrity; the schema lands here.)"""
    model = _model(
        tmp_path,
        "  input logic sel, a, b, output logic [3:0] c, dd, output logic y,"
        " output logic [3:0] z);\n"
        "  assign y = sel ? a & b : a;\n"
        "  assign z = c < dd ? c : dd;",
    )
    # Sanity: the flag actually produced primitives (an op-carrying Cmp + a Mux)
    # for the schema to validate — otherwise this would pass vacuously.
    kinds = {n["kind"] for n in model["nodes"]}
    assert {"Mux", "And", "Cmp"} <= kinds
    assert any(n.get("op") for n in model["nodes"])
    assert any("mux_port" in e for e in model["edges"])
    validate_model(model)  # raises jsonschema.ValidationError if the schema drifts


def test_gate_level_is_purely_additive_on_the_fixture() -> None:
    """Turning the flag on adds gate/mux nodes but preserves every process-level
    node and edge (it is an additional projection, not a replacement)."""
    base = build_model(SOURCES, top="picorv32_soc")
    gl = build_model(SOURCES, top="picorv32_soc", gate_level=True)

    base_paths = {n["path"] for n in base["nodes"]}
    gl_paths = {n["path"] for n in gl["nodes"]}
    # Every original node survives unchanged; only synthetic primitives are added.
    assert base_paths <= gl_paths
    added = [n for n in gl["nodes"] if n["path"] not in base_paths]
    assert added and all(n["kind"] in GATE_KINDS | {"Const", "Concat"} for n in added)
    assert all(n["def_range"] is not None for n in added)
    assert _check_invariants(gl) == []

    # Every process-level edge survives too (id is recomputed by the sort over the
    # enlarged set, so key on the endpoints/dir/selects, not id). Map each edge's
    # endpoints back to canonical paths so the comparison is projection-stable.
    def edge_keys(model: dict) -> set:
        by = _by_id(model)
        return {
            (by[e["port"]]["path"], by[e["endpoint"]]["path"], e["dir"],
             e.get("select"), e.get("mem_port"), e.get("mux_port"))
            for e in model["edges"]
        }

    assert edge_keys(base) <= edge_keys(gl)


def test_port_expression_decomposes_like_an_assign(tmp_path: Path) -> None:
    """#330: an expression on an input port becomes gates that drive the port. One on an
    output port only splits the value up, so it stays a single node."""
    model = _model(
        tmp_path,
        "  input logic p, q, rst, a, b, output logic r, s);\n"
        "  sub u(.a({p, q}), .rst_n(~rst), .en(a && b), .y({r, s}));\n"
        "endmodule\n"
        "module sub(input logic [1:0] a, input logic rst_n, en, output logic [1:0] y);\n"
        "  always_ff @(posedge en) y <= rst_n ? a : 2'b0;",
    )
    want = {"Concat": ("a", {"p", "q"}), "Not": ("rst_n", {"rst"}), "And": ("en", {"a", "b"})}
    for kind, (port, reads) in want.items():
        (g,) = _gates(model, kind)
        (out,) = _outputs(model, g["id"])
        assert (out["path"], out["kind"]) == (f"m.u.{port}", "Port")
        assert {n["path"] for n in _inputs(model, g["id"])} == {f"m.{r}" for r in reads}
        assert _by_id(model)[g["parent"]]["kind"] == "Assign"
    (y,) = [n for n in _gates(model, "Assign") if {"m.r", "m.s"} <= {
        o["path"] for o in _outputs(model, n["id"])}]
    assert y["children"] == []
    validate_model(model)
