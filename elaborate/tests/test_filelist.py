"""Tests for the EDA-style filelist parser."""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from svxprobe_elaborate import lint
from svxprobe_elaborate.elaborate import main, parse_filelist


def test_parses_sources_incdirs_and_nesting(tmp_path: Path) -> None:
    (tmp_path / "rtl").mkdir()
    (tmp_path / "inc").mkdir()
    (tmp_path / "rtl" / "a.sv").write_text("module a; endmodule\n")
    (tmp_path / "rtl" / "b.sv").write_text("module b; endmodule\n")

    nested = tmp_path / "nested.f"
    nested.write_text("rtl/b.sv\n+incdir+inc\n")

    main = tmp_path / "main.f"
    main.write_text(
        "// a comment\n"
        "rtl/a.sv        // inline comment\n"
        "-I inc\n"
        "-f nested.f\n"
        "+define+FOO=1\n"
    )

    files: list[str] = []
    incdirs: list[str] = []
    parse_filelist(str(main), files, incdirs)

    assert [Path(f).name for f in files] == ["a.sv", "b.sv"]
    # both -I inc and +incdir+inc resolve to the same dir
    assert all(Path(d).name == "inc" for d in incdirs)
    assert len(incdirs) == 2
    # paths are absolute / resolved relative to each filelist's own dir
    assert all(Path(f).is_absolute() for f in files)


def test_handles_cycles(tmp_path: Path) -> None:
    a = tmp_path / "a.f"
    b = tmp_path / "b.f"
    a.write_text("-f b.f\n")
    b.write_text("-f a.f\n")  # cycle
    files: list[str] = []
    incdirs: list[str] = []
    parse_filelist(str(a), files, incdirs)  # must terminate
    assert files == []


def _parse(path: Path) -> tuple[list[str], list[str], list[str]]:
    files: list[str] = []
    incdirs: list[str] = []
    defines: list[str] = []
    parse_filelist(str(path), files, incdirs, defines=defines)
    return files, incdirs, defines


def _write(path: Path, text: str) -> Path:
    path.write_text(text)
    return path


# -- defines (#326) ----------------------------------------------------------


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        ("+define+FOO", ["FOO"]),
        ("+define+A=B+C", ["A=B", "C"]),
        ("+define+A=+B+", ["A=", "B"]),
        ("+define+A=x==1", ["A=x==1"]),
        ("-D FOO", ["FOO"]),
        ("-DW=8", ["W=8"]),
        # -D names one macro, so its value may hold the `+` that +define+ splits on.
        ("-D SUM=a+b", ["SUM=a+b"]),
        ('+define+S=\\"hi\\"', ['S="hi"']),
        ("+define+S='\"hi there\"'", ['S="hi there"']),
        ('+define+S="\\"hi there\\""', ['S="hi there"']),
        ("+define+URL=a//b  // comment", ["URL=a//b"]),
        ("-D\n  NEXT_LINE", ["NEXT_LINE"]),
        # The apostrophe of a literal is not a quote, alone or in pairs.
        ("+define+A=32'hFF", ["A=32'hFF"]),
        ("-D A=8'hFF", ["A=8'hFF"]),
        ("-DA='1", ["A='1"]),
        ("+define+A=8'hFF+B=8'h0F", ["A=8'hFF", "B=8'h0F"]),
        ("+define+A='1+B='0", ["A='1", "B='0"]),
        ("+define+A='1 +define+B='0", ["A='1", "B='0"]),
        ("+define+S='\"it is\"'+B='0", ['S="it is"', "B='0"]),
    ],
)
def test_defines(tmp_path: Path, text: str, expected: list[str]) -> None:
    files, _, defines = _parse(_write(tmp_path / "x.f", text + "\n"))
    assert defines == expected
    assert files == []


def test_nested_filelist_contributes_defines(tmp_path: Path) -> None:
    _write(tmp_path / "inner.f", "+define+INNER=1\n")
    outer = _write(tmp_path / "outer.f", "+define+OUTER\n-f inner.f\n")
    assert _parse(outer)[2] == ["OUTER", "INNER=1"]


def test_capital_f_is_a_nested_filelist_too(tmp_path: Path) -> None:
    (tmp_path / "ip").mkdir()
    _write(tmp_path / "ip" / "inner.f", "+define+INNER\na.sv\n")
    files, _, defines = _parse(_write(tmp_path / "outer.f", "-F ip/inner.f\n"))
    assert defines == ["INNER"]
    assert files == [str(tmp_path / "ip" / "a.sv")]


_DUT = """\
`ifndef W
 `define W 1
`endif
module inv(input logic a, output logic y); assign y = ~a; endmodule
module dut(input logic a, input logic [`W-1:0] d, output logic y);
`ifdef USE_INV
  inv u_inv(.a(a), .y(y));
`else
  assign y = a;
`endif
`ifdef MSG
  if (`MSG == "hi") begin : g_hi
    logic z;
  end
`endif
endmodule
"""


def _elaborate(tmp_path: Path, *args: str) -> dict[str, dict]:
    """Run the CLI on `dut` and return its nodes by path."""
    out = tmp_path / "out.json"
    assert main(["--top", "dut", "-o", str(out), *args]) == 0
    return {n["path"]: n for n in json.loads(out.read_text())["nodes"]}


def test_filelist_define_selects_branch_and_value(tmp_path: Path) -> None:
    _write(tmp_path / "dut.sv", _DUT)
    plain = _write(tmp_path / "plain.f", "dut.sv\n")
    nodes = _elaborate(tmp_path, "-f", str(plain))
    assert "dut.u_inv" not in nodes
    assert nodes["dut.d"]["type"] == "logic[0:0]"

    defs = _write(tmp_path / "defs.f", "+define+USE_INV+W=8\ndut.sv\n")
    nodes = _elaborate(tmp_path, "-f", str(defs))
    assert "dut.u_inv" in nodes
    assert nodes["dut.d"]["type"] == "logic[7:0]"


@pytest.mark.parametrize("args", [["-D", "USE_INV", "-DW=8"], ["+define+USE_INV+W=8"]])
def test_command_line_defines(tmp_path: Path, args: list[str]) -> None:
    src = _write(tmp_path / "dut.sv", _DUT)
    nodes = _elaborate(tmp_path, *args, str(src))
    assert "dut.u_inv" in nodes
    assert nodes["dut.d"]["type"] == "logic[7:0]"


def test_last_define_wins_and_command_line_beats_filelist(tmp_path: Path) -> None:
    """slang keeps the *first* predefine of a name; simulators keep the last."""
    _write(tmp_path / "dut.sv", _DUT)
    fl = _write(tmp_path / "x.f", "+define+W=2\n+define+W=4\ndut.sv\n")
    assert _elaborate(tmp_path, "-f", str(fl))["dut.d"]["type"] == "logic[3:0]"
    nodes = _elaborate(tmp_path, "-D", "W=8", "-f", str(fl))
    assert nodes["dut.d"]["type"] == "logic[7:0]"


def test_string_define_reaches_the_design(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    _write(tmp_path / "dut.sv", _DUT)
    fl = _write(tmp_path / "x.f", '+define+MSG=\\"hi\\"\ndut.sv\n')
    nodes = _elaborate(tmp_path, "-f", str(fl))
    assert "dut.g_hi.z" in nodes
    assert "error:" not in capsys.readouterr().err


def test_lint_honors_defines(tmp_path: Path) -> None:
    src = _write(
        tmp_path / "m.sv",
        "module m(input logic clk, d, output logic q);\n"
        "  always_ff @(posedge clk) q <= d;\n"
        "`ifdef BAD\n  initial q = 0;\n`endif\n"
        "endmodule\n",
    )
    assert lint.main(["--top", "m", str(src)]) == 0
    assert lint.main(["--top", "m", "-D", "BAD", str(src)]) == 1
    fl = _write(tmp_path / "x.f", "+define+BAD\nm.sv\n")
    assert lint.main(["--top", "m", "-f", str(fl)]) == 1


# -- unsupported directives (#326) -------------------------------------------


@pytest.mark.parametrize(
    ("text", "named", "kept"),
    [
        ("-y lib", "-y lib", []),
        ("-y\nlib", "-y lib", []),
        ("-timescale 1ns/1ps", "-timescale 1ns/1ps", []),
        ("-timescale=1ns/1ps", "-timescale=1ns/1ps", []),
        ("+libext+.v+.sv", "+libext+.v+.sv", []),
        ("-sverilog", "-sverilog", []),
        ("-full64", "-full64", []),
        # Its modules may be ones the design needs, so the file is still read.
        ("-v cells.v", "-v cells.v", ["cells.v"]),
    ],
)
def test_unsupported_directive_warns_once(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    text: str,
    named: str,
    kept: list[str],
) -> None:
    fl = _write(tmp_path / "x.f", f"// header\n{text}\ntop.sv\n")
    files, _, _ = _parse(fl)
    assert [Path(f).name for f in files] == [*kept, "top.sv"]
    out, err = capsys.readouterr()
    assert out == "", "stdout carries the model"
    assert len(err.splitlines()) == 1, err
    assert f"{fl}:2:" in err and f"'{named}'" in err, err


def test_supported_directives_do_not_warn(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    _write(tmp_path / "n.f", "b.sv\n")
    _parse(_write(tmp_path / "x.f", "+incdir+i\n-I i\n+define+A\n-DB\n-f n.f\na.sv\n"))
    assert capsys.readouterr().err == ""


# -- paths and comments (#326) -----------------------------------------------


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        (r"rtl\core\alu.sv", [r"rtl\core\alu.sv"]),
        (r'"rtl\my core\alu.sv" b.sv', [r"rtl\my core\alu.sv", "b.sv"]),
        ("'my rtl/a.sv'", ["my rtl/a.sv"]),
        (r"my\ rtl/a.sv", ["my rtl/a.sv"]),
        ("rtl//core/a.sv", ["rtl/core/a.sv"]),
        ("a.sv # don't parse this", ["a.sv"]),
        ("a.sv // don't parse this", ["a.sv"]),
        ("a.sv //glued comment", ["a.sv"]),
        ("a#1.sv", ["a#1.sv"]),
        ("$RTL_326/a.sv ${RTL_326}/b.sv $(RTL_326)/c.sv", ["r/a.sv", "r/b.sv", "r/c.sv"]),
        ("$UNSET_326/a.sv", ["$UNSET_326/a.sv"]),
    ],
)
def test_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, text: str, expected: list[str]
) -> None:
    monkeypatch.setenv("RTL_326", "r")
    monkeypatch.delenv("UNSET_326", raising=False)
    files, _, _ = _parse(_write(tmp_path / "x.f", text + "\n"))
    assert files == [str(tmp_path / e) for e in expected]


def test_quoted_windows_incdir_keeps_trailing_backslash(tmp_path: Path) -> None:
    _, incdirs, _ = _parse(_write(tmp_path / "x.f", '+incdir+"rtl\\my inc\\"\n'))
    assert incdirs == [str(tmp_path / "rtl\\my inc\\")]


@pytest.mark.parametrize(
    ("text", "names"),
    [
        ("$UNSET_326/a.sv", "$UNSET_326/a.sv"),
        ("-f missing.f", "missing.f"),
        ("-y", "x.f:1: -y needs an argument"),
        ('"a.sv', "x.f:1: unclosed quote"),
    ],
)
@pytest.mark.parametrize("run", [main, lint.main])
def test_bad_input_is_an_error_not_a_traceback(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], run, text: str, names: str
) -> None:
    fl = _write(tmp_path / "x.f", text + "\n")
    assert run(["--top", "dut", "-f", str(fl)]) == 1
    out, err = capsys.readouterr()
    assert out == ""
    assert err.startswith("error: ") and names in err, err
