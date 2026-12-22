"""Tests for the elaboration harness against the tier-1 fixture."""
from __future__ import annotations

from pathlib import Path

import pytest

from svxprobe_elaborate.elaborate import build_model
from svxprobe_elaborate.validate import _check_invariants, validate_model

REPO = Path(__file__).resolve().parents[2]
RTL = REPO / "fixtures" / "picorv32_soc" / "rtl"
SOURCES = [
    str(RTL / "picorv32.v"),
    str(RTL / "soc_pkg.sv"),
    str(RTL / "mem_if.sv"),
    str(RTL / "soc_mem.sv"),
    str(RTL / "picorv32_soc.sv"),
]


@pytest.fixture(scope="module")
def model() -> dict:
    return build_model(SOURCES, top="picorv32_soc")


def test_design_top(model: dict) -> None:
    assert model["design"] == "picorv32_soc"
    assert model["schema_version"] == 1


def test_schema_valid(model: dict) -> None:
    validate_model(model)
    assert _check_invariants(model) == []


def test_exercises_four_constructs(model: dict) -> None:
    """The fixture exists to stress generate / param / package / interface."""
    paths = {n["path"] for n in model["nodes"]}
    kinds = {n["kind"] for n in model["nodes"]}

    # generate-array expansion (the matcher's hardest case)
    assert "picorv32_soc.g_lane[0]" in paths
    assert "picorv32_soc.g_lane[1]" in paths
    assert "GenBlock" in kinds

    # parameterized instances: two core lanes
    assert "picorv32_soc.g_lane[0].core" in paths
    assert "picorv32_soc.g_lane[1].core" in paths

    # interface instance per lane, modelled as a distinct Interface bundle with
    # its modports (not an indistinguishable module Instance)
    assert "picorv32_soc.g_lane[0].bus" in paths
    assert "Interface" in kinds
    assert "Modport" in kinds

    # package-typed signal
    assert "picorv32_soc.g_lane[0].lane_state" in paths


def test_interface_instance_is_distinct_kind(model: dict) -> None:
    """An interface instance is its own `Interface` kind, not an indistinguishable
    `Instance`, so the schematic can give a signal bundle a distinct shape."""
    by = {n["path"]: n for n in model["nodes"]}
    bus = by["picorv32_soc.g_lane[0].bus"]
    assert bus["kind"] == "Interface", bus["kind"]
    # A plain module instance stays an Instance.
    assert by["picorv32_soc.g_lane[0].core"]["kind"] == "Instance"


def test_modports_emitted(model: dict) -> None:
    """The interface's modports emit as `Modport` children (views of the bundle)."""
    by = {n["path"]: n for n in model["nodes"]}
    core_mp = by.get("picorv32_soc.g_lane[0].bus.core")
    mem_mp = by.get("picorv32_soc.g_lane[0].bus.mem")
    assert core_mp and core_mp["kind"] == "Modport", core_mp
    assert mem_mp and mem_mp["kind"] == "Modport", mem_mp


def test_modport_nodes_carry_membership(model: dict) -> None:
    """Each Modport node carries its member signals + per-member direction as
    model data (#95): the two views of mem_if expose the same members with
    inverse driving directions. The modport stays a view — no children."""
    by = {n["path"]: n for n in model["nodes"]}
    core_mp = by["picorv32_soc.g_lane[0].bus.core"]
    mem_mp = by["picorv32_soc.g_lane[0].bus.mem"]

    def dirs(node: dict) -> dict[str, str]:
        return {m["name"]: m["dir"] for m in node["members"]}

    assert dirs(mem_mp) == {
        "clk": "in",
        "valid": "in",
        "instr": "in",
        "addr": "in",
        "wdata": "in",
        "wstrb": "in",
        "ready": "out",
        "rdata": "out",
    }, dirs(mem_mp)
    core = dirs(core_mp)
    assert core["valid"] == "out" and core["ready"] == "in", core
    assert set(core) == set(dirs(mem_mp)), "both views expose the same members"
    assert core_mp["children"] == [], "modport stays a view (no children)"
    # Membership is modport metadata only: other kinds don't carry the key.
    bus = by["picorv32_soc.g_lane[0].bus"]
    assert "members" not in bus


def test_consuming_interface_port_records_modport(model: dict) -> None:
    """A modport-specialized interface port (`mem_if.mem bus`) is an `Interface`
    node recording the view it selects, so the connection resolves to its own node
    rather than the consumer's box."""
    by = {n["path"]: n for n in model["nodes"]}
    port = by.get("picorv32_soc.g_lane[0].memory.bus")
    assert port and port["kind"] == "Interface", port
    assert port["modport"] == "mem", port.get("modport")


def test_modport_interface_port_pins(model: dict) -> None:
    """A modport-specialized interface port emits directional member pins (#64):
    one `Port` child per ModportPort, direction from the view, path pointing at
    the underlying bundle member, and an edge wiring pin -> member."""
    byid = {n["id"]: n for n in model["nodes"]}
    iface = next(
        n for n in model["nodes"] if n["path"] == "picorv32_soc.g_lane[0].memory.bus"
    )
    pins = {byid[c]["name"]: byid[c] for c in iface["children"]}
    # The full `mem` view, with slang's per-member directions.
    dirs = {name: p["dir"] for name, p in pins.items()}
    assert dirs == {
        "clk": "in",
        "valid": "in",
        "instr": "in",
        "addr": "in",
        "wdata": "in",
        "wstrb": "in",
        "ready": "out",
        "rdata": "out",
    }, dirs
    # Each pin is a view of the underlying member: same canonical path, and an
    # edge (same shape as a module port connection) wiring the two.
    assert pins["valid"]["path"] == "picorv32_soc.g_lane[0].bus.valid"
    assert pins["valid"]["kind"] == "Port"
    edge_ends = {
        (e["port"], byid[e["endpoint"]]["path"], e["dir"]) for e in model["edges"]
    }
    assert (pins["valid"]["id"], "picorv32_soc.g_lane[0].bus.valid", "in") in edge_ends
    assert (pins["ready"]["id"], "picorv32_soc.g_lane[0].bus.ready", "out") in edge_ends
    # The bare interface *instance* stays port-less: members carry both
    # directions, so there is nothing unambiguous to pin.
    bus = next(n for n in model["nodes"] if n["path"] == "picorv32_soc.g_lane[0].bus")
    assert not any(byid[c]["kind"] == "Port" and byid[c]["name"] == "valid"
                   for c in bus["children"])


def test_nodes_have_paths_and_keys(model: dict) -> None:
    for n in model["nodes"]:
        assert n["path"], f"node {n['id']} has empty path"
        assert n["symbol_key"], f"node {n['id']} has empty symbol_key"


def test_ports_carry_direction(model: dict) -> None:
    """Every Port node has a declared direction; non-ports leave it null."""
    ports = [n for n in model["nodes"] if n["kind"] == "Port"]
    assert ports, "no ports emitted"
    for n in ports:
        assert n["dir"] in ("in", "out", "inout"), f"port {n['path']} dir={n['dir']}"
    # A known input and output on the core.
    by = {(n["path"]): n for n in model["nodes"] if n["kind"] == "Port"}
    assert by["picorv32_soc.g_lane[0].core.clk"]["dir"] == "in"
    assert by["picorv32_soc.g_lane[0].core.eoi"]["dir"] == "out"


def test_constant_tied_inputs(model: dict) -> None:
    """Inputs tied to a literal carry that constant on the Port node."""
    by = {n["path"]: n for n in model["nodes"] if n["kind"] == "Port"}
    assert by["picorv32_soc.g_lane[0].core.irq"]["const"] == "32'd0"
    assert by["picorv32_soc.g_lane[0].core.pcpi_wr"]["const"] == "1'b0"
    # A net-driven input has no constant.
    assert by["picorv32_soc.g_lane[0].core.clk"]["const"] is None


def test_constant_driven_blocks_carry_their_value(model: dict) -> None:
    """A logic block whose whole expression is a literal records that literal, so
    the schematic can label the net it drives `pcpi_mul_wr = 1'b0` (#298). The
    value lives on the driving block, where the literal actually is — never on
    the net, which the model says nothing about on its own."""
    by = {n["id"]: n for n in model["nodes"]}

    def driver(path: str) -> dict:
        """The sole block driving `path` — a tie is only a claim about a net with
        one driver, so the lookup asserts that rather than picking one."""
        outs = [
            e
            for e in model["edges"]
            if e["dir"] == "out" and by[e["endpoint"]]["path"] == path
        ]
        assert len(outs) == 1, f"{path}: {len(outs)} drivers"
        return by[outs[0]["port"]]

    lane = "picorv32_soc.g_lane[0].core."
    # `assign pcpi_mul_wr = 0;` — the RHS conversion carries the constant.
    assert driver(lane + "pcpi_mul_wr")["const"] == "1'b0"
    # `assign pcpi_mul_rd = 32'bx;` — slang leaves `.constant` unset for a literal
    # in a non-constant context, so the `_literal_value` fallback carries it.
    assert driver(lane + "pcpi_mul_rd")["const"] == "32'dx"
    # A block that reads a signal computes rather than states a value.
    assert driver(lane + "dbg_mem_valid")["const"] is None


def test_inferred_ff(model: dict) -> None:
    """An always_ff becomes an FF node wired to its clock and assigned output."""
    by = {n["id"]: n for n in model["nodes"]}
    ffs = [n for n in model["nodes"] if n["kind"] == "FF"]
    assert ffs, "no FF nodes emitted"

    def sigs(ff_id: int, direction: str) -> set[str]:
        return {
            by[e["endpoint"]]["name"]
            for e in model["edges"]
            if e["port"] == ff_id and e["dir"] == direction
        }

    lane = [f for f in ffs if "lane_state" in sigs(f["id"], "out")]
    assert lane, "no lane_state register"
    assert "clk" in sigs(lane[0]["id"], "in"), "FF not clocked"


def test_inferred_comb(model: dict) -> None:
    """Combinational logic (`always @*` / `always_comb` / continuous `assign`)
    becomes Comb nodes wired to the signals it reads (in) and assigns (out)."""
    by = {n["id"]: n for n in model["nodes"]}
    combs = [n for n in model["nodes"] if n["kind"] == "Comb"]
    assert combs, "no Comb nodes emitted"

    def sigs(cid: int, direction: str) -> set[str]:
        return {
            by[e["endpoint"]]["name"]
            for e in model["edges"]
            if e["port"] == cid and e["dir"] == direction
        }

    # At least one comb block is wired on both sides (reads something, drives
    # something) — real RTL has no free-floating combinational logic.
    assert any(
        sigs(c["id"], "in") and sigs(c["id"], "out") for c in combs
    ), "no comb box with both inputs and an output"


def test_continuous_assign_is_distinct_kind(model: dict) -> None:
    """A continuous `assign` is an `Assign` node (kept distinct from `Comb` so the
    schematic can draw it as a function node), wired to its reads and its LHS."""
    by = {n["id"]: n for n in model["nodes"]}
    assigns = [n for n in model["nodes"] if n["kind"] == "Assign"]
    combs = [n for n in model["nodes"] if n["kind"] == "Comb"]
    assert assigns, "no Assign nodes emitted"
    assert combs, "no Comb nodes emitted (always @* should not fold into Assign)"

    def sigs(nid: int, direction: str) -> set[str]:
        return {
            by[e["endpoint"]]["name"]
            for e in model["edges"]
            if e["port"] == nid and e["dir"] == direction
        }

    # A real continuous assign reads at least one signal and drives an output.
    assert any(
        sigs(a["id"], "in") and sigs(a["id"], "out") for a in assigns
    ), "no assign node with both inputs and an output"


def test_always_latch_is_distinct_kind(tmp_path) -> None:
    """An `always_latch` is its own `Latch` kind (not folded into `Comb`), wired to
    its data/enable in and its output. picorv32 has no latch, so use a snippet."""
    src = tmp_path / "latch_dut.sv"
    src.write_text(
        "module latch_dut(input en, input d, output logic q);\n"
        "  always_latch if (en) q = d;\n"
        "endmodule\n"
    )
    m = build_model([str(src)], top="latch_dut")
    by = {n["id"]: n for n in m["nodes"]}
    latches = [n for n in m["nodes"] if n["kind"] == "Latch"]
    assert latches, f"no Latch node; kinds={sorted({n['kind'] for n in m['nodes']})}"

    lid = latches[0]["id"]
    ins = {by[e["endpoint"]]["name"] for e in m["edges"] if e["port"] == lid and e["dir"] == "in"}
    outs = {by[e["endpoint"]]["name"] for e in m["edges"] if e["port"] == lid and e["dir"] == "out"}
    assert "q" in outs, outs
    assert ins & {"en", "d"}, ins


def _kinds(src: str, tmp_path) -> set[str]:
    f = tmp_path / "dut.sv"
    f.write_text(src)
    return {n["kind"] for n in build_model([str(f)], top="m")["nodes"]}


def test_always_comb_inferring_a_latch_is_latch(tmp_path) -> None:
    """An `always_comb` that accidentally infers a latch (incomplete assignment)
    is reclassified `Latch` from slang's own analysis-pass `InferredLatch`
    diagnostic — not a heuristic."""
    kinds = _kinds("module m(input en, d, output logic q);\n  always_comb if (en) q = d;\nendmodule\n", tmp_path)
    assert "Latch" in kinds and "Comb" not in kinds, kinds


def test_complete_always_comb_stays_comb(tmp_path) -> None:
    """A fully-assigned `always_comb` is combinational — not flagged, stays `Comb`."""
    kinds = _kinds(
        "module m(input en, d, output logic q);\n  always_comb if (en) q = d; else q = 0;\nendmodule\n",
        tmp_path,
    )
    assert "Comb" in kinds and "Latch" not in kinds, kinds


def test_legacy_level_always_is_not_reclassified(tmp_path) -> None:
    """slang does not flag a legacy level-sensitive `always` as inferring a latch
    (it is legal Verilog), so it stays `Comb` — we do not second-guess the model."""
    kinds = _kinds("module m(input en, d, output logic q);\n  always @* if (en) q = d;\nendmodule\n", tmp_path)
    assert "Comb" in kinds and "Latch" not in kinds, kinds


def test_legacy_clocked_always_is_ff(model: dict) -> None:
    """A legacy `always @(posedge clk)` inside a leaf core yields FF nodes — not
    only the top-level `always_ff` lane registers."""
    core_ffs = [
        n
        for n in model["nodes"]
        if n["kind"] == "FF" and "g_lane[0].core.$ff" in n["path"]
    ]
    assert core_ffs, "no FF nodes inside the core (legacy clocked always unmodeled)"


def _model_for(src: str, tmp_path, top: str = "m") -> dict:
    f = tmp_path / "dut.sv"
    f.write_text(src)
    m = build_model([str(f)], top=top)
    validate_model(m)
    return m


def test_async_reset_ff_emits_reset_fact_and_true_clock(tmp_path) -> None:
    """#59: with `@(posedge clk or negedge rst_n)` the timing signal the body
    also reads is the async reset — a structural fact. The FF emits it as
    `reset` (canonical path) and `type` names the true clock (the one NOT read).
    `arst` sorts before `ck`, so this also proves `type` is the disambiguated
    clock, not merely the first timing signal alphabetically."""
    m = _model_for(
        "module m(input ck, arst, d, output logic q);\n"
        "  always_ff @(posedge ck or negedge arst)\n"
        "    if (!arst) q <= 1'b0; else q <= d;\n"
        "endmodule\n",
        tmp_path,
    )
    ff = next(n for n in m["nodes"] if n["kind"] == "FF")
    assert ff.get("reset") == "m.arst", ff
    assert ff["type"] == "ck", ff


def test_sync_reset_ff_emits_no_reset_fact(tmp_path) -> None:
    """A sync reset is read in the body but absent from the timing control —
    structurally indistinguishable from data, so no `reset` fact (no guessing,
    even though the name says reset)."""
    m = _model_for(
        "module m(input clk, rst_n, d, output logic q);\n"
        "  always_ff @(posedge clk)\n"
        "    if (!rst_n) q <= 1'b0; else q <= d;\n"
        "endmodule\n",
        tmp_path,
    )
    ff = next(n for n in m["nodes"] if n["kind"] == "FF")
    assert ff.get("reset") is None, ff
    assert ff["type"] == "clk", ff


def test_ambiguous_ff_timing_emits_no_reset_fact(tmp_path) -> None:
    """Every timing signal is read in the body — the read-in-body rule cannot
    tell clock from reset, so no `reset` fact is emitted (no guessing)."""
    m = _model_for(
        "module m(input a, b, output logic q);\n"
        "  always_ff @(posedge a or posedge b)\n"
        "    q <= a ^ b;\n"
        "endmodule\n",
        tmp_path,
    )
    ff = next(n for n in m["nodes"] if n["kind"] == "FF")
    assert ff.get("reset") is None, ff


def test_latch_emits_enable_fact(tmp_path) -> None:
    """#59: a latch's gating signal — the sole signal read by the body's
    top-level conditional — is emitted as `enable` (canonical path)."""
    m = _model_for(
        "module m(input en, d, output logic q);\n"
        "  always_latch if (en) q = d;\n"
        "endmodule\n",
        tmp_path,
    )
    latch = next(n for n in m["nodes"] if n["kind"] == "Latch")
    assert latch.get("enable") == "m.en", latch


def test_latch_enable_found_through_begin_end(tmp_path) -> None:
    """The gating conditional may sit inside a begin/end block; the fact is
    found by peeling blocks, not by pattern-matching source text."""
    m = _model_for(
        "module m(input en, d, output logic q);\n"
        "  always_latch begin\n"
        "    if (en) q = d;\n"
        "  end\n"
        "endmodule\n",
        tmp_path,
    )
    latch = next(n for n in m["nodes"] if n["kind"] == "Latch")
    assert latch.get("enable") == "m.en", latch


def test_latch_compound_condition_emits_no_enable_fact(tmp_path) -> None:
    """A compound gate (`en & sel`) has no single enable signal — emit nothing
    rather than pick one."""
    m = _model_for(
        "module m(input en, sel, d, output logic q);\n"
        "  always_latch if (en & sel) q = d;\n"
        "endmodule\n",
        tmp_path,
    )
    latch = next(n for n in m["nodes"] if n["kind"] == "Latch")
    assert latch.get("enable") is None, latch


def test_connectivity_edges(model: dict) -> None:
    """Port connections are emitted as edges with valid endpoints."""
    edges = model["edges"]
    assert edges, "no edges emitted"
    byid = {n["id"]: n for n in model["nodes"]}
    ids = set(byid)
    for e in edges:
        assert e["port"] in ids and e["endpoint"] in ids, "edge endpoint out of range"
        assert e["dir"] in ("in", "out", "inout")

    def has_edge(port_path: str, endpoint_path: str) -> bool:
        return any(
            byid[e["port"]]["path"] == port_path
            and byid[e["endpoint"]]["path"] == endpoint_path
            for e in edges
        )

    # A core input pin wired to the top clock, and an output to the bus.
    assert has_edge("picorv32_soc.g_lane[0].core.clk", "picorv32_soc.clk")
    assert has_edge(
        "picorv32_soc.g_lane[0].core.mem_valid", "picorv32_soc.g_lane[0].bus.valid"
    )
    # The memory's modport-specialized interface port resolves to its own node
    # (not the consumer's box) and wires to the interface instance.
    assert has_edge("picorv32_soc.g_lane[0].memory.bus", "picorv32_soc.g_lane[0].bus")


def test_bus_bitselect_on_edges(model: dict) -> None:
    """A vector connected per-bit carries the resolved bit-select on its edge.

    `core_trap` is `logic[1:0]`; lane `gi` reads/drives `core_trap[gi]` both in
    its always_ff (FF edge) and via `.trap(core_trap[gi])` (port edge). Each such
    edge must record the *resolved* constant bit, e.g. `[0]` / `[1]`.
    """
    by = {n["id"]: n for n in model["nodes"]}
    ct = next(
        n["id"]
        for n in model["nodes"]
        if n["path"] == "picorv32_soc.core_trap" and n["kind"] == "Var"
    )
    # select on each edge landing on core_trap, keyed by the lane of the other end.
    lane_selects: dict[str, set] = {"g_lane[0]": set(), "g_lane[1]": set()}
    for e in model["edges"]:
        if e["endpoint"] != ct:
            continue
        other = by[e["port"]]["path"]
        for lane in lane_selects:
            if f".{lane}." in other:
                lane_selects[lane].add(e.get("select"))
    assert lane_selects["g_lane[0]"] == {"[0]"}, lane_selects
    assert lane_selects["g_lane[1]"] == {"[1]"}, lane_selects

    # A scalar, non-indexed connection carries no select.
    for e in model["edges"]:
        if (
            by[e["port"]]["path"] == "picorv32_soc.g_lane[0].core.clk"
            and by[e["endpoint"]]["path"] == "picorv32_soc.clk"
        ):
            assert e.get("select") is None


def _logic_dirs(m: dict, kind: str, endpoint_path: str) -> set[str]:
    """Directions of every edge between the (sole) `kind` logic node and the
    signal at `endpoint_path`."""
    byid = {n["id"]: n for n in m["nodes"]}
    logic = next(n for n in m["nodes"] if n["kind"] == kind)
    return {
        e["dir"]
        for e in m["edges"]
        if e["port"] == logic["id"] and byid[e["endpoint"]]["path"] == endpoint_path
    }


def test_lhs_index_read_wires_in_not_out(tmp_path) -> None:
    """#110: in `ram[idx] <= d` the index is a read, not an assignment target —
    it must wire into the FF as data (`in`), never `out`. `ram` is an unpacked
    array, so it is a Memory (#112): it no longer wires to the process at all —
    its data path goes through typed addr/din/dout pins (see the memory-edge
    tests), so the FF has no direct `ram` edge."""
    m = _model_for(
        "module m(input clk, input [1:0] idx, input [7:0] d, output logic [7:0] q);\n"
        "  logic [7:0] ram [4];\n"
        "  always_ff @(posedge clk) begin\n"
        "    ram[idx] <= d;\n"
        "    q <= ram[idx];\n"
        "  end\n"
        "endmodule\n",
        tmp_path,
    )
    assert _logic_dirs(m, "FF", "m.idx") == {"in"}
    assert _logic_dirs(m, "FF", "m.ram") == set()


def test_lhs_nested_select_base_wires_out(tmp_path) -> None:
    """#110: a bit-slice of an indexed store (`ram[idx][3:0] <= d`) still
    resolves the l-value base through the nested selects; the index stays a
    read. `ram` is a Memory (#112), so its store surfaces as a typed din/addr
    edge on the memory (not a process output), while the FF sees only the reads."""
    m = _model_for(
        "module m(input clk, input [1:0] idx, input [3:0] d);\n"
        "  logic [7:0] ram [4];\n"
        "  always_ff @(posedge clk) ram[idx][3:0] <= d;\n"
        "endmodule\n",
        tmp_path,
    )
    assert _logic_dirs(m, "FF", "m.ram") == set()
    assert _logic_dirs(m, "FF", "m.idx") == {"in"}
    by = {n["id"]: n for n in m["nodes"]}
    ram = next(n for n in m["nodes"] if n["kind"] == "Memory")
    typed = {
        (e["mem_port"], by[e["endpoint"]]["name"])
        for e in m["edges"]
        if e["port"] == ram["id"] and "mem_port" in e
    }
    assert ("addr", "idx") in typed, typed
    assert ("din", "d") in typed, typed


def test_lhs_concat_targets_wire_out(tmp_path) -> None:
    """Every member of a concatenation LHS is an assignment target — but an
    index used *inside* one of the members (`b[i]`) stays a read (the case a
    whole-subtree walk of the LHS would get wrong)."""
    m = _model_for(
        "module m(input clk, input i, input [1:0] d, output logic a);\n"
        "  logic [1:0] b;\n"
        "  always_ff @(posedge clk) {a, b[i]} <= d;\n"
        "endmodule\n",
        tmp_path,
    )
    assert _logic_dirs(m, "FF", "m.a") == {"out"}
    assert _logic_dirs(m, "FF", "m.b") == {"out"}
    assert _logic_dirs(m, "FF", "m.i") == {"in"}


def test_net_decl_initializer_emits_assign(tmp_path) -> None:
    """#110: `wire w = expr;` is a continuous assign — it must emit an Assign
    node wiring expr's signals in (with resolved selects) and the net out, so
    the cone through `w` is traceable."""
    m = _model_for(
        "module m(input [3:0] a, output [1:0] y);\n"
        "  wire [1:0] w = a[2:1];\n"
        "  assign y = w;\n"
        "endmodule\n",
        tmp_path,
    )
    byid = {n["id"]: n for n in m["nodes"]}
    assigns = [n for n in m["nodes"] if n["kind"] == "Assign"]
    assert len(assigns) == 2, [n["path"] for n in assigns]
    drivers = [
        e
        for e in m["edges"]
        if e["dir"] == "out"
        and byid[e["endpoint"]]["path"] == "m.w"
        and byid[e["port"]]["kind"] == "Assign"
    ]
    assert len(drivers) == 1, drivers
    aid = drivers[0]["port"]
    ins = {
        (byid[e["endpoint"]]["path"], e.get("select"))
        for e in m["edges"]
        if e["port"] == aid and e["dir"] == "in"
    }
    assert ins == {("m.a", "[2:1]")}, ins


def test_computed_select_bound_labels_bare(tmp_path) -> None:
    """A select bound computed from a *typed* parameter (`AW+1`, matching the
    fixture's `localparam int unsigned AW = $clog2(WORDS)`) elaborates to a
    sized constant that slang prints as `32'd10` — the select label must still
    read bare (`[10:2]`), matching literal bounds. (An untyped localparam
    already prints bare, so it would not exercise the normalization.)"""
    m = _model_for(
        "module m(input [31:0] a, output [8:0] y);\n"
        "  localparam int unsigned AW = 9;\n"
        "  assign y = a[AW+1:2];\n"
        "endmodule\n",
        tmp_path,
    )
    byid = {n["id"]: n for n in m["nodes"]}
    selects = {
        e.get("select")
        for e in m["edges"]
        if byid[e["port"]]["kind"] == "Assign"
        and byid[e["endpoint"]]["path"] == "m.a"
    }
    assert selects == {"[10:2]"}, selects


def test_var_decl_initializer_emits_no_assign(tmp_path) -> None:
    """A variable initializer (`logic x = ...`) runs once at time zero — it is
    not a continuous assign, so no Assign node (mirrors `initial` being
    non-logic). Nets only."""
    m = _model_for(
        "module m(input a, output z);\n"
        "  logic x = 1'b0;\n"
        "  assign z = a ^ x;\n"
        "endmodule\n",
        tmp_path,
    )
    assigns = [n for n in m["nodes"] if n["kind"] == "Assign"]
    assert len(assigns) == 1, [n["path"] for n in assigns]


def test_enum_table_emitted(model: dict) -> None:
    """The fixture's packed enum `lane_state_e` is emitted in the normalized `enums`
    table, keyed by the same type string carried on its signals (#81)."""
    enums = model["enums"]
    assert "soc_pkg::lane_state_e" in enums
    e = enums["soc_pkg::lane_state_e"]
    assert e["width"] == 2
    assert e["members"] == [
        {"name": "LANE_RESET", "value": 0},
        {"name": "LANE_RUN", "value": 1},
        {"name": "LANE_TRAP", "value": 2},
    ]
    # The enum-typed signals reference the table via their `type`.
    lane = next(n for n in model["nodes"] if n["name"] == "lane_state" and n["kind"] == "Var")
    assert lane["type"] == "soc_pkg::lane_state_e"


def _enums(tmp_path: Path, src: str) -> dict:
    """The enum table of module `m`, from a document that also passes the schema."""
    f = tmp_path / "e.sv"
    f.write_text(src)
    model = build_model([str(f)], top="m")
    validate_model(model)
    return model["enums"]


def _values(enum: dict) -> dict[str, int]:
    return {m["name"]: m["value"] for m in enum["members"]}


def test_enum_values_explicit_and_positional(tmp_path) -> None:
    """Member values come from explicit SV literals, else the positional default
    (first = 0, otherwise prev + 1)."""
    enums = _enums(
        tmp_path,
        "package q;\n"
        "  typedef enum logic [3:0] { S_IDLE, S_GO = 4'h4, S_DONE, S_ERR = 4'hF } st_e;\n"
        "endpackage\n"
        "module m; import q::*; st_e s; endmodule\n",
    )
    assert enums["q::st_e"]["members"] == [
        {"name": "S_IDLE", "value": 0},
        {"name": "S_GO", "value": 4},
        {"name": "S_DONE", "value": 5},
        {"name": "S_ERR", "value": 15},
    ]


@pytest.mark.parametrize(
    ("decl", "expected"),
    [
        ("int { IDLE = 0, ERR = -1 }", {"IDLE": 0, "ERR": 2**32 - 1}),
        ("logic signed [1:0] { LOW = -2, MID, HIGH }", {"LOW": 2, "MID": 3, "HIGH": 0}),
        ("logic [3:0] { IDLE, // reset = 0\n RUN /* = 7 */ }", {"IDLE": 0, "RUN": 1}),
        ("logic [3:0] { NONE = '0, ALL = '1 }", {"NONE": 0, "ALL": 15}),
        ("logic [3:0] { A0 = K, A1 = A0 + 1, A2 }", {"A0": 5, "A1": 6, "A2": 7}),
        # The frontend decodes into a double: 2^53 - 1 is the last safe integer.
        ("logic [63:0] { ZERO, TOP = 64'd9007199254740991 }", {"ZERO": 0, "TOP": 2**53 - 1}),
        # Only x/z bits have no number; the other states keep their names.
        ("logic [1:0] { IDLE, BUSY, BAD = 'x, HIZ = 2'b1z }", {"IDLE": 0, "BUSY": 1}),
    ],
)
def test_enum_values_are_the_elaborated_bits(tmp_path, decl: str, expected: dict) -> None:
    """Values are what slang computed, as the unsigned bits a trace shows (#331)."""
    enums = _enums(
        tmp_path, f"module m; localparam int K = 5; typedef enum {decl} st_e; st_e s; endmodule\n"
    )
    assert _values(enums["m.st_e"]) == expected


@pytest.mark.parametrize(
    "decl",
    [
        "logic [63:0] { ZERO, BIG = 64'd9007199254740992 }",
        "longint { ZERO, NEG = -1 }",
        "logic [99:0] { ZERO, WIDE = 100'd1 << 90 }",
        "logic [1:0] { BAD = 'x }",
        "logic [1:0] { UNKNOWN = no_such_name }",
        "real { A = 1.0 }",  # illegal, but the rest of the design still loads
    ],
)
def test_enum_without_exact_values_is_omitted(tmp_path, decl: str) -> None:
    """A value the frontend cannot hold exactly could match a neighbour's name, so the
    enum is left out; the signal and the rest of the design stay."""
    f = tmp_path / "e.sv"
    f.write_text(f"module m; typedef enum {decl} st_e; st_e s; endmodule\n")
    model = build_model([str(f)], top="m")
    validate_model(model)
    assert model["enums"] == {}
    assert any(n["path"] == "m.s" for n in model["nodes"])


def test_enum_that_differs_per_instance_is_omitted(tmp_path) -> None:
    """The type string names no parameter values, so two specializations share a key.
    With different values neither table is right for both."""
    enums = _enums(
        tmp_path,
        "module sub #(parameter longint P = 1);\n"
        "  typedef enum longint { A = P, B } by_param_e; by_param_e s;\n"
        "  typedef enum logic { OFF, ON } same_e; same_e t;\n"
        "endmodule\n"
        "module m; sub #(1) u1(); sub #(2) u2(); sub #(1) u3(); endmodule\n",
    )
    assert set(enums) == {"sub.same_e"}


@pytest.mark.parametrize("instances", ["sub #(-1) u1(); sub #(2) u2();", "sub #(2) u1(); sub #(-1) u2();"])
def test_enum_too_large_in_one_instance_is_omitted(tmp_path, instances: str) -> None:
    enums = _enums(
        tmp_path,
        "module sub #(parameter longint P = 1);\n"
        "  typedef enum longint { A = P, B = 1 } st_e; st_e s;\n"
        "endmodule\n"
        f"module m; {instances} endmodule\n",
    )
    assert enums == {}


@pytest.mark.parametrize("types", [("a_e", "logic [1:0]"), ("logic [1:0]", "a_e")])
def test_type_parameter_that_is_not_always_an_enum_has_no_table(tmp_path, types: tuple) -> None:
    enums = _enums(
        tmp_path,
        "module fifo #(parameter type T = logic); T s; endmodule\n"
        "module m; typedef enum logic [1:0] { A0, A1 } a_e; a_e own;\n"
        f"  fifo #({types[0]}) u1(); fifo #({types[1]}) u2();\n"
        "endmodule\n",
    )
    assert set(enums) == {"m.a_e"}


def test_main_surfaces_diagnostics_and_fails_on_empty_design(
    tmp_path: Path, capsys
) -> None:
    """Compile errors always render on stderr so the app's designlist flow (#93)
    can surface them; the run stays best-effort (exit 0, model written) while a
    usable design exists, and only an empty design — nothing elaborated for the
    requested top — exits nonzero. A silent empty model is undiagnosable from
    the UI."""
    from svxprobe_elaborate.elaborate import main

    bad = tmp_path / "bad.sv"
    bad.write_text("module bad; assign x = y +; endmodule\n")
    out = tmp_path / "out.json"

    # Errors inside an elaborable top: diagnostics visible, partial model kept.
    rc = main([str(bad), "--top", "bad", "-o", str(out)])
    err = capsys.readouterr().err
    assert rc == 0, err
    assert "undeclared" in err, err
    # The app reads the number off this line (#338).
    errors = sum(": error: " in line for line in err.splitlines())
    last = err.splitlines()[-1]
    assert errors and last.endswith(f" files, {errors} errors"), err
    assert out.exists(), "partial model is still written (best-effort)"

    good = tmp_path / "good.sv"
    good.write_text("module good; endmodule\n")
    assert main([str(good), "--top", "good", "-o", str(out)]) == 0
    assert capsys.readouterr().err == "elaborated good: 1 nodes, 1 files, 0 errors\n"

    # Common, and nothing is left out of the model for it: said, but not an error.
    mixed = tmp_path / "mixed.sv"
    mixed.write_text(
        "module a; endmodule\n`timescale 1ns/1ps\nmodule b; a u_a(); endmodule\n"
    )
    assert main([str(mixed), "--top", "b", "-o", str(out)]) == 0
    err = capsys.readouterr().err
    assert "warning: design element does not have a time scale" in err
    assert err.endswith(" files, 0 errors\n"), err

    # A top that elaborates nothing fails loudly instead of emitting a blank model.
    out2 = tmp_path / "out2.json"
    rc = main([str(bad), "--top", "no_such_top", "-o", str(out2)])
    err = capsys.readouterr().err
    assert rc == 1
    assert "produced no design" in err, err
    assert not out2.exists(), "no model should be written when nothing elaborated"


def test_multiple_include_dirs(tmp_path: Path) -> None:
    """`include resolves against every -I dir. pyslang's addUserDirectories
    takes one path per call — passing the whole list raised TypeError, so any
    filelist with more than zero incdirs crashed before elaboration."""
    inc_a = tmp_path / "inc_a"
    inc_b = tmp_path / "inc_b"
    inc_a.mkdir()
    inc_b.mkdir()
    (inc_a / "width_a.svh").write_text("`define WIDTH_A 4\n")
    (inc_b / "width_b.svh").write_text("`define WIDTH_B 2\n")
    src = tmp_path / "dut.sv"
    src.write_text(
        '`include "width_a.svh"\n'
        '`include "width_b.svh"\n'
        "module m(input logic [`WIDTH_A-1:0] a, output logic [`WIDTH_B-1:0] b);\n"
        "  assign b = a[`WIDTH_B-1:0];\n"
        "endmodule\n"
    )
    model = build_model([str(src)], top="m", include_dirs=[str(inc_a), str(inc_b)])
    ports = {n["name"] for n in model["nodes"] if n["kind"] == "Port"}
    assert {"a", "b"} <= ports, ports


# -- memory arrays (#112) ----------------------------------------------------


def _ram(model: dict) -> dict:
    """The soc_mem RAM array node (first `g_lane` instance)."""
    rams = [
        n
        for n in model["nodes"]
        if n["name"] == "ram" and n["path"].endswith("memory.ram")
    ]
    assert rams, "no ram node found"
    return sorted(rams, key=lambda n: n["path"])[0]


def test_memory_array_is_distinct_kind(model: dict) -> None:
    """`logic [31:0] ram [0:511]` becomes a Memory node (not Var) carrying its
    word count, so the drilled logic view can draw a MEMORY glyph (#112)."""
    ram = _ram(model)
    assert ram["kind"] == "Memory", ram["kind"]
    assert ram["mem_depth"] == 512, ram.get("mem_depth")
    # The element type string is retained (width rides on it / the din-dout pin).
    assert ram["type"] == "logic[31:0]$[0:511]", ram["type"]


def test_plain_var_is_not_a_memory(model: dict) -> None:
    """A scalar/packed Variable stays `Var` — only unpacked arrays are Memory."""
    non_mem = [
        n
        for n in model["nodes"]
        if n["kind"] == "Var" and n["path"].endswith("word_idx") is False
    ]
    assert non_mem, "expected some plain Var nodes"
    assert all("mem_depth" not in n for n in non_mem)


def test_memory_records_readmemh_init_source(model: dict) -> None:
    """`initial $readmemh(INIT_FILE, ram)` is attributed to the memory as
    `init_source` metadata — the INIT marker — without making `initial` a
    logic node (ADR 0004)."""
    ram = _ram(model)
    assert ram.get("init_source") == "INIT_FILE", ram.get("init_source")
    # `initial` itself is not a logic node.
    assert not any(
        n["kind"] in ("FF", "Comb", "Latch", "Assign")
        and n["path"].endswith("memory")
        and "initial" in n.get("name", "").lower()
        for n in model["nodes"]
    )


def test_memory_addr_din_dout_edges(model: dict) -> None:
    """The soc_mem RAM wires to its real scope signals via typed pins (#112):
    addr (word_idx), din (bus.wdata), dout (bus.rdata) — anchored at the memory
    node (`port == ram id`), addr/din as inputs and dout as an output."""
    by = {n["id"]: n for n in model["nodes"]}
    ram = _ram(model)
    mem_edges = [
        e for e in model["edges"] if e["port"] == ram["id"] and "mem_port" in e
    ]
    ports: dict[str, set[str]] = {}
    dirs: dict[str, set[str]] = {}
    for e in mem_edges:
        ports.setdefault(e["mem_port"], set()).add(by[e["endpoint"]]["name"])
        dirs.setdefault(e["mem_port"], set()).add(e["dir"])
    assert "word_idx" in ports.get("addr", set()), ports
    assert "wdata" in ports.get("din", set()), ports
    assert "rdata" in ports.get("dout", set()), ports
    # addr/din flow into the memory; dout flows out of it.
    assert dirs.get("addr") == {"in"}, dirs
    assert dirs.get("din") == {"in"}, dirs
    assert dirs.get("dout") == {"out"}, dirs
    # The memory has no self-loop and no untyped process edge.
    assert all(e["endpoint"] != ram["id"] for e in mem_edges)


def test_memory_no_untyped_process_edge(model: dict) -> None:
    """Every edge anchored at the memory carries a `mem_port` tag — the plain
    process↔memory edge is fully replaced by the typed addr/din/dout pins."""
    ram = _ram(model)
    anchored = [e for e in model["edges"] if e["port"] == ram["id"]]
    assert anchored, "memory has no outgoing typed edges"
    assert all("mem_port" in e for e in anchored), [e for e in anchored if "mem_port" not in e]


def test_uninstantiated_generate_branch_is_dropped(tmp_path) -> None:
    """#178: only the elaborated branch of an if-generate is part of the design.
    Every branch of an unnamed if-generate shares the LRM-implicit name `genblk1`,
    so emitting the dead ones both duplicates that canonical path and reparents
    phantom logic — here a `q <= d` register from the branch `P` disables. The
    harness gates on slang's `isUninstantiated`, so only the taken `else` (a comb
    `q = d`) survives."""
    m = _model_for(
        "module m #(parameter P = 0) (input clk, d, output logic q);\n"
        "  generate if (P) begin\n"
        "    always_ff @(posedge clk) q <= d;\n"
        "  end else begin\n"
        "    always_comb q = d;\n"
        "  end endgenerate\n"
        "endmodule\n",
        tmp_path,
    )
    genblks = [n for n in m["nodes"] if n["path"] == "m.genblk1"]
    assert len(genblks) == 1, [n["kind"] for n in genblks]

    kinds = {n["kind"] for n in m["nodes"]}
    assert "Comb" in kinds, "the taken `else` branch's comb must survive"
    assert "FF" not in kinds, "the dead `if (P)` branch's register must not be emitted"


def test_named_block_locals_are_separate_nodes(tmp_path) -> None:
    """#322: a named block's local keeps the block in its path, which is all that tells
    two same-named locals (or a local and the module signal it shadows) apart: the block
    itself is not a node, so they are siblings under the module. The loader's uniqueness
    check and the trace matcher both rely on that path."""
    m = _model_for(
        "module m (input clk, input [3:0] a, output logic [3:0] q, r);\n"
        "  logic [3:0] tmp;\n"
        "  assign tmp = a;\n"
        "  always_ff @(posedge clk) begin : q_reg\n"
        "    for (int i = 0; i < 4; i++) q[i] <= tmp[i];\n"
        "  end\n"
        "  always_ff @(posedge clk) begin : r_reg\n"
        "    logic [3:0] tmp;\n"
        "    tmp = a + 1;\n"
        "    for (int i = 0; i < 4; i++) r[i] <= tmp[i];\n"
        "  end\n"
        "endmodule\n",
        tmp_path,
    )
    locals_ = [n for n in m["nodes"] if n["name"] in ("i", "tmp")]
    assert sorted(n["path"] for n in locals_) == [
        "m.q_reg.$blk1.i",  # a loop variable's scope is the loop, an unnamed block
        "m.r_reg.$blk1.i",
        "m.r_reg.tmp",
        "m.tmp",
    ]
    assert {n["parent"] for n in locals_} == {0}


def test_unnamed_block_locals_are_separate_nodes(tmp_path) -> None:
    """#322: an unnamed block contributes no path segment in slang, so its locals looked
    like module signals, and same-named ones like one variable. Each block gets a segment
    of its own, numbered in source order within the scope that holds it."""
    m = _model_for(
        "module child (input clk); endmodule\n"
        "module m (input clk, input [3:0] a, output logic [3:0] q, r, s);\n"
        "  child i (.clk);\n"
        "  always_comb begin q = a; end\n"  # declares nothing: not a scope
        "  always_comb begin for (int i = 0; i < 4; i++) begin int k; k = i; r[i] = a[k]; end end\n"
        "  always_ff @(posedge clk) begin int tmp; tmp = a; s <= tmp;\n"
        "    if (a[0]) begin : nm int tmp; tmp = 1; if (a[1]) begin int tmp; tmp = 2; end end end\n"
        "  for (genvar g = 0; g < 2; g++) begin : gl\n"
        "    always_ff @(posedge clk) begin int tmp; tmp = a; end\n"
        "  end\n"
        "endmodule\n",
        tmp_path,
    )
    locals_ = [n for n in m["nodes"] if n["name"] in ("i", "k", "tmp")]
    assert [(n["kind"], n["path"]) for n in locals_] == [
        ("Instance", "m.i"),
        ("Var", "m.$blk1.i"),
        ("Var", "m.$blk1.$blk1.k"),
        ("Var", "m.$blk2.tmp"),
        ("Var", "m.$blk2.nm.tmp"),
        ("Var", "m.$blk2.nm.$blk1.tmp"),
        ("Var", "m.gl[0].$blk1.tmp"),
        ("Var", "m.gl[1].$blk1.tmp"),
    ]
    assert all(n["symbol_key"] == n["path"] for n in locals_)


def test_unnamed_block_locals_wire_to_their_own_block(tmp_path) -> None:
    """#322: two blocks that each use a local `tmp` were both drawn driving the first."""
    m = _model_for(
        "module m (input [3:0] a, output logic [3:0] q, r);\n"
        "  always_comb begin logic [3:0] tmp; tmp = a + 1; q = tmp; end\n"
        "  always_comb begin logic [3:0] tmp; tmp = a + 2; r = tmp; end\n"
        "endmodule\n",
        tmp_path,
    )
    path = {n["id"]: n["path"] for n in m["nodes"]}
    driven = {
        path[n["id"]]: sorted(
            path[e["endpoint"]] for e in m["edges"] if e["port"] == n["id"] and e["dir"] == "out"
        )
        for n in m["nodes"]
        if n["kind"] == "Comb"
    }
    assert sorted(driven.values()) == [["m.$blk1.tmp", "m.q"], ["m.$blk2.tmp", "m.r"]]


def test_foreach_index_does_not_wire_to_a_same_named_signal(tmp_path) -> None:
    """#322: the index is no model node, but it is not the module's `i` either."""
    m = _model_for(
        "module m (input clk, input [3:0] a, input i, output logic [3:0] mem [2]);\n"
        "  always_ff @(posedge clk) foreach (mem[i]) mem[i] <= a + i;\n"
        "endmodule\n",
        tmp_path,
    )
    ff = next(n["id"] for n in m["nodes"] if n["kind"] == "FF")
    path = {n["id"]: n["path"] for n in m["nodes"]}
    ends = {path[e["endpoint"]] for e in m["edges"] if e["port"] == ff}
    assert "m.a" in ends and "m.i" not in ends


def test_array_method_iterator_does_not_wire_to_a_same_named_signal(tmp_path) -> None:
    """#322: `x` and the implied `item` belong to the `with` clause, not to the module."""
    m = _model_for(
        "module m (input int a [4], input int x, item, output int q, r);\n"
        "  always_comb q = a.sum(x) with (x + 1);\n"
        "  always_comb r = a.sum() with (item + 1);\n"
        "endmodule\n",
        tmp_path,
    )
    comb = {n["id"] for n in m["nodes"] if n["kind"] == "Comb"}
    path = {n["id"]: n["path"] for n in m["nodes"]}
    ends = {path[e["endpoint"]] for e in m["edges"] if e["port"] in comb}
    assert ends == {"m.a", "m.q", "m.r"}


def test_blocks_in_an_assertion_else_clause_are_marked(tmp_path) -> None:
    """#322: Verilator numbers them before the pass clause, against the source order."""
    m = _model_for(
        "module m (input clk, input [3:0] a);\n"
        "  always @(posedge clk) begin\n"
        "    if (a[0]) begin int x; x = 1; end else begin int x; x = 2; end\n"
        "    chk: assert (a < 8) begin int x; x = 3; end\n"
        "      else if (a[1]) begin int x; x = 4; end\n"
        "  end\n"
        "  assert property (@(posedge clk) a > 0) else for (int x = 0; x < 2; x++) $display;\n"
        "endmodule\n",
        tmp_path,
    )
    assert [n["path"] for n in m["nodes"] if n["name"] == "x"] == [
        "m.$blk1.x",
        "m.$blk2.x",
        "m.chk.$blk1.x",
        "m.chk.$else2.x",
        "m.$else3.x",
    ]


def _label_selects(tmp_path, decls: str, stmts: str) -> dict[str, set]:
    """Signal name -> the selects on its edges, for `stmts` in a module with `decls`."""
    src = tmp_path / "sel.sv"
    src.write_text(f"module sel;\n{decls}\n{stmts}\nendmodule\n")
    model = build_model([str(src)], top="sel")
    byid = {n["id"]: n for n in model["nodes"]}
    out: dict[str, set] = {}
    for e in model["edges"]:
        if e["endpoint"] is not None:
            out.setdefault(byid[e["endpoint"]]["name"], set()).add(e.get("select"))
    return out


@pytest.mark.parametrize(
    ("decl", "select", "label"),
    [
        ("logic [31:0] s", "[8 +: 8]", "[15:8]"),
        ("logic [31:0] s", "[15 -: 8]", "[15:8]"),
        ("logic [0:15] s", "[8 +: 8]", "[8:15]"),
        ("logic [0:15] s", "[15 -: 8]", "[8:15]"),
        ("logic [35:4] s", "[8 +: 8]", "[15:8]"),
        ("logic [3:-4] s", "[-1 -: 2]", "[-1:-2]"),
        ("int s", "[4 +: 4]", "[7:4]"),
        # Parameterised base and width, the usual slice per lane.
        ("logic [31:0] s", "[LANE*W +: W]", "[23:16]"),
        ("logic [3:0][7:0] s", "[1 +: 2]", "[2:1]"),
        # Ordinary ranges and single bits.
        ("logic [31:0] s", "[7:4]", "[7:4]"),
        ("logic [0:15] s", "[4:7]", "[4:7]"),
        ("logic [31:0] s", "[3:3]", "[3:3]"),
        ("logic [31:0] s", "[8]", "[8]"),
        # A base that is no constant has no range.
        ("logic [31:0] s", "[idx +: 8]", None),
    ],
)
def test_part_select_label(tmp_path, decl: str, select: str, label) -> None:
    """`[base +: width]` is labelled with the bits it covers, in the direction the
    signal is declared (#348), on the reading and on the writing side."""
    decls = f"  localparam int W = 8, LANE = 2;\n  logic [7:0] o; logic i; int idx;\n  {decl};"
    assert _label_selects(tmp_path, decls, f"  assign o = s{select};")["s"] == {label}
    write = f"  always_comb s{select} = i;"
    assert _label_selects(tmp_path, decls, write)["s"] == {label}


def test_part_select_on_a_port_connection(tmp_path) -> None:
    """The case the schematic shows most: one slice of a bus per generated instance.
    Slices of unpacked arrays have their own direction too."""
    src = tmp_path / "lanes.sv"
    src.write_text(
        "module leaf(input logic [7:0] d); endmodule\n"
        "module arr(input logic up [2], down [2]); endmodule\n"
        "module lanes(input logic [15:0] bus);\n"
        "  for (genvar g = 0; g < 2; g++) begin : gl\n"
        "    leaf u(.d(bus[g*8 +: 8]));\n"
        "  end\n"
        "  logic up [0:7], down [7:0];\n"
        "  arr a(.up(up[2 +: 2]), .down(down[2 +: 2]));\n"
        "endmodule\n"
    )
    model = build_model([str(src)], top="lanes")
    byid = {n["id"]: n for n in model["nodes"]}
    got = {
        (byid[e["port"]]["path"], e["select"]) for e in model["edges"] if e.get("select")
    }
    assert got == {
        ("lanes.gl[0].u.d", "[7:0]"),
        ("lanes.gl[1].u.d", "[15:8]"),
        ("lanes.a.up", "[2:3]"),
        ("lanes.a.down", "[3:2]"),
    }


_PORT_EXPR_SUB = (
    "module sub #(parameter W = 2)(input logic [W-1:0] a, input logic rst_n,\n"
    "    output logic [1:0] y, output logic [1:0] z, inout wire [1:0] io);\n"
    "  assign y = rst_n ? a[1:0] : 2'b0;\n"
    "  assign z = 2'b0;\n"
    "endmodule\n"
)


def _port_exprs(m: dict, port: str) -> list[dict]:
    """The nodes that stand for the expression on the instance port at path `port`."""
    pid = _port_id(m, port)
    ids = {e["port"] for e in m["edges"] if e["endpoint"] == pid}
    return [n for n in m["nodes"] if n["id"] in ids and n["path"].startswith("m.$assign")]


def _port_id(m: dict, path: str) -> int:
    return next(n["id"] for n in m["nodes"] if n["path"] == path and n["kind"] == "Port")


def _wires(m: dict, nid: int) -> set[tuple]:
    byid = {n["id"]: n for n in m["nodes"]}
    return {
        (byid[e["endpoint"]]["path"], e["dir"], e.get("select"))
        for e in m["edges"]
        if e["port"] == nid
    }


def test_port_expression_is_an_assign(tmp_path) -> None:
    """#330: an expression on an instance port is a continuous assign to that port, or
    from it. No signal in the expression gets a plain wire to the port."""
    src = _PORT_EXPR_SUB + (
        "module m(input logic p, q, rst, output logic r, s, inout wire i0, i1);\n"
        "  sub u(.a({p, q}), .rst_n(~rst), .y({r, s}), .z(), .io({i0, i1}));\n"
        "endmodule\n"
    )
    m = _model_for(src, tmp_path)
    want = {
        "a": ({("m.p", "in", None), ("m.q", "in", None), ("m.u.a", "out", None)}, "{p, q}"),
        "rst_n": ({("m.rst", "in", None), ("m.u.rst_n", "out", None)}, "~rst"),
        "y": ({("m.r", "out", None), ("m.s", "out", None), ("m.u.y", "in", None)}, "{r, s}"),
        "io": (
            {("m.i0", "inout", None), ("m.i1", "inout", None), ("m.u.io", "inout", None)},
            "{i0, i1}",
        ),
    }
    for port, (wires, text) in want.items():
        (node,) = _port_exprs(m, f"m.u.{port}")
        assert node["kind"] == "Assign" and node["const"] is None
        assert _wires(m, node["id"]) == wires, port
        at = node["def_range"]
        assert src[at["start"]["offset"] : at["end"]["offset"]] == text
        assert _wires(m, _port_id(m, f"m.u.{port}")) == set(), port
    # An open port still has nothing on it.
    assert _port_exprs(m, "m.u.z") == [] and _wires(m, _port_id(m, "m.u.z")) == set()


def test_port_with_one_signal_keeps_its_plain_wire(tmp_path) -> None:
    """#330: a signal, a select of one, or one that slang resizes, is no expression."""
    m = _model_for(
        _PORT_EXPR_SUB
        + "module m(input logic p, input logic [3:0] d, output logic [3:0] o);\n"
        "  logic [15:0] wide;\n"
        "  sub u(.a(d[2:1]), .rst_n(p), .y(o[1:0]), .z(wide), .io());\n"
        "endmodule\n",
        tmp_path,
    )
    assert not [n for n in m["nodes"] if n["path"].startswith("m.$assign")]
    assert _wires(m, _port_id(m, "m.u.a")) == {("m.d", "in", "[2:1]")}
    assert _wires(m, _port_id(m, "m.u.rst_n")) == {("m.p", "in", None)}
    assert _wires(m, _port_id(m, "m.u.y")) == {("m.o", "out", "[1:0]")}
    assert _wires(m, _port_id(m, "m.u.z")) == {("m.wide", "out", None)}


def test_port_expression_of_constants_is_a_tie(tmp_path) -> None:
    """#330: an expression over literals, parameters and enum members has one value, so
    the port is tied to it like to a literal."""
    m = _model_for(
        "package pk; localparam logic [1:0] K = 2'd2; endpackage\n"
        + _PORT_EXPR_SUB
        + "module m;\n"
        "  localparam P = 3;\n"
        "  typedef enum logic [1:0] {IDLE, BUSY} st_e;\n"
        "  sub u0(.a({P[0], 1'b0}), .rst_n(P == 3), .y(), .z(), .io());\n"
        "  sub u1(.a(BUSY), .rst_n(1'b1), .y(), .z(), .io());\n"
        "  sub u2(.a(pk::K), .rst_n(1'b1), .y(), .z(), .io());\n"
        "endmodule\n",
        tmp_path,
    )
    const = {n["path"]: n["const"] for n in m["nodes"] if n["kind"] == "Port"}
    assert const["m.u0.a"] == "2'b10" and const["m.u0.rst_n"] == "1'b1"
    assert const["m.u1.a"] == "2'b1" and const["m.u2.a"] == "2'b10"
    assert not [n for n in m["nodes"] if n["path"].startswith("m.$assign")]


def test_port_tie_is_one_known_value(tmp_path) -> None:
    """#330: the value of an unpacked array or struct lists every element, and a user
    function may keep state, so either stays an expression. slang folds the call in
    `u1` by itself, as it has to be widened."""
    src = (
        "typedef struct {logic a; logic b;} st_t;\n"
        "module sub(input logic [7:0] a [0:255], input st_t s, input logic f,\n"
        "    input logic [1:0] g); endmodule\n"
        "module m;\n"
        "  function logic st(); static logic c = 0; c = ~c; return c; endfunction\n"
        "  sub u0(.a('{default: 8'd0}), .s('{a: 1'b1, b: 1'b0}), .f(st()), .g(2'd1));\n"
        "  sub u1(.a(), .s(), .f($clog2(2) == 1), .g(st()));\n"
        "endmodule\n"
    )
    m = _model_for(src, tmp_path)
    const = {n["path"]: n["const"] for n in m["nodes"] if n["const"] is not None}
    assert const == {"m.u0.g": "2'b1", "m.u1.f": "1'b1"}
    for port in ("u0.a", "u0.s", "u0.f", "u1.g"):
        (node,) = _port_exprs(m, f"m.{port}")
        assert _wires(m, node["id"]) == {(f"m.{port}", "out", None)}


def test_port_expression_needs_a_port_node(tmp_path) -> None:
    """#330: a port that concatenates the module's signals has no node of its own, so
    there is no pin for the expression to reach."""
    m = _model_for(
        "module sub(.b({x, z}), .c(w)); input x, z, w; endmodule\n"
        "module m(input logic p, q);\n"
        "  sub u0(.b({p & q, ~q}), .c(~p));\n"
        "  sub u1(.b(2'b01), .c(p));\n"
        "endmodule\n",
        tmp_path,
    )
    (node,) = [n for n in m["nodes"] if n["kind"] == "Assign"]
    assert _wires(m, node["id"]) == {("m.p", "in", None), ("m.u0.c", "out", None)}
    assert not [n["path"] for n in m["nodes"] if n["const"] is not None]


def test_port_expression_reads(tmp_path) -> None:
    """#330: what an expression reads is wired as for an `assign`: selects are kept
    unless one signal has two, a cast or call is followed, and an expression without a
    signal still marks the port as connected."""
    m = _model_for(
        _PORT_EXPR_SUB
        + "module m(input logic p, input logic [3:0] d);\n"
        "  function automatic logic f(input logic x); return ~x; endfunction\n"
        "  sub u0(.a({d[2], p}), .rst_n(p & p), .y(), .z(), .io());\n"
        "  sub u1(.a({d[2], d[0]}), .rst_n($signed(p)), .y(), .z(), .io());\n"
        "  sub u2(.a('{default: p}), .rst_n(f(p)), .y(), .z(), .io());\n"
        "  sub u3(.a(2'(d)), .rst_n($time > 5), .y(), .z(), .io());\n"
        "endmodule\n",
        tmp_path,
    )
    reads = {}
    for u, port in [(u, p) for u in range(4) for p in ("a", "rst_n")]:
        (node,) = _port_exprs(m, f"m.u{u}.{port}")
        reads[u, port] = {(p, s) for p, d, s in _wires(m, node["id"]) if d == "in"}
    assert reads == {
        (0, "a"): {("m.d", "[2]"), ("m.p", None)},
        (0, "rst_n"): {("m.p", None)},
        (1, "a"): {("m.d", None)},
        (1, "rst_n"): {("m.p", None)},
        (2, "a"): {("m.p", None)},
        (2, "rst_n"): {("m.p", None)},
        (3, "a"): {("m.d", None)},
        (3, "rst_n"): set(),
    }


def test_port_expression_on_instance_arrays_and_in_generate_loops(tmp_path) -> None:
    """#330: slang splits a connection over the instances of an array, so each one gets
    its own part. In a generate loop the node belongs to the iteration."""
    m = _model_for(
        _PORT_EXPR_SUB
        + "module m(input logic p, q, a, b, input logic [1:0] d);\n"
        "  sub u [1:0] (.a({p, q, a, b}), .rst_n(~d), .y(), .z(), .io());\n"
        "  for (genvar i = 0; i < 2; i++) begin : g\n"
        "    sub v (.a({d[i], q}), .rst_n(p), .y(), .z(), .io());\n"
        "  end\n"
        "endmodule\n",
        tmp_path,
    )
    (hi,), (lo,) = _port_exprs(m, "m.u[1].a"), _port_exprs(m, "m.u[0].a")
    assert {p for p, d, _ in _wires(m, hi["id"]) if d == "in"} == {"m.p", "m.q"}
    assert {p for p, d, _ in _wires(m, lo["id"]) if d == "in"} == {"m.a", "m.b"}
    byid = {n["id"]: n for n in m["nodes"]}
    for i in range(2):
        target = _port_id(m, f"m.g[{i}].v.a")
        (e,) = [e for e in m["edges"] if e["endpoint"] == target]
        node = byid[e["port"]]
        assert byid[node["parent"]]["path"] == f"m.g[{i}]"
        assert _wires(m, node["id"]) == {
            ("m.d", "in", f"[{i}]"), ("m.q", "in", None), (f"m.g[{i}].v.a", "out", None),
        }


def test_port_expression_on_an_interface_and_from_its_members(tmp_path) -> None:
    """#330: an interface instance has ports of its own, and an expression can read a
    member of one."""
    m = _model_for(
        "interface bif(input logic clk); logic v; modport c(input v); endinterface\n"
        + _PORT_EXPR_SUB
        + "module m(input logic clk, bif.c b);\n"
        "  bif bi(.clk(~clk));\n"
        "  sub u(.a({bi.v, b.v}), .rst_n(1'b1), .y(), .z(), .io());\n"
        "endmodule\n"
        "module t(input logic clk); bif x(.clk(clk)); m m0(.clk(clk), .b(x)); endmodule\n",
        tmp_path,
        top="t",
    )
    byid = {n["id"]: n for n in m["nodes"]}
    nodes = {
        byid[e["endpoint"]]["path"]: _wires(m, e["port"])
        for e in m["edges"]
        if byid[e["port"]]["kind"] == "Assign" and byid[e["endpoint"]]["kind"] == "Port"
    }
    assert nodes["t.m0.bi.clk"] == {("t.m0.clk", "in", None), ("t.m0.bi.clk", "out", None)}
    assert nodes["t.m0.u.a"] == {
        ("t.m0.bi.v", "in", None), ("t.x.v", "in", None), ("t.m0.u.a", "out", None),
    }


_BUS_IF = (
    "interface bus_if; logic valid, ready;\n"
    "  modport s(input valid, output ready); endinterface\n"
)


def _interface_ends(m: dict) -> dict[str, list[str]]:
    """Interface node path -> paths of the interfaces its edges lead to."""
    byid = {n["id"]: n for n in m["nodes"]}
    ends: dict[str, list[str]] = {}
    for e in m["edges"]:
        port, end = byid[e["port"]], byid[e["endpoint"]]
        if port["kind"] == end["kind"] == "Interface":
            ends.setdefault(port["path"], []).append(end["path"])
    return ends


def test_every_interface_port_leads_to_its_instance(tmp_path) -> None:
    """#341: the edge of an interface port ends at the interface instance itself, with or
    without a modport, for a generic port, in a generate loop and through several levels."""
    m = _model_for(
        _BUS_IF
        + "module leaf(bus_if.s l); logic x; assign x = l.valid; endmodule\n"
        "module mid(bus_if b); leaf u(.l(b)); endmodule\n"
        "module gen(interface g); logic x; assign x = g.valid; endmodule\n"
        "interface wrap(bus_if b); logic q; assign q = b.valid; endinterface\n"
        "module m;\n"
        "  bus_if ifs(); bus_if ifa [0:1] ();\n"
        "  mid u(.b(ifs)); gen g(.g(ifs)); leaf v(.l(ifs.s)); wrap w(.b(ifs));\n"
        "  for (genvar i = 0; i < 2; i++) begin : gl mid u(.b(ifa[i])); end\n"
        "endmodule\n",
        tmp_path,
    )
    assert _interface_ends(m) == {
        "m.u.b": ["m.ifs"],
        "m.u.u.l": ["m.ifs"],
        "m.g.g": ["m.ifs"],
        "m.v.l": ["m.ifs"],
        "m.w.b": ["m.ifs"],
        "m.gl[0].u.b": ["m.ifa[0]"],
        "m.gl[0].u.u.l": ["m.ifa[0]"],
        "m.gl[1].u.b": ["m.ifa[1]"],
        "m.gl[1].u.u.l": ["m.ifa[1]"],
    }


def test_interface_ports_of_an_instance_array(tmp_path) -> None:
    """#341: each instance of an array gets its own element, and so do its modport pins."""
    m = _model_for(
        _BUS_IF
        + "module leaf(bus_if.s l); logic x; assign x = l.valid; endmodule\n"
        "module m; bus_if ifa [0:1] (); bus_if ifs ();\n"
        "  leaf u [1:0] (.l(ifa)); leaf v [0:1] (.l(ifs)); endmodule\n",
        tmp_path,
    )
    assert _interface_ends(m) == {
        "m.u[1].l": ["m.ifa[0]"],
        "m.u[0].l": ["m.ifa[1]"],
        "m.v[0].l": ["m.ifs"],
        "m.v[1].l": ["m.ifs"],
    }
    by = {n["path"]: n for n in m["nodes"]}
    pins = [m["nodes"][c]["path"] for c in by["m.u[0].l"]["children"]]
    assert pins == ["m.ifa[1].valid", "m.ifa[1].ready"]


def test_interface_array_port_has_a_node_per_element(tmp_path) -> None:
    """#341: the elements of an array port lead to different interfaces, so each is a node
    of its own, named by the port's index and not the instance's."""
    m = _model_for(
        _BUS_IF
        + "module sub(bus_if.s a [3:2]); endmodule\n"
        "module two(bus_if a [0:1][0:1]); endmodule\n"
        "module m; bus_if ifa [0:3] (); bus_if ifb [0:1][0:1] ();\n"
        "  sub u(.a(ifa[1:2])); two v(.a(ifb)); endmodule\n",
        tmp_path,
    )
    assert _interface_ends(m) == {
        "m.u.a[3]": ["m.ifa[1]"],
        "m.u.a[2]": ["m.ifa[2]"],
        "m.v.a[0][0]": ["m.ifb[0][0]"],
        "m.v.a[0][1]": ["m.ifb[0][1]"],
        "m.v.a[1][0]": ["m.ifb[1][0]"],
        "m.v.a[1][1]": ["m.ifb[1][1]"],
    }
    by = {n["path"]: n for n in m["nodes"]}
    assert "m.u.a" not in by
    assert (by["m.u.a[3]"]["name"], by["m.u.a[3]"]["modport"]) == ("a[3]", "s")
    pins = [m["nodes"][c]["path"] for c in by["m.u.a[3]"]["children"]]
    assert pins == ["m.ifa[1].valid", "m.ifa[1].ready"]


def test_port_expression_with_a_memory_element(tmp_path) -> None:
    """#330: a memory in an expression on a port is wired as in the `assign` that would
    do the same: its address in, and the port as its data."""
    m = _model_for(
        _PORT_EXPR_SUB
        + "module m(input logic i, j, p, output logic r);\n"
        "  logic [1:0] ram [0:1];\n"
        "  logic one [0:1];\n"
        "  sub u(.a(~ram[i]), .rst_n(p), .y({one[1], r}), .z(), .io());\n"
        "endmodule\n",
        tmp_path,
    )
    byid = {n["id"]: n for n in m["nodes"]}
    pins = {
        (byid[e["port"]]["path"], byid[e["endpoint"]]["path"], e["mem_port"])
        for e in m["edges"]
        if e.get("mem_port")
    }
    assert pins == {
        ("m.ram", "m.i", "addr"), ("m.ram", "m.u.a", "dout"), ("m.one", "m.u.y", "din"),
    }


def test_port_connection_with_an_error_gets_no_node(tmp_path) -> None:
    """#330: slang reports an unknown package and leaves no expression to show."""
    m = _model_for(
        _PORT_EXPR_SUB
        + "module m; sub u(.a(~pk::K), .rst_n(1'b1), .y(), .z(), .io()); endmodule\n",
        tmp_path,
    )
    assert not [n for n in m["nodes"] if n["path"].startswith("m.$assign")]
    assert len(m["files"]) == 1


def test_instances_carry_their_definition_name(tmp_path) -> None:
    """#346: the name written after `module`, whatever file holds it, and for every way
    to make an instance."""
    m = _model_for(
        "interface bus_if; logic v; modport rx(input v); endinterface\n"
        "module leaf #(parameter W = 1)(input logic [W-1:0] a, bus_if.rx b); endmodule\n"
        "module \\odd-name (interface i); endmodule\n"
        "module m;\n"
        "  bus_if bi();\n"
        "  leaf #(8) one(.a('0), .b(bi));\n"
        "  leaf arr[1:0](.a('0), .b(bi));\n"
        "  for (genvar g = 0; g < 2; g++) begin : lane leaf #(g + 1) u(.a('0), .b(bi)); end\n"
        "  \\odd-name odd(.i(bi));\n"
        "endmodule\n",
        tmp_path,
    )
    names = {n["path"]: n["def_name"] for n in m["nodes"] if "def_name" in n}
    assert names == {
        "m": "m",
        "m.bi": "bus_if",
        "m.one": "leaf",
        "m.one.b": "bus_if",
        "m.arr[0]": "leaf",
        "m.arr[0].b": "bus_if",
        "m.arr[1]": "leaf",
        "m.arr[1].b": "bus_if",
        "m.lane[0].u": "leaf",
        "m.lane[0].u.b": "bus_if",
        "m.lane[1].u": "leaf",
        "m.lane[1].u.b": "bus_if",
        "m.odd": "odd-name",
    }, "a generic interface port names no definition"


@pytest.mark.parametrize(
    ("decl", "width"),
    [
        # Stated by the type string, or one bit: nothing to add.
        ("logic x", None),
        ("bit_t x", None),
        ("logic [31:2] x", None),
        ("logic [0:7] x", None),
        ("logic signed [7:0] x", None),
        # More than the first range says.
        ("logic [1:0][7:0] x", 16),
        ("pair_t x", 8),
        ("pair_t [1:0] x", 16),
        ("struct packed { logic [6:0] a; logic b; } x", 8),
        ("struct { logic [6:0] a; byte b [2]; } x", 23),
        ("union packed { logic [7:0] a; pair_t b; } x", 8),
        # No range written at all.
        ("byte_t x", 8),
        ("st_e x", 3),
        ("enum { A, B } x", 32),
        ("int x", 32),
        ("byte x", 8),
        # `[29:0]` would contradict the indexes the typedef declares.
        ("addr_t x", None),
        # A memory states its element, always: the box is labelled with a number.
        ("logic [31:0] x [0:15]", 32),
        ("logic x [4]", 1),
        ("addr_t x [4]", 30),
        ("pair_t x [4]", 8),
        ("logic [1:0][7:0] x [4]", 16),
        ("logic [7:0] x [4][2]", 16),
        # Other arrays are like a single element.
        ("logic [7:0] x [$]", None),
        ("pair_t x [$]", 8),
        ("byte_t x [$]", 8),
        # Not a fixed number of bits.
        ("string x", None),
        ("string x [4]", None),
        ("real x", None),
        ("struct { string s; logic [6:0] a; } x", None),
        ("event x", None),
        ("class C; int i; endclass C x", None),
    ],
)
def test_bit_width_where_the_type_string_does_not_state_it(tmp_path, decl: str, width) -> None:
    m = _model_for(
        "package p;\n"
        "  typedef logic bit_t; typedef logic [7:0] byte_t; typedef logic [31:2] addr_t;\n"
        "  typedef enum logic [2:0] { S0, S1 } st_e;\n"
        "  typedef struct packed { logic [6:0] a; logic b; } pair_t;\n"
        "endpackage\n"
        f"module m; import p::*; {decl}; endmodule\n",
        tmp_path,
    )
    x = next(n for n in m["nodes"] if n["path"] == "m.x")
    assert x.get("bit_width") == width, x["type"]


def test_bit_width_is_per_instance(tmp_path) -> None:
    """One type string names two sizes here, so the width cannot be keyed by it."""
    m = _model_for(
        "interface bif; logic [1:0][3:0] v; modport c(input v); endinterface\n"
        "module sub #(parameter type T = logic)(input T a, bif.c b); endmodule\n"
        "module m; bif b();\n"
        "  sub #(byte) u1(.a('0), .b(b)); sub #(logic [2:0]) u2(.a('0), .b(b)); endmodule\n",
        tmp_path,
    )
    ports = {
        (byid["path"], n["name"]): (n["type"], n["bit_width"])
        for n in m["nodes"]
        if n["kind"] == "Port" and (byid := m["nodes"][n["parent"]])
    }
    assert ports[("m.u1", "a")] == ("sub.T", 8)
    assert ports[("m.u2", "a")] == ("sub.T", 3)
    assert ports[("m.u1.b", "v")] == ("logic[1:0][3:0]", 8), "a modport pin has it too"


def test_unpacked_array_port_has_the_width_of_its_memory(tmp_path) -> None:
    """The memory behind the port has its width even where the type string states it."""
    m = _model_for(
        "module m(input logic [1:0][7:0] a [4], input logic [7:0] b [4]); endmodule\n", tmp_path
    )
    widths = {(n["kind"], n["name"]): n.get("bit_width") for n in m["nodes"] if n["type"]}
    assert widths == {
        ("Port", "a"): 16, ("Memory", "a"): 16, ("Port", "b"): None, ("Memory", "b"): 8,
    }
