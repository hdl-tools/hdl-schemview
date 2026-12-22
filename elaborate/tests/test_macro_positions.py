"""Source positions of code that comes from a macro (#345).

slang places such code in a buffer that holds the expanded text, so its offsets mean
nothing in the file. A node must carry the range of the macro call instead, and code
written as a macro argument the range of that argument.
"""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from svxprobe_elaborate.elaborate import build_model, main
from svxprobe_elaborate.validate import _check_invariants, validate_model

FF = "`define FF(q, d, clk) always_ff @(posedge clk) q <= d;\n"
HEAD = "// Licence header, long enough to hold the whole text of any macro used here.\n" * 3


class Design:
    """A design elaborated from `text`, with positions given as the source they cover."""

    def __init__(self, tmp_path: Path, text: str, **files: str) -> None:
        for name, body in files.items():
            (tmp_path / f"{name}.svh").write_bytes(body.encode())
        src = tmp_path / "m.sv"
        self.data = (HEAD + text).encode()
        src.write_bytes(self.data)
        self.model = build_model(
            [str(src)], top="m", include_dirs=[str(tmp_path)], gate_level=True, name_refs=True
        )
        validate_model(self.model)
        assert _check_invariants(self.model) == []
        self.fid = next(f["id"] for f in self.model["files"] if f["path"].endswith("m.sv"))

    def text(self, rng: dict[str, Any]) -> str:
        """The source text of a range, checking that line and column agree with it."""
        assert rng["file"] == self.fid
        for end in (rng["start"], rng["end"]):
            before = self.data[: end["offset"]]
            assert end["line"] == before.count(b"\n") + 1
            assert end["col"] == end["offset"] - (before.rfind(b"\n") + 1) + 1
        return self.data[rng["start"]["offset"] : rng["end"]["offset"]].decode()

    def defs(self, kind: str) -> list[str]:
        """What each node of `kind` covers."""
        return [self.text(n["def_range"]) for n in self.model["nodes"] if n["kind"] == kind]

    def node(self, path: str, kind: str) -> dict[str, Any]:
        return next(n for n in self.model["nodes"] if n["path"] == path and n["kind"] == kind)

    def refs(self, line_has: str) -> list[tuple[str, str]]:
        """(source text, rel) of the name refs on the line that contains `line_has`."""
        lines = self.data.decode().split("\n")
        out = []
        for r in self.model["name_refs"]:
            if line_has in lines[r["line"] - 1]:
                span = self.data[r["offset"] : r["offset"] + r["len"]].decode()
                out.append((span, r["rel"]))
        return out


def test_two_calls_have_their_own_positions(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        FF + "module m(input logic clk, a, output logic q, r);\n"
        "  `FF(q, a, clk)\n  `FF(r, q, clk)\nendmodule\n",
    )
    assert d.defs("FF") == ["`FF(q, a, clk)", "`FF(r, q, clk)"]
    # Nothing lies in the header or on the macro's definition.
    first = min(n["def_range"]["start"]["offset"] for n in d.model["nodes"])
    assert first == d.data.index(b"module m")


def test_arguments_of_every_call_are_name_refs(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        FF + "module m(input logic clk, a, output logic q, r);\n"
        "  `FF(q, a, clk)\n  `FF(r, q, clk)\nendmodule\n",
    )
    assert d.refs("`FF(q,") == [("q", "q"), ("a", "a"), ("clk", "clk")]
    assert d.refs("`FF(r,") == [("r", "r"), ("q", "q"), ("clk", "clk")]


def test_nested_macros(tmp_path: Path) -> None:
    """The outermost call is the one in the file, and an argument handed on to another
    macro is still the text of that call."""
    d = Design(
        tmp_path,
        FF + "`define FF2(q, d) `FF(q, d, clk)\n"
        "`define PAIR(q1, d1, q2, d2) `FF2(q1, d1) `FF2(q2, d2)\n"
        "module m(input logic clk, a, output logic q, r, s);\n"
        "  `FF2(q, a)\n  `PAIR(r, q, s, r)\nendmodule\n",
    )
    assert d.defs("FF") == ["`FF2(q, a)", "`PAIR(r, q, s, r)", "`PAIR(r, q, s, r)"]
    assert d.refs("  `FF2(q, a)") == [("q", "q"), ("a", "a")]
    assert d.refs("  `PAIR(r,") == [("r", "r"), ("q", "q"), ("s", "s"), ("r", "r")]


def test_macro_from_an_include_file(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        '`include "ff.svh"\nmodule m(input logic clk, a, output logic q);\n'
        "  `FF(q, a, clk)\nendmodule\n",
        ff=FF,
    )
    assert d.defs("FF") == ["`FF(q, a, clk)"]
    assert d.refs("`FF(q,") == [("q", "q"), ("a", "a"), ("clk", "clk")]


def test_call_inside_an_include_file(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        FF + 'module m(input logic clk, a, output logic q);\n`include "body.svh"\nendmodule\n',
        body="// body\n`FF(q, a, clk)\n",
    )
    rng = next(n["def_range"] for n in d.model["nodes"] if n["kind"] == "FF")
    assert d.model["files"][rng["file"]]["path"].endswith("body.svh")
    assert (rng["start"]["offset"], rng["end"]["offset"]) == (8, 22)
    assert rng["start"]["line"] == rng["end"]["line"] == 2


@pytest.mark.parametrize("decl", ["logic n``_q;", "logic r_``n;"])
def test_pasted_names_stand_nowhere_in_the_source(tmp_path: Path, decl: str) -> None:
    """slang puts a pasted token where its first piece is, as if the rest followed."""
    name = decl.split()[1].rstrip(";").replace("n", "foo", 1).replace("``", "")
    d = Design(
        tmp_path,
        f"`define REG(n, d) {decl}\n"
        f"module m(input logic aa);\n  `REG(foo, aa)\n  assign {name} = aa;\nendmodule\n",
    )
    assert d.text(d.node(f"m.{name}", "Var")["def_range"]) == "`REG(foo, aa)"
    assert d.refs("  `REG(foo") == []


def test_pasted_reference(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        "`define GLUE(a, b) a``b\nmodule m(input logic aabb, output logic y, z);\n"
        "  assign y = `GLUE(aa,bb);\n  assign z = (`GLUE(aa,bb));\nendmodule\n",
    )
    assert d.defs("Assign") == ["y = `GLUE(aa,bb)", "z = (`GLUE(aa,bb))"]
    assert d.refs("assign y") == [("y", "y")]
    assert d.refs("assign z") == [("z", "z")]


def test_a_reference_that_only_ends_in_a_pasted_name(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        "`define P(x, y) assign y = x``_q;\nmodule sub; logic s_q; endmodule\n"
        "module m(output logic y1);\n  sub u();\n  `P(u.s, y1)\nendmodule\n",
    )
    assert d.refs("  `P(u.s") == [("y1", "y1")]


@pytest.mark.parametrize("included", [False, True])
def test_a_default_argument_is_text_of_the_macro(tmp_path: Path, included: bool) -> None:
    """The user wrote none of it at the call, so a click on the macro's definition must
    not lead to one of the registers."""
    macros = (
        "`define FFX(q, d, en = ~hold) always_ff @(posedge clk) if (en) q <= d;\n"
        "`define FFY(q, d) `FFX(q, d)\n"
    )
    d = Design(
        tmp_path,
        ('`include "regs.svh"\n' if included else macros)
        + "module m(input logic clk, hold, go, a, output logic q, r, s);\n"
        "  `FFX(q, a)\n  `FFY(r, q)\n  `FFX(s, r, ~go)\nendmodule\n",
        regs=macros,
    )
    assert d.defs("FF") == ["`FFX(q, a)", "`FFY(r, q)", "`FFX(s, r, ~go)"]
    assert d.defs("Not") == ["`FFX(q, a)", "`FFY(r, q)", "~go"]
    assert d.refs("  `FFX(q") == [("q", "q"), ("a", "a")]
    assert d.refs("  `FFY(r") == [("r", "r"), ("q", "q")]
    assert d.refs("  `FFX(s") == [("s", "s"), ("r", "r"), ("go", "go")]
    assert d.refs("`define") == []
    assert {r["file"] for r in d.model["name_refs"]} == {d.fid}


def test_macro_that_makes_declarations(tmp_path: Path) -> None:
    """A declared name that is an argument has the argument's position; what stands
    only in the macro has the call's."""
    d = Design(
        tmp_path,
        "`define PORT(n) input logic n\n"
        "`define SIG(n) logic n; logic hid; assign n = 1'b0;\n"
        "module m(`PORT(a), output logic y);\n  `SIG(s)\n  assign y = a & hid;\nendmodule\n",
    )
    assert d.text(d.node("m.a", "Port")["def_range"]) == "a"
    assert d.text(d.node("m.s", "Var")["def_range"]) == "s"
    assert d.text(d.node("m.hid", "Var")["def_range"]) == "`SIG(s)"
    assert d.defs("Assign") == ["`SIG(s)", "y = a & hid"]
    assert d.refs("module m") == [("m", ""), ("a", "a"), ("y", "y")]
    assert d.refs("  `SIG(s)") == [("s", "s")]


def test_macro_that_makes_a_module_and_an_instance(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        "`define MOD(name) module name(input logic i, output logic o); assign o = i; endmodule\n"
        "`define INST(u, x, y) sub u(.i(x), .o(y));\n"
        "`MOD(sub)\n"
        "module m(input logic a, output logic y);\n  `INST(u0, a, y)\nendmodule\n",
    )
    inst = d.node("m.u0", "Instance")
    assert d.text(inst["def_range"]) == "`MOD(sub)"
    assert d.text(inst["inst_range"]) == "`INST(u0, a, y)"
    assert d.text(d.node("m.u0.i", "Port")["def_range"]) == "`MOD(sub)"
    assert d.refs("`MOD(sub)") == [("sub", "")]
    assert d.refs("  `INST(u0") == [("u0", "u0"), ("a", "a"), ("y", "y")]


def test_macros_in_generate_blocks(tmp_path: Path) -> None:
    d = Design(
        tmp_path,
        FF + "`define LOOP(n) for (genvar i = 0; i < 2; i++) begin : n logic x; end\n"
        "module m(input logic clk, a);\n"
        "  for (genvar g = 0; g < 2; g++) begin : gg\n    logic r;\n    `FF(r, a, clk)\n  end\n"
        "  `LOOP(l1)\n  `LOOP(l2)\nendmodule\n",
    )
    assert d.defs("FF") == ["`FF(r, a, clk)"] * 2
    assert d.refs("    `FF(r,") == [("r", "gg[0].r"), ("a", "a"), ("clk", "clk")]
    assert d.text(d.node("m.l1[1]", "GenBlock")["def_range"]) == "`LOOP(l1)"
    assert d.text(d.node("m.l2[1]", "GenBlock")["def_range"]) == "`LOOP(l2)"


def test_expressions_keep_the_part_the_user_wrote(tmp_path: Path) -> None:
    """A gate from an argument covers the argument, even when that holds a call itself;
    one that mixes text of the file and of a macro reaches to the end of the call."""
    d = Design(
        tmp_path,
        "`define AND(x, y) (x & y)\n`define ID(x) x\n"
        "module m(input logic a, b, c, output logic w, y, z);\n"
        "  assign w = `ID(a ^ b);\n"
        "  assign y = `AND(a, `AND(b, c));\n"
        "  assign z = `ID(`AND(a, b) | c);\nendmodule\n",
    )
    assert d.defs("Assign") == ["w = `ID(a ^ b)", "y = `AND(a, `AND(b, c))", "z = `ID(`AND(a, b) | c)"]
    assert d.defs("Xor") == ["a ^ b"]
    assert d.defs("Or") == ["`AND(a, b) | c"]
    # `a & (b & c)` is one gate with three inputs.
    assert sorted(d.defs("And")) == ["`AND(a, `AND(b, c))", "`AND(a, b)"]
    assert d.refs("assign y") == [("y", "y"), ("a", "a"), ("b", "b"), ("c", "c")]
    assert d.refs("assign z") == [("z", "z"), ("a", "a"), ("b", "b"), ("c", "c")]


def test_a_name_inside_the_macro_is_no_ref(tmp_path: Path) -> None:
    """The call is not that name, so it must not resolve to it."""
    d = Design(
        tmp_path,
        "`define FFC(q, d) always_ff @(posedge clk) q <= d;\n`define SIG a\n"
        "module m(input logic clk, a, output logic q, y);\n"
        "  `FFC(q, a)\n  assign y = `SIG;\nendmodule\n",
    )
    assert d.refs("  `FFC(") == [("q", "q"), ("a", "a")]
    assert d.refs("  assign y") == [("y", "y")]


def test_fixture_golden_is_current(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The Rust click tests read this golden."""
    monkeypatch.chdir(Path(__file__).resolve().parents[2])
    out = tmp_path / "hierarchy.json"
    args = ["--top", "macro_calls", "fixtures/macro_calls/macro_calls.sv"]
    main([*args, "--gate-level", "--name-refs", "-o", str(out)])
    golden = Path("fixtures/macro_calls/golden/hierarchy.json")
    assert json.loads(out.read_text()) == json.loads(golden.read_text())


def test_a_string_argument_that_is_not_utf8(tmp_path: Path) -> None:
    """slang cannot return the text of such a token, which must not stop the run."""
    src = tmp_path / "m.sv"
    src.write_bytes(b'`define P(x) parameter X = x\nmodule m;\n  `P("\xe9 abc");\nendmodule\n')
    assert build_model([str(src)], top="m")["nodes"]


def test_non_utf8_source(tmp_path: Path) -> None:
    src = tmp_path / "m.sv"
    text = b"// Andr\xe9\n" + FF.encode() + (
        b"module m(input logic clk, a, output logic q);\n  `FF(q, a, clk)\nendmodule\n"
    )
    src.write_bytes(text)
    model = build_model([str(src)], top="m", name_refs=True)
    at = text.index(b"`FF(q, a")
    ff = next(n for n in model["nodes"] if n["kind"] == "FF")
    assert ff["def_range"]["start"]["offset"] == at
    assert at + len("`FF(") in {r["offset"] for r in model["name_refs"]}
