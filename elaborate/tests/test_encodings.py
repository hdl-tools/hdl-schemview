"""Source files that are not plain ASCII with LF line ends (#344)."""
from __future__ import annotations

from pathlib import Path

import pytest

from svxprobe_elaborate.elaborate import build_model
from svxprobe_elaborate.lint import lint_files


def _names(model: dict) -> list[str]:
    """What stands in the files where the model has a name."""
    data = {f["id"]: Path(f["path"]).read_bytes() for f in model["files"]}
    spans = [(r["file"], r["offset"], r["offset"] + r["len"]) for r in model["name_refs"]]
    return [data[file][start:end].decode() for file, start, end in spans]


def test_no_code_is_lost_after_a_latin1_character(tmp_path: Path) -> None:
    """slang skips what follows such a character, here the end of a comment, a string or
    a macro's text."""
    inc = tmp_path / "inc.svh"
    inc.write_bytes(b"/* caf\xe9 */ logic in_header; /* x */\n")
    src = tmp_path / "m.sv"
    src.write_bytes(
        b"/* caf\xe9*/ `define MSG \"\xb5 caf\xe9\"\n"
        b"`define P(x) parameter X = x\n"
        b'module m;\n  `include "inc.svh"\n'
        b"/* \xe9 */ logic a; /* \xc3\xa9 \xe9*/ logic b;\n"
        b"  assign a = b; // \xe9\n  assign in_header = a;\n"
        b"  parameter string S = `MSG;\n  `P(\"caf\xe9\");\n"
        b"`ifdef NOT_DEFINED\n  \xe9*/ \"\xe9\n`endif\nendmodule\n"
    )
    model = build_model([str(src)], top="m", include_dirs=[str(tmp_path)], name_refs=True)
    names = ["m", "a", "b", "a", "b", "in_header", "a", "S", "in_header"]
    assert _names(model) == names
    paths = {n["path"] for n in model["nodes"]}
    assert {"m.a", "m.b", "m.in_header", "m.S", "m.X"} <= paths


def test_lint_reads_all_of_a_latin1_file(tmp_path: Path) -> None:
    src = tmp_path / "m.sv"
    src.write_bytes(
        b"module m(input logic clk, output logic q);\n"
        b"/* \xe9 */ always_ff @(posedge clk) q <= 1'b1; /* x */\n"
        b"  always_ff @(posedge clk) q <= 1'b0;\nendmodule\n"
    )
    assert [f.path for f in lint_files([str(src)], top="m")] == ["m.q"]


def test_a_latin1_string_in_a_macro_argument_is_where_it_was_written(tmp_path: Path) -> None:
    src = tmp_path / "m.sv"
    data = b'`define A(x) x\nmodule m;\n  `A(parameter string T = "caf\xe9");\nendmodule\n'
    src.write_bytes(data)
    model = build_model([str(src)], top="m")
    span = next(n["def_range"] for n in model["nodes"] if n["path"] == "m.T")
    assert data[span["start"]["offset"] : span["end"]["offset"]] == b'T = "caf\xe9"'


@pytest.mark.parametrize("end", ["\n", "\r\n", "\r", "\n\r"])
def test_hls_lines_are_slang_lines(tmp_path: Path, end: str) -> None:
    c_lines = ["// \u2028 \f \v \x1c \x85", "int x;", "int y;", ""]
    c = end.join(c_lines).encode()
    (tmp_path / "foo.cpp").write_bytes(c)
    rtl = ["// \u2028 \f \v \x1c \x85", "module m(output x);", "assign x = 1; // foo.cpp:3"]
    text = end.join([*rtl, "endmodule", ""]).encode()
    src = tmp_path / "m.sv"
    src.write_bytes(text)
    model = build_model([str(src)], top="m", hls_map=True)

    [entry] = model["source_map"]
    node = next(n for n in model["nodes"] if n["path"].startswith("m.$"))
    assert entry["generated"]["start"]["line"] == node["def_range"]["start"]["line"] == 3
    span = [entry["generated"][at]["offset"] for at in ("start", "end")]
    assert text[slice(*span)].decode() == rtl[2] + end
    span = [entry["source"][at]["offset"] for at in ("start", "end")]
    assert c[slice(*span)].decode() == "int y;" + end
