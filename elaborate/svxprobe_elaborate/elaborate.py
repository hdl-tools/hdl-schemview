"""Elaborate a SystemVerilog design with pyslang and emit the Node-model JSON.

Phase 0 scope: emit the *structural spine* — Instances, generate blocks, and the
signal leaves (ports / nets / variables) — with canonical paths, source ranges,
and a stable ``symbol_key``. Connectivity (``drivers``/``loads``) and the
waveform index are Phase 1.

Usage:
    python -m svxprobe_elaborate.elaborate --top picorv32_soc \\
        fixtures/picorv32_soc/rtl/*.sv -o out.json

    # or drive it from one or more EDA-style filelists:
    python -m svxprobe_elaborate.elaborate --top core -f rtl.f -f extra.f -o out.json
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from functools import partial
from itertools import combinations
from typing import Any, Callable, Iterator, NamedTuple, Optional

import pyslang
from pyslang import Bag, Diags, SourceLocation, SourceManager, SourceRange
from pyslang.analysis import AnalysisManager
from pyslang.ast import (
    ArgumentDirection,
    CaseStatementCondition,
    Compilation,
    CompilationOptions,
    EvalContext,
    ExpressionStatement,
    Statement,
    SubroutineSymbol,
    ValuePath,
    VariableFlags,
    VariableLifetime,
    VisitAction,
)
from pyslang.parsing import PreprocessorOptions
from pyslang.syntax import SyntaxKind, SyntaxTree

SCHEMA_VERSION = 1

# Default HLS provenance-comment pattern (#159). HLS tools (Vitis, Intel, Bambu,
# LegUp, ...) write the originating C/C++ file:line into the generated RTL as a
# line comment, e.g. `assign x = a + b;  // foo.cpp:42` or `// Operation 5
# [foo.cpp:42]`. This finds a `<path>.<ext>:<line>` reference anywhere after a `//`.
# Override with --hls-comment-re for a vendor-specific form.
HLS_COMMENT_RE = r"//.*?(?P<file>[\w./\\-]+\.(?:c|cc|cpp|cxx|h|hpp)):(?P<line>\d+)"

# C/C++ source extensions → the `language` tag stored on their file-table entry.
_C_LANGS = {
    ".c": "c",
    ".h": "c",
    ".cc": "cpp",
    ".cpp": "cpp",
    ".cxx": "cpp",
    ".hpp": "cpp",
}


def _lang_of(path: str) -> str:
    """The `language` tag for a C/C++ source path (defaults to cpp)."""
    _, ext = os.path.splitext(path)
    return _C_LANGS.get(ext.lower(), "cpp")


def _line_starts(data: bytes) -> list[int]:
    """Byte offset of the start of each line (0-based line index → offset). Lines end
    where slang ends them, so that line numbers mean the same in all of the model."""
    return [0, *(m.end() for m in re.finditer(rb"\r\n|\n\r|\r|\n", data))]


def _as_utf8(data: bytes) -> str:
    """`data` with a ``?`` for each byte that is not UTF-8, so that offsets stay."""
    return re.sub("[\udc80-\udcff]", "?", data.decode("utf-8", "surrogateescape"))


# slang SymbolKind name -> Node-model kind. Anything not in this map is not a
# spine node (parameters, genvars, modports, procedural blocks, imports, ...);
# we still descend through scopes that can contain spine nodes.
_KIND_MAP = {
    "Instance": "Instance",
    "GenerateBlock": "GenBlock",
    "GenerateBlockArray": "GenBlock",
    "Net": "Net",
    "Port": "Port",
    "Variable": "Var",
    # Parameters/localparams are emitted so the matcher can distinguish a
    # simulator-dumped parameter (not a real signal) from an unmatched signal,
    # independent of whether the trace format tags it as a parameter.
    "Parameter": "Param",
    # An interface's modport (a named view of the bundle). A modport-specialized
    # interface port on a consumer (`mem_if.mem bus`) is an `InterfacePort`, which
    # we model as an `Interface` node carrying the selected view (see `_add`).
    # ModportPort symbols stay non-spine in general (views of existing signals),
    # with one exception: on a modport-specialized interface port every member has
    # one concrete direction, so they emit as that node's directional `Port`
    # children (see `_add_modport_pins`).
    "Modport": "Modport",
    "InterfacePort": "Interface",
}


# Node-model kind -> NameClass for a *declaration* name token (#225). Only real
# declarations are listed: the logic spine (`Ff`/`Comb`/`Assign`) and the gate-level
# primitives declare nothing, so they never contribute a name ref.
_NAME_CLASS_BY_NODE_KIND = {
    "Instance": "instance",
    "Interface": "instance",
    "Modport": "modport",
    "Port": "port",
    "Net": "signal",
    "Var": "signal",
    "Memory": "signal",
    "Param": "param",
}

# slang SymbolKind name -> NameClass for a *reference* occurrence (#225). The class is
# read off the symbol slang resolved the identifier to — a lookup, never the token text.
# A symbol kind absent from this map yields no ref: an uncolored identifier, never a
# guessed one.
_NAME_CLASS_BY_SYM_KIND = {
    "Variable": "signal",
    "Net": "signal",
    "Port": "port",
    "InterfacePort": "port",
    "ModportPort": "port",
    "FormalArgument": "signal",
    "Parameter": "param",
    "TypeParameter": "param",
    "Specparam": "param",
    "EnumValue": "enum-member",
    "Genvar": "genvar",
    "Instance": "instance",
    "Subroutine": "function",
    "Modport": "modport",
}

# Tie-break when two records land on the same span with the same `rel` — the
# port/backing-net dual declaration is the real case (both sit on one token).
# Lower wins.
_NAME_CLASS_RANK = {
    "port": 0,
    "instance": 1,
    "modport": 2,
    "param": 3,
    "enum-member": 4,
    "genvar": 5,
    "function": 6,
    "type": 7,
    "signal": 8,
    "module": 9,
}


def _is_interface_instance(sym: Any) -> bool:
    """True if `sym` is an instance whose definition is an `interface` (not a
    module) — so it can be retagged from the generic `Instance` to `Interface`."""
    defn = getattr(getattr(sym, "body", None), "definition", None)
    dk = str(getattr(defn, "definitionKind", "")).split(".")[-1]
    return dk == "Interface"


def _kind_name(sym: Any) -> str:
    return str(sym.kind).replace("SymbolKind.", "")


def _is_assignment(expr: Any) -> bool:
    """An assignment, not an assignment *pattern* (`'{default: 0}`)."""
    return _kind_name(expr).split(".")[-1] == "Assignment"


def _op_name(expr: Any) -> str:
    """Bare operator name of a Binary/Unary expression (`BinaryAnd`, `BitwiseNot`,
    …). slang prints it as ``BinaryOperator.BinaryAnd``; take the last segment."""
    return str(getattr(expr, "op", "")).split(".")[-1]


def _store_target(expr: Any) -> Optional[Any]:
    """What an assignment, `++` or `--` stores to, None for any other expression."""
    if _is_assignment(expr):
        return expr.left
    if "UnaryOp" in _kind_name(expr) and _op_name(expr).endswith(("increment", "decrement")):
        return expr.operand
    return None


def _reads_target(store: Any) -> bool:
    """Whether the stored value is made from the old one (`y += b`, `y++`)."""
    return not _is_assignment(store) or store.isCompound


def _may_not_run(node: Any) -> bool:
    """Whether `node` can leave out some of what is under it, as a loop, a `?:` or the
    right side of `&&` does."""
    if isinstance(node, Statement):
        return not isinstance(node, ExpressionStatement)
    return "ConditionalOp" in _kind_name(node) or _op_name(node) in (
        "LogicalAnd", "LogicalOr", "LogicalImplication",
    )


class _NetInitializer:
    """Presents a net declaration initializer (``wire w = expr;``) to
    ``_logic_edges`` as a continuous assign (#110): ``assignment`` is the RHS
    expression and ``target_path`` the initialized net's canonical path — its
    l-value, which the RHS-only expression tree cannot name itself."""

    def __init__(self, expr: Any, target_path: str) -> None:
        self.assignment = expr
        self.target_path = target_path


class _PortExpression:
    """Presents an expression on an instance port (`.rst_n(~rst)`, `.y({r, s})`) to
    ``_logic_edges`` as the continuous assign it stands for (IEEE 1800 §23.3.3, #330).
    ``port`` is the port's node id and its direction. slang gives an output or inout as
    an assignment whose RHS is empty, so neither side of it names the port."""

    def __init__(self, expr: Any, port: tuple[int, str]) -> None:
        self.assignment = expr
        self.port = port


class _UnnamedBlocks:
    """Canonical paths inside unnamed procedural blocks (#322).

    slang gives an unnamed `begin … end` (or a `for (int i …)`) no path segment, so its
    locals look like members of the enclosing scope: two blocks that each declare `tmp`
    would share one path, and a local `i` would clash with an instance `i`. Every block
    that declares something gets a segment `$blkN` instead, numbered from 1 in source
    order within the scope that holds it; `$` starts no SystemVerilog name. In the
    `else` clause of an assertion the segment is `$elseN`: Verilator numbers those blocks
    before the ones of the pass clause, so the matcher must not rely on their order.

    pyslang cannot lead from a symbol back to its block, so the walk registers each
    member as it passes, and references look it up by path and declaration site.
    """

    def __init__(self) -> None:
        # slang's path -> declaration site -> canonical path
        self._paths: dict[str, dict[tuple[Any, int], str]] = {}

    def register(self, sym: Any, raw: str, path: str) -> None:
        loc = getattr(sym, "location", None)
        if loc is not None:
            self._paths.setdefault(raw, {})[(loc.buffer, loc.offset)] = path

    def path(self, sym: Any) -> Optional[str]:
        """Canonical path of any symbol: slang's own, unless an unnamed block holds it."""
        raw = getattr(sym, "hierarchicalPath", None)
        sites = self._paths.get(raw)
        loc = getattr(sym, "location", None) if sites else None
        return sites.get((loc.buffer, loc.offset), raw) if loc is not None else raw


def _in_assertion_else(block: Any) -> bool:
    """True for a procedural block inside the `else` clause of an assertion."""
    node = getattr(block, "syntax", None)
    while node is not None and node.parent is not None:
        if node.kind == SyntaxKind.ElseClause and node.parent.kind == SyntaxKind.ActionBlock:
            return True
        node = node.parent
    return False


# The frontend decodes values into doubles, which are exact up to here (2^53 - 1).
MAX_ENUM_VALUE = 2**53 - 1


def _enum_members(enum_type: Any) -> Optional[list[dict[str, Any]]]:
    """`[{name, value}]` for an enum type: the value slang computed for each member, as
    the unsigned bits a trace shows. Members with x/z bits are left out, since no number
    names them. Returns None when a value is missing or above `MAX_ENUM_VALUE`, or when
    no member is left."""
    out: list[dict[str, Any]] = []
    for mem in enum_type:
        bits = mem.value.value
        if not isinstance(bits, pyslang.SVInt):  # no value, or one of an illegal `enum real`
            return None
        if bits.hasUnknown:
            continue
        value = int(bits) & ((1 << bits.bitWidth) - 1)
        if value > MAX_ENUM_VALUE:
            return None
        out.append({"name": mem.name, "value": value})
    return out or None


Bits = tuple[tuple[int, int], ...]  # (low, high) ranges, both ends included
WHOLE: Bits = ((0, sys.maxsize),)


def _without(bits: Bits, taken: Bits) -> Bits:
    """`bits` less the ones in `taken`."""
    for lo, hi in taken:
        bits = tuple(
            r
            for a, b in bits
            for r in ((a, min(b, lo - 1)), (max(a, hi + 1), b))
            if r[0] <= r[1]
        )
    return bits


def _union(a: Bits, b: Bits) -> Bits:
    out: list[tuple[int, int]] = []
    for lo, hi in sorted({*a, *b}):
        if out and lo <= out[-1][1] + 1:
            out[-1] = (out[-1][0], max(out[-1][1], hi))
        else:
            out.append((lo, hi))
    return tuple(out)


class _Part(NamedTuple):
    """The bits of a signal that an expression reads or writes."""

    may: Bits  # all it can touch: a variable index can reach any element
    must: Bits  # the ones it touches for certain
    # Of a variable select whose index the block leaves alone: equal ones pick equal bits.
    select: Optional[tuple] = None

    def join(self, other: "_Part") -> "_Part":
        if self == other:
            return self
        return _Part(_union(self.may, other.may), _union(self.must, other.must))


class _Write(NamedTuple):
    """What a block has stored to a part of a signal: an assignment not emitted yet as
    ``("assign", expr, env)``, an endpoint, or None for a value the lowering cannot give."""

    part: _Part
    value: Optional[tuple]


Writes = tuple[_Write, ...]


class _Store(NamedTuple):
    """One place in the source that stores to a signal."""

    at: Any  # the expression that does it: a call, for what a function or task stores
    target: Any
    blocking: bool
    sure: bool  # it always runs, and the new value owes nothing to the old one


class Elaborator:
    """Drives a pyslang Compilation and serializes its hierarchy."""

    def __init__(
        self,
        files: list[str],
        top: Optional[str] = None,
        include_dirs: Optional[list[str]] = None,
        gate_level: bool = False,
        hls_map: bool = False,
        hls_comment_re: Optional[str] = None,
        hls_src: Optional[list[str]] = None,
        name_refs: bool = False,
        defines: Optional[list[str]] = None,
    ) -> None:
        # Opt-in identifier-occurrence spans (#225): every declaration name token and
        # every resolved value reference, so the source pane can color identifiers and
        # a click on a *usage* can resolve to the signal it names. Off by default ⇒
        # output byte-identical (no `name_refs` key at all).
        self.name_refs = name_refs
        self.name_ref_rows: list[dict[str, Any]] = []
        # (node id, declaring symbol) for every spine node, so the name-ref pass can
        # take each declaration's name token without re-walking the hierarchy.
        self._decl_syms: list[tuple[int, Any]] = []
        # (file, offset) -> the winning record for that span (see `_add_name_ref`).
        self._name_ref_index: dict[tuple[int, int], dict[str, Any]] = {}
        # Opt-in gate-level projection (#157, ADR 0005): decompose process/assign
        # RHS expressions into gate/mux primitive nodes *in addition* to the
        # process-level logic nodes. Off by default ⇒ output byte-identical.
        self.gate_level = gate_level
        # Opt-in HLS C/C++ ↔ RTL provenance map (#159): scan the generated RTL's
        # line-annotated comments for the originating C source and emit a source_map.
        # Off by default ⇒ output byte-identical (no `language`, no `source_map`).
        self.hls_map = hls_map
        self.hls_re = re.compile(hls_comment_re or HLS_COMMENT_RE)
        # Explicitly declared C/C++ sources (#222). A *file* is a declared source,
        # registered eagerly so a header no comment mentions is still browsable; a
        # *directory* is a search root for resolving provenance-comment paths (not
        # auto-registered — a src/ tree would pull in files nobody asked for). C is
        # never parsed (ADR 0006), so these are search paths, not compiler includes.
        self.hls_src_files: list[str] = []
        self.hls_src_roots: list[str] = []
        for _p in hls_src or []:
            (self.hls_src_roots if os.path.isdir(_p) else self.hls_src_files).append(_p)
        # Emitted C↔RTL correspondences and a cache of each scanned file's line-starts.
        self.source_map: list[dict[str, Any]] = []
        self._line_start_cache: dict[str, Optional[list[int]]] = {}
        # Source files as bytes, read only to recognise pasted tokens (`_is_pasted`).
        self._file_bytes: dict[str, bytes] = {}
        opts = CompilationOptions()
        if top:
            opts.topModules = {top}
        tree, self.sm = parse_sources(files, include_dirs, defines)
        self.comp = Compilation(Bag([opts]))
        self.comp.addSyntaxTree(tree)
        self._unnamed_blocks = _UnnamedBlocks()
        self.nodes: list[dict[str, Any]] = []
        # Normalized enum table: canonical type string -> {width, members}. Filled as
        # enum-typed signals are walked; referenced by node["type"] (#81). None marks a
        # type string that has no usable table (see `_record_enum`).
        self.enums: dict[str, Optional[dict[str, Any]]] = {}
        # Enum types already recorded, since reading a type's members once per signal is slow.
        self._seen_enums: set[tuple[str, Any]] = set()
        # Many signals share a type, and asking slang about one takes several calls. Not
        # keyed by the type's string: one string can stand for two sizes.
        self._bit_widths: dict[tuple[Any, str], Optional[int]] = {}
        self._file_ids: dict[str, int] = {}
        self.files: list[dict[str, Any]] = []
        # (instance node id, InstanceSymbol) collected for edge extraction.
        self.instances: list[tuple[int, Any]] = []
        # (interface port node id, InstanceSymbol of the interface it is connected to).
        self.interface_ports: list[tuple[int, Any]] = []
        # (pin node id, underlying member path, dir) for each modport member pin,
        # collected for edge extraction (the pin wires to its bundle member).
        self.modport_pins: list[tuple[int, str, str]] = []
        # Their ids: a pin is a *view* of its member, never the member itself,
        # so path resolution (`_pick_node`) must not land on a pin while a real
        # signal exists at the same path.
        self._modport_pin_ids: set[int] = set()
        # (logic node id, symbol, role) for process-level logic-edge extraction —
        # inferred registers (`ff`) and combinational blocks (`comb`).
        self.logic_blocks: list[tuple[int, Any, str]] = []
        # Statement-lowering state of the block being decomposed (#329): what the
        # expression being emitted reads instead of a net, and how the block
        # writes each signal. See `_emit_in` and `_scan_last_writes`.
        self._env: dict[Optional[tuple], Optional[tuple]] = {}
        self._last_write: dict[str, Optional[tuple[int, int]]] = {}
        # By `_assign_key`: the endpoint of each assignment this pass has emitted, and
        # the ones whose value it found replaced. The flat pass leaves both alone.
        self._emitted: dict[Optional[tuple], Optional[tuple]] = {}
        self._replaced: set[Optional[tuple]] = set()
        # What each function and task stores to, as (target, blocking).
        self._call_stores: dict[Any, list[tuple[Any, bool]]] = {}
        # `initial` blocks collected for the $readmemh INIT-marker pass (#112).
        # `initial` stays non-logic (ADR 0004); we only scan it to attribute a
        # `$readmem*` initializer to the memory array it targets.
        self.init_blocks: list[Any] = []
        # Source locations slang's analysis flags as inferring a latch (set in build).
        self._inferred_latch_locs: set[tuple[Any, int]] = set()

    # -- source-range helpers ------------------------------------------------
    def _file_id(self, path: str, language: Optional[str] = None) -> int:
        # Store paths with forward slashes so the golden is byte-identical across
        # OSes (slang yields the platform separator); a no-op on POSIX.
        path = path.replace("\\", "/")
        fid = self._file_ids.get(path)
        if fid is None:
            fid = len(self.files)
            self._file_ids[path] = fid
            entry: dict[str, Any] = {"id": fid, "path": path}
            # `language` is only ever set by the opt-in HLS pass (#159); the default
            # elaboration path never passes it, so default output stays byte-identical.
            if language is not None:
                entry["language"] = language
            self.files.append(entry)
        elif language is not None:
            self.files[fid].setdefault("language", language)
        return fid

    def _loc(self, sl: Any) -> dict[str, int]:
        return {
            "line": self.sm.getLineNumber(sl),
            "col": self.sm.getColumnNumber(sl),
            "offset": sl.offset,
        }

    def _call_depth(self, sl: Any) -> int:
        """How many macro calls `sl` is inside of; 0 is text of a file."""
        depth = 0
        while self.sm.isMacroLoc(sl):
            sl = self.sm.getExpansionLoc(sl)
            depth += 1
        return depth

    def _in_one_argument(self, start: Any, end: Any) -> bool:
        """True when a range stays inside the text that a macro call gives for one
        argument. slang gives that text several buffers when it holds macro calls of its
        own. It treats a default argument alike, but the call does not contain that one."""
        sm = self.sm
        if not (sm.isMacroArgLoc(start) and sm.isMacroArgLoc(end)):
            return False
        if start.buffer != end.buffer and sm.getExpansionRange(start) != sm.getExpansionRange(end):
            return False
        call = sm.getExpansionRange(sm.getExpansionLoc(start))
        given = sm.getOriginalLoc(start)
        while given.buffer != call.start.buffer and sm.isMacroLoc(given):
            given = sm.getExpansionLoc(given)
        return (
            given.buffer == call.start.buffer
            and call.start.offset <= given.offset < call.end.offset
        )

    def _file_span(self, start: Any, end: Any, pasted: bool = False) -> tuple[Any, Any, bool]:
        """Where a range stands in the source files, and whether its text is written
        there (#345). Macro text has a buffer of its own, whose offsets mean nothing in
        the file: a macro argument is taken to where the user wrote it, any other macro
        text to the whole call. `pasted` says that an end is a token made with ``` `` ```,
        which slang places at its first piece although it is written nowhere."""
        sm = self.sm
        written = True
        while sm.isMacroLoc(start) or sm.isMacroLoc(end):
            if not pasted and self._in_one_argument(start, end):
                start, end = sm.getOriginalLoc(start), sm.getOriginalLoc(end)
                continue
            # Leave the inner call first, so that both ends meet in the same text.
            depth_s, depth_e = self._call_depth(start), self._call_depth(end)
            if depth_s >= depth_e:
                start = sm.getExpansionRange(start).start
            if depth_e >= depth_s:
                end = sm.getExpansionRange(end).end
            pasted = written = False
        return start, end, written

    def _is_pasted(self, sl: Any, text: str) -> bool:
        """True if the token `text` at `sl` was pasted together from a macro argument
        and more, so that the argument's source reads differently."""
        if not self.sm.isMacroArgLoc(sl):
            return False
        sl = self.sm.getFullyOriginalLoc(sl)
        path = self.sm.getFileName(sl)
        if path not in self._file_bytes:
            try:
                with open(path, "rb") as fh:
                    self._file_bytes[path] = _as_utf8(fh.read()).encode()
            except OSError:
                self._file_bytes[path] = b""
        want = text.encode()
        return self._file_bytes[path][sl.offset : sl.offset + len(want)] != want

    def _has_pasted_end(self, syntax: Any) -> bool:
        """True if the first or last token of `syntax` is a pasted one."""
        # An expression in parentheses has its own range, but the syntax with them.
        while syntax is not None and syntax.kind == SyntaxKind.ParenthesizedExpression:
            syntax = syntax.expression
        if syntax is None:
            return False
        for token in (syntax.getFirstToken(), syntax.getLastToken()):
            if not self.sm.isMacroArgLoc(token.location):
                continue
            if self._is_pasted(token.location, token.rawText):
                return True
        return False

    def _file_range(self, sr: Any, syntax: Any = None) -> dict[str, Any]:
        """A slang source range as a model `Range`."""
        start, end, _ = self._file_span(sr.start, sr.end, self._has_pasted_end(syntax))
        return {
            "file": self._file_id(self.sm.getFileName(start)),
            "start": self._loc(start),
            "end": self._loc(end),
        }

    def _range_from_syntax(self, sym: Any) -> Optional[dict[str, Any]]:
        syntax = getattr(sym, "syntax", None)
        if syntax is None:
            return None
        try:
            sr = syntax.sourceRange
        except Exception:
            return None
        return self._file_range(sr, syntax)

    def _point_range(self, sl: Any) -> Optional[dict[str, Any]]:
        try:
            return self._file_range(SourceRange(sl, sl))
        except Exception:
            return None

    # -- HLS provenance (#159) ----------------------------------------------
    def _read_line_starts(self, disk_path: str) -> Optional[list[int]]:
        """Line-start offsets for a file on disk, cached; None if unreadable."""
        if disk_path not in self._line_start_cache:
            try:
                with open(disk_path, "rb") as fh:
                    self._line_start_cache[disk_path] = _line_starts(fh.read())
            except OSError:
                self._line_start_cache[disk_path] = None
        return self._line_start_cache[disk_path]

    @staticmethod
    def _line_range(file_id: int, starts: list[int], line_1based: int) -> Optional[dict[str, Any]]:
        """A whole-line source range (col 1..end) for a 1-based line number."""
        idx = line_1based - 1
        if idx < 0 or idx >= len(starts):
            return None
        start_off = starts[idx]
        end_off = starts[idx + 1] if idx + 1 < len(starts) else start_off
        return {
            "file": file_id,
            "start": {"line": line_1based, "col": 1, "offset": start_off},
            "end": {"line": line_1based, "col": 1, "offset": end_off},
        }

    def _scan_hls_provenance(self) -> None:
        """Scan the generated RTL for HLS provenance comments and build the source_map.

        Line-based over each already-registered RTL file's raw text (independent of
        pyslang trivia). Each `<c-file>:<line>` comment links that RTL line to the C
        line — the authoritative C↔RTL correspondence, a lookup not a heuristic. Tags
        RTL files `systemverilog` and each referenced C file by extension.
        """
        rtl_files = list(self.files)  # snapshot: only RTL entries exist pre-scan
        for entry in rtl_files:
            entry["language"] = "systemverilog"
            rtl_path = entry["path"]
            data: Optional[bytes]
            try:
                with open(rtl_path, "rb") as fh:
                    data = fh.read()
            except OSError:
                continue  # best-effort: an unreadable source just yields no map
            starts = _line_starts(data)
            self._line_start_cache[rtl_path] = starts
            rtl_dir = os.path.dirname(rtl_path)
            for line_idx, start in enumerate(starts):
                end = starts[line_idx + 1] if line_idx + 1 < len(starts) else len(data)
                text = data[start:end].decode("utf-8", "replace")
                m = self.hls_re.search(text)
                if not m:
                    continue
                c_ref, c_line = m.group("file"), int(m.group("line"))
                c_disk = self._resolve_c_ref(c_ref, rtl_dir)
                c_starts = self._read_line_starts(c_disk)
                if c_starts is None:
                    continue  # C source not on disk → can't build a real range
                gen = self._line_range(entry["id"], starts, line_idx + 1)
                c_id = self._file_id(c_disk, language=_lang_of(c_ref))
                src = self._line_range(c_id, c_starts, c_line)
                if gen is not None and src is not None:
                    self.source_map.append({"generated": gen, "source": src})

    def _resolve_c_ref(self, c_ref: str, rtl_dir: str) -> str:
        """Resolve a provenance comment's C path to a path on disk (#222).

        Ordered, deterministic and declaration-driven — never a name guess:

        1. an absolute ref that exists on disk;
        2. each declared search root, in declaration order;
        3. a declared source whose basename matches — only when *exactly one* does
           (several ⇒ genuinely ambiguous, so warn and fall through rather than
           silently pick one);
        4. the RTL file's own directory — the pre-#222 behavior, so a design that
           declares nothing resolves exactly as it did before.

        Rung 1 falling through when the path does not exist is what rescues a
        vendor-mangled absolute path baked in on the build machine.
        """
        if os.path.isabs(c_ref):
            if os.path.exists(c_ref):
                return c_ref
        else:
            for root in self.hls_src_roots:
                cand = os.path.normpath(os.path.join(root, c_ref))
                if os.path.exists(cand):
                    return cand
        base = os.path.basename(c_ref)
        matches = [p for p in self.hls_src_files if os.path.basename(p) == base]
        if len(matches) == 1:
            return matches[0]
        if len(matches) > 1:
            print(
                f"svxprobe-elaborate: ambiguous C source basename {base!r} "
                f"({len(matches)} declared sources match); not resolving by basename",
                file=sys.stderr,
            )
        # Keep the original basis so `src_root` resolves RTL and C the same way.
        if os.path.isabs(c_ref):
            return c_ref
        return os.path.normpath(os.path.join(rtl_dir, c_ref))

    def _register_declared_c_sources(self) -> None:
        """Register every explicitly declared C/C++ source file (#222).

        The files table is otherwise populated purely as a side effect of range
        registration, so a header that no provenance comment mentions never appears
        at all. Registering it here makes it browsable in the C pane even when it has
        no RTL correspondence. Runs *after* `_scan_hls_provenance`, whose RTL snapshot
        would otherwise tag these files `systemverilog`.
        """
        for path in self.hls_src_files:
            self._file_id(path, language=_lang_of(path))

    def _range_from_expr(self, expr: Any) -> Optional[dict[str, Any]]:
        """`def_range` for a gate-level primitive: the *sub-expression's* own
        ``sourceRange`` (a span within a line, e.g. the ``a & b`` fragment). This
        is the one scoped relaxation of ADR 0004's "one box = one source
        construct" — sanctioned for the opt-in gate-level projection by ADR 0005 —
        so clicking a gate still cross-probes to source by lookup, never a guess."""
        try:
            return self._file_range(expr.sourceRange, expr.syntax)
        except Exception:
            return None

    def _value_sym_path(self, sym: Any) -> Optional[str]:
        """Canonical path of a referenced value symbol. A ModportPort is slang's view
        of an interface member as seen through a modport-qualified port (its own path,
        e.g. `...bus.mem.valid`, names no model node); resolve it to the underlying
        signal via slang's `internalSymbol` link — a model lookup, not a name guess.
        Returns None for a ModportPort with no resolvable member (never guess), and for
        the index of a `foreach` or an array method (`a.sum(x) with (…)`): that is no
        model node, but slang's path for it can be the one of a signal (#322)."""
        kind = _kind_name(sym) if sym is not None else None
        if kind is None or kind == "Iterator":
            return None
        if kind == "ModportPort":
            sym = getattr(sym, "internalSymbol", None)
        return self._unnamed_blocks.path(sym) if sym is not None else None

    # -- node emission -------------------------------------------------------
    def _add(
        self, sym: Any, kind: str, parent: Optional[int], path: Optional[str] = None
    ) -> int:
        """Emit a node for `sym`. `path` overrides the node's canonical identity
        (path + symbol_key) when the symbol is a *view* of another signal — a
        modport pin carries the path of the member it exposes."""
        nid = len(self.nodes)
        self._decl_syms.append((nid, sym))
        if path is None:
            path = self._unnamed_blocks.path(sym) or ""
        node: dict[str, Any] = {
            "id": nid,
            "kind": kind,
            "name": getattr(sym, "name", "") or "",
            "path": path,
            "parent": parent,
            "children": [],
            "symbol_key": path,
            "def_range": None,
            "inst_range": None,
            "type": None,
            "dir": None,
            "const": None,
            "modport": None,
            "drivers": [],
            "loads": [],
        }
        # A modport-specialized interface port records the view it selects (e.g.
        # `mem_if.mem bus` -> "mem"); a plain interface instance leaves it null.
        mp = getattr(sym, "modport", None)
        if isinstance(mp, str) and mp:
            node["modport"] = mp
        if kind in ("Instance", "Interface"):
            # def_range = the module/interface definition; inst_range = the
            # instantiation site. A consuming interface *port* has no body; its
            # definition is the interface type itself (`interfaceDef`).
            defn = getattr(getattr(sym, "body", None), "definition", None)
            if defn is None:
                defn = getattr(sym, "interfaceDef", None)
            if defn is not None:
                node["def_name"] = defn.name
                node["def_range"] = self._range_from_syntax(defn) or self._point_range(
                    defn.location
                )
            node["inst_range"] = self._range_from_syntax(sym)
        else:
            node["def_range"] = self._range_from_syntax(sym)
            if kind in ("Net", "Port", "Var", "Memory"):
                t = getattr(sym, "type", None)
                if t is not None:
                    node["type"] = str(t)
                    self._record_enum(str(t), t)
                    if (t, kind) not in self._bit_widths:
                        self._bit_widths[t, kind] = self._bit_width(t, kind)
                    width = self._bit_widths[t, kind]
                    if width is not None:
                        node["bit_width"] = width
            if kind == "Port":
                # Declared direction, so even unconnected pins land on the right
                # side of the schematic (inputs left, outputs right).
                d = str(getattr(sym, "direction", "")).split(".")[-1]
                node["dir"] = {"In": "in", "Out": "out", "InOut": "inout"}.get(d)
            if kind == "Modport":
                # Per-modport membership + directions as model data (#95). The
                # modport stays a view (no children/drivers/loads); this is
                # descriptive metadata for schematic modport rendering.
                node["members"] = self._modport_members(sym)
        self.nodes.append(node)
        if parent is not None:
            self.nodes[parent]["children"].append(nid)
        return nid

    @staticmethod
    def _modport_members(sym: Any) -> list[dict[str, str]]:
        """Membership of a modport view: each bundle member visible through it,
        with its direction — straight from slang's ``ModportPort`` (``direction``
        + ``internalSymbol``, no name heuristics). The member's own node lives in
        the parent interface instance at ``<parent path>.<name>``; members whose
        underlying signal slang cannot resolve are skipped (never guess)."""
        out: list[dict[str, str]] = []
        for mp in sym:
            if _kind_name(mp) != "ModportPort":
                continue
            if getattr(mp, "internalSymbol", None) is None:
                continue
            d = str(getattr(mp, "direction", "")).split(".")[-1]
            out.append(
                {
                    "name": getattr(mp, "name", "") or "",
                    "dir": {"In": "in", "Out": "out", "InOut": "inout"}.get(d, "inout"),
                }
            )
        return out

    def _add_interface_port(
        self, sym: Any, parent: Optional[int], iface: Any, dims: list[Any], index: str = ""
    ) -> None:
        """The node of an interface port, with the pins of its modport. `iface` is the
        interface instance it is connected to, for `_edges`: slang follows the connection
        to the instance itself, however many levels of ports lie between.

        The elements of an array port (`dims`: its unpacked dimensions) lead to different
        instances, so like those of an instance array each is a node of its own (#341)."""
        if dims and iface is not None:
            for i, element in enumerate(iface.elements, dims[0].lower):
                self._add_interface_port(sym, parent, element, dims[1:], f"{index}[{i}]")
            return
        nid = self._add(sym, "Interface", parent, path=f"{sym.hierarchicalPath}{index}")
        self.nodes[nid]["name"] += index
        if iface is None:
            return
        self.interface_ports.append((nid, iface))
        if self.nodes[nid]["modport"]:
            self._add_modport_pins(iface, nid)

    def _add_modport_pins(self, iface: Any, parent: int) -> None:
        """Directional member pins for a modport-specialized interface port.

        Through a named modport view every bundle member has one concrete
        direction, so each of the modport's ``ModportPort``s emits as a ``Port``
        child of the consumer's ``Interface`` node — direction and underlying
        member taken straight from slang (``direction`` / ``internalSymbol``, no
        name heuristics). A pin's path *is* the underlying member's canonical
        path (the pin is a view of that signal), so pin clicks cross-probe to
        the member's source and waveform as plain path lookups; ``_edges`` wires
        each pin to its member like an ordinary port connection. A bare
        interface port (no modport) stays port-less: its members carry both
        directions, so there is nothing unambiguous to pin.
        """
        # Not the modport of slang's `connection`: for an array that is always the one of
        # the first interface (#341).
        for mp in iface.body.find(self.nodes[parent]["modport"]):
            if _kind_name(mp) != "ModportPort":
                continue
            mpath = self._value_sym_path(mp)
            if not mpath:
                continue  # no underlying member resolved -> no pin; never guess
            nid = self._add(mp, "Port", parent, path=mpath)
            self._modport_pin_ids.add(nid)
            self.modport_pins.append((nid, mpath, self.nodes[nid]["dir"] or "inout"))

    @staticmethod
    def _bit_width(t: Any, kind: str) -> Optional[int]:
        """Bits of a signal of type `t`, or of one element when it is an unpacked array.
        None where the type string says it (`logic[31:2]`), for a single bit, and for a
        type without a fixed number of bits. A memory has it even where the type string
        says it, because the box is labelled with the number (#346)."""
        value = t.canonicalType.arrayElementType if t.isUnpackedArray else t
        ct = value.canonicalType
        # `True` asks for a type that bits can be assigned to, which rules out classes.
        if not (ct.isBitstreamType(True) and ct.isFixedSize):
            return None
        width = int(ct.bitstreamWidth)
        if kind == "Memory":
            return width
        if width == 1:
            return None
        if ct.isSimpleBitVector and not ct.isPredefinedInteger:
            if not (t.isAlias or value.isAlias):
                return None
            # The name of a typedef hides its range. A width stands for `[width-1:0]`, so
            # it must not be given for a typedef with other indexes.
            rng = ct.fixedRange
            if (rng.left, rng.right) != (width - 1, 0):
                return None
        return width

    def _record_enum(self, type_str: str, t: Any) -> None:
        """If `t` is (an alias of) an enum, record its value->name members once under
        `type_str` (the same string stored on the node), keyed so the frontend can map
        a signal's value to its state name. The type string names no parameter values, so
        it is shared by specializations that may differ, or not all be enums (`parameter
        type T`): such a string has no table, because one of them would show wrong names."""
        try:
            ct = t.canonicalType
        except Exception:
            return
        if not getattr(ct, "isEnum", False):
            self.enums[type_str] = None
            return
        if (type_str, ct) in self._seen_enums:
            return
        self._seen_enums.add((type_str, ct))
        members = _enum_members(ct)
        table = {"width": int(getattr(ct, "bitWidth", 0)), "members": members} if members else None
        if self.enums.setdefault(type_str, table) != table:
            self.enums[type_str] = None

    @staticmethod
    def _has_edge(timing: Any) -> bool:
        """True if a timing control is edge-sensitive (`posedge`/`negedge`/both) —
        i.e. a clocked process — vs level-sensitive (`@*`, `@(a or b)`)."""
        found = {"v": False}

        def cb(n: Any) -> None:
            e = getattr(n, "edge", None)
            if e is not None and str(e).split(".")[-1] in ("PosEdge", "NegEdge", "BothEdges"):
                found["v"] = True

        if timing is not None:
            try:
                timing.visit(cb)
            except Exception:
                pass
        return found["v"]

    @staticmethod
    def _stmt_kind(stmt: Any) -> str:
        """Bare statement-kind name (`Timed`, `Block`, `Conditional`, …)."""
        return str(getattr(stmt, "kind", "")).split(".")[-1]

    def _gating_condition_refs(self, sym: Any) -> set[str]:
        """Signals read by the single top-level conditional gating a process
        body, peeling timing controls and begin/end blocks structurally. Empty
        when the top level is anything else — no single gating condition means
        no fact (never guess from source text)."""
        stmt = getattr(sym, "body", None)
        while stmt is not None:
            k = self._stmt_kind(stmt)
            if k == "Timed":
                stmt = getattr(stmt, "stmt", None)
            elif k == "Block":
                stmt = getattr(stmt, "body", None)
            elif k == "List":
                items = list(getattr(stmt, "list", None) or [])
                stmt = items[0] if len(items) == 1 else None
            else:
                break
        if stmt is None or self._stmt_kind(stmt) != "Conditional":
            return set()
        refs: set[str] = set()
        for c in getattr(stmt, "conditions", None) or []:
            refs |= self._value_refs(getattr(c, "expr", None))
        return refs

    def _collect_inferred_latches(self) -> set[tuple[Any, int]]:
        """Source locations slang's analysis pass flags as inferring a latch — i.e.
        an ``always_comb`` / ``always_latch`` that holds state on some path. slang
        only reports this for the *no-latch-contract* forms; a legacy level-sensitive
        ``always`` that infers a latch is legal Verilog and is **not** flagged, so it
        stays ``comb`` (we do not second-guess the model with our own heuristic).
        Best-effort: never block elaboration if the analysis API misbehaves."""
        locs: set[tuple[Any, int]] = set()
        try:
            # The analysis pass requires a fully-elaborated compilation.
            self.comp.getAllDiagnostics()
            am = AnalysisManager()
            am.analyze(self.comp)
            for d in am.getDiagnostics():
                if d.code == pyslang.Diags.InferredLatch:
                    loc = d.location
                    locs.add((loc.buffer, loc.offset))
        except Exception:
            pass
        return locs

    def _infers_latch(self, sym: Any) -> bool:
        """True if `sym`'s source range contains a slang `InferredLatch` location."""
        if not self._inferred_latch_locs:
            return False
        try:
            sr = sym.syntax.sourceRange
            start, end = sr.start, sr.end
            return any(
                buf == start.buffer and start.offset <= off <= end.offset
                for (buf, off) in self._inferred_latch_locs
            )
        except Exception:
            return False

    @staticmethod
    def _memory_depth(sym: Any) -> Optional[int]:
        """Word count of a memory array (`logic [W-1:0] ram [0:N-1]` -> N), or
        None if `sym` is not an unpacked array. Structural, from slang's type
        (`type.isUnpackedArray` + the unpacked `range.width`) — never parsed from
        the type string (#112)."""
        t = getattr(sym, "type", None)
        if t is None or not getattr(t, "isUnpackedArray", False):
            return None
        rng = getattr(t, "range", None)
        w = getattr(rng, "width", None) if rng is not None else None
        return int(w) if isinstance(w, int) else None

    @staticmethod
    def _is_initial(sym: Any) -> bool:
        return (
            _kind_name(sym) == "ProceduralBlock"
            and str(getattr(sym, "procedureKind", "")).split(".")[-1] == "Initial"
        )

    def _logic_role(self, sym: Any) -> Optional[str]:
        """Classify a process / continuous assign as a logic spine node:
        ``'ff'`` (edge-sensitive sequential), ``'comb'`` (combinational process —
        ``always_comb`` / ``always @*``), ``'latch'`` (``always_latch`` or an
        ``always_comb`` slang's analysis flags as inferring a latch), ``'assign'``
        (continuous ``assign``), or ``None`` (not logic — e.g. ``initial`` /
        ``final``). ``comb`` and ``assign`` are both combinational but kept distinct
        so the schematic can render a process as a box and an assign as a function
        node.
        """
        kname = _kind_name(sym)
        if kname == "ContinuousAssign":
            return "assign"
        if kname != "ProceduralBlock":
            return None
        pk = str(getattr(sym, "procedureKind", "")).split(".")[-1]
        if pk == "AlwaysFF":
            return "ff"
        if pk == "AlwaysLatch":
            return "latch"
        if pk == "AlwaysComb":
            # Combinational intent — but slang may have found it infers a latch
            # (incomplete assignment), which is the truth we render.
            return "latch" if self._infers_latch(sym) else "comb"
        if pk == "Always":
            # Legacy `always`: edge-sensitive ⇒ sequential, else combinational.
            # (A level-sensitive legacy `always` that infers a latch is legal Verilog
            # and is *not* flagged by slang, so it stays `comb` — only the explicit
            # `always_latch` and a latch-inferring `always_comb` become `latch`.)
            timing = getattr(getattr(sym, "body", None), "timing", None)
            return "ff" if Elaborator._has_edge(timing) else "comb"
        return None  # Initial / Final / other

    # role -> (NodeKind, node name / path tag). The tag also names the synthetic
    # path segment (`$ff12` / `$comb12` / `$assign12`).
    _LOGIC_KIND = {
        "ff": ("FF", "FF", "ff"),
        "comb": ("Comb", "comb", "comb"),
        "latch": ("Latch", "latch", "latch"),
        "assign": ("Assign", "assign", "assign"),
    }

    def _add_logic(self, sym: Any, parent: Optional[int], role: str) -> int:
        """Emit a process-level logic node — an inferred register (``ff``), a
        combinational process (``comb`` — ``always_comb`` / ``always @*``), a level
        latch (``latch`` — ``always_latch``), or a continuous assign (``assign``).
        Processes / continuous assigns are unnamed
        and have no hierarchical path, so synthesize one (``$ff{nid}`` etc.).
        ``def_range`` comes from ``sym.syntax`` (via ``_add``), giving source
        cross-probe for every block kind for free.
        """
        kind, name, tag = self._LOGIC_KIND[role]
        nid = self._add(sym, kind, parent)
        n = self.nodes[nid]
        n["name"] = name
        base = self.nodes[parent]["path"] if parent is not None else ""
        n["path"] = f"{base}.${tag}{nid}"
        n["symbol_key"] = n["path"]
        return nid

    def _value_refs(self, node: Any) -> set[str]:
        """Hierarchical paths of every value symbol referenced in an AST subtree."""
        out: set[str] = set()

        def cb(n: Any) -> None:
            k = _kind_name(n)
            if "NamedValue" in k or "HierarchicalValue" in k:
                p = self._value_sym_path(getattr(n, "symbol", None))
                if p:
                    out.add(p)

        try:
            node.visit(cb)
        except Exception:
            pass
        return out

    def _lvalue_bases(self, node: Any) -> set[str]:
        """Hierarchical paths of the symbols an assignment LHS actually stores
        to (#110). Selects peel to their base — ``ram[idx]`` targets ``ram``,
        the index is a read — member access to its underlying value (a struct
        field store targets the struct; an interface member like ``bus.rdata``
        arrives as a HierarchicalValue, not a MemberAccess), and concatenations
        descend per operand. Unrecognized shapes fall back to every value ref
        in the subtree, over-approximating ``assigned`` (the old behavior)
        rather than silently dropping outputs."""
        if node is None:
            return set()
        k = _kind_name(node)
        if "NamedValue" in k or "HierarchicalValue" in k:
            p = self._value_sym_path(getattr(node, "symbol", None))
            return {p} if p else set()
        if "ElementSelect" in k or "RangeSelect" in k or "MemberAccess" in k:
            return self._lvalue_bases(getattr(node, "value", None))
        if "Concatenation" in k and "Streaming" not in k:
            out: set[str] = set()
            for op in getattr(node, "operands", None) or []:
                out |= self._lvalue_bases(op)
            return out
        return self._value_refs(node)

    @staticmethod
    def _const_bit(expr: Any) -> Optional[str]:
        """Elaborated constant value of a select bound (`gi` -> `0`), else None.
        Only constant bounds yield a select; a variable index resolves to no bit."""
        try:
            c = expr.constant
        except Exception:
            return None
        if c is None or getattr(c, "bad", False):
            return None
        s = str(c)
        if not s or s == "None":
            return None
        # A computed bound (e.g. `AW+1`) prints as a sized constant (`32'd10`)
        # while a literal prints bare — normalize so select labels are uniform
        # (`[10:2]`, never `[32'd10:2]`).
        m = re.fullmatch(r"\d+'s?d(\d+)", s)
        return m.group(1) if m else s

    def _base_path(self, node: Any) -> Optional[str]:
        """Hierarchical path of the symbol an ElementSelect/RangeSelect indexes."""
        val = getattr(node, "value", None)
        if val is None:
            return None
        p = self._value_sym_path(getattr(val, "symbol", None))
        if p:
            return p
        getref = getattr(val, "getSymbolReference", None)
        if callable(getref):
            try:
                return self._value_sym_path(getref())
            except Exception:
                return None
        return None

    def _select_suffix(self, node: Any) -> Optional[str]:
        """Bit-select suffix for an ElementSelect/RangeSelect node using its
        *elaborated constant* bounds: `[0]` or `[7:4]`. None when not constant.

        The bounds of a range come from the type slang gives the selected part, not from
        `left` and `right`: in `[8 +: 8]` those are a base and a width. That type has the
        direction of the declaration too (#348)."""
        k = _kind_name(node)
        if "ElementSelect" in k:
            idx = self._const_bit(getattr(node, "selector", None))
            return f"[{idx}]" if idx is not None else None
        if "RangeSelect" in k:
            msb = self._const_bit(getattr(node, "left", None))
            lsb = self._const_bit(getattr(node, "right", None))
            if msb is not None and lsb is not None and node.type.hasFixedRange:
                bits = node.type.fixedRange
                return f"[{bits.left}:{bits.right}]"
        return None

    def _selects_in(self, node: Any) -> dict[str, str]:
        """Map base-signal path -> resolved bit-select for every constant index
        in an expression/statement subtree. A signal indexed two different ways
        in the same subtree is dropped (ambiguous -> bare label, no guess)."""
        sel: dict[str, str] = {}
        conflict: set[str] = set()

        def cb(n: Any) -> None:
            k = _kind_name(n)
            if "ElementSelect" in k or "RangeSelect" in k:
                base = self._base_path(n)
                suf = self._select_suffix(n)
                if base and suf:
                    if sel.get(base, suf) != suf:
                        conflict.add(base)
                    sel[base] = suf

        try:
            node.visit(cb)
        except Exception:
            pass
        for b in conflict:
            sel.pop(b, None)
        return sel

    def _mem_accesses(self, node: Any) -> list[tuple[int, set[str]]]:
        """Every memory-array access in a subtree: for each
        ElementSelect/RangeSelect whose base resolves to a ``Memory`` node, that
        memory's id paired with the value refs of its index expression (the
        address). Bounded to array indexing — not general operator walking (#112)."""
        out: list[tuple[int, set[str]]] = []

        def cb(n: Any) -> None:
            k = _kind_name(n)
            is_elem = "ElementSelect" in k
            is_range = "RangeSelect" in k
            if not (is_elem or is_range):
                return
            base = self._base_path(n)
            if not base:
                return
            mid = self._pick_node(base, ("Memory",))
            if mid is None or self.nodes[mid]["kind"] != "Memory":
                return
            if is_elem:
                addr = self._value_refs(getattr(n, "selector", None))
            else:
                addr = self._value_refs(getattr(n, "left", None)) | self._value_refs(
                    getattr(n, "right", None)
                )
            out.append((mid, addr))

        try:
            node.visit(cb)
        except Exception:
            pass
        return out

    def _memory_edges(
        self, root: Any, seen: set, port: Optional[tuple[int, str]] = None
    ) -> None:
        """Wire each memory accessed in ``root`` to its real addr/din/dout signals
        with typed pins (``mem_port``), so the MEMORY glyph connects to the actual
        scope signals (e.g. ``word_idx`` / ``wdata`` / ``rdata``) rather than the
        process. ``addr``/``din`` are memory inputs (``in``), ``dout`` a memory
        output (``out``). Write/read *enable* pins are deferred (#157) (#112).
        ``port`` is the instance port on the other side of a `_PortExpression`."""
        assigns: list[Any] = []

        def cb(n: Any) -> None:
            if _is_assignment(n):
                assigns.append(n)

        try:
            root.visit(cb)
        except Exception:
            pass

        def emit(mem_id: int, paths: set[str], direction: str, mem_port: str) -> None:
            for p in sorted(paths):
                nid = self._pick_node(p, ("Net", "Var", "Port"))
                # Only real scalar/bus signals — never another memory (no mem↔mem).
                if (
                    nid is not None
                    and nid != mem_id
                    and self.nodes[nid]["kind"] in ("Net", "Var", "Port")
                ):
                    seen.add((mem_id, nid, direction, None, mem_port, None))

        for a in assigns:
            left = getattr(a, "left", None)
            right = getattr(a, "right", None)
            # Write `ram[idx] <= rhs`: index -> addr, RHS -> din (both memory ins).
            for mem_id, addr in self._mem_accesses(left):
                emit(mem_id, addr, "in", "addr")
                emit(mem_id, self._value_refs(right), "in", "din")
            # Read `lhs <= ram[idx]`: index -> addr, LHS target -> dout (memory out).
            for mem_id, addr in self._mem_accesses(right):
                emit(mem_id, addr, "in", "addr")
                emit(mem_id, self._lvalue_bases(left), "out", "dout")
        if port is not None and port[1] == "in":
            for mem_id, addr in self._mem_accesses(root):
                emit(mem_id, addr, "in", "addr")
                seen.add((mem_id, port[0], "out", None, "dout", None))
        elif port is not None:
            for mem_id, _ in self._mem_accesses(getattr(root, "left", None)):
                seen.add((mem_id, port[0], "in", None, "din", None))

    def _logic_edges(self, logic_id: int, sym: Any, role: str, seen: set) -> None:
        """Wire a logic block: data (and, for an FF, clock) signals in, assigned
        signals out. ``data = reads − assigned − clock`` ⇒ a block never reads its
        own output, so `q <= q + 1` produces no self-loop at source."""
        # A continuous assign exposes its `.assignment` expression; procedural
        # blocks are visited directly (their body holds the statements).
        root = getattr(sym, "assignment", None) or sym
        clock: set[str] = set()
        if role == "ff":
            clock = self._value_refs(getattr(getattr(sym, "body", None), "timing", None))
        assigned: set[str] = set()
        # The right-hand side of each assignment — what the block *states*, kept
        # alongside what it assigns so a block stating only a literal can record
        # it (#298).
        stated: list[Any] = []

        def cb(n: Any) -> None:
            if _is_assignment(n):
                left = getattr(n, "left", None)
                if left is not None:
                    assigned.update(self._lvalue_bases(left))
                stated.append(getattr(n, "right", None))

        try:
            root.visit(cb)
        except Exception:
            pass
        # A net declaration initializer's target is not in the expression tree
        # (there is no Assignment node) — the adapter names it directly, and its
        # whole expression is the assigned value.
        target = getattr(sym, "target_path", None)
        if target is not None:
            assigned.add(target)
            stated.append(root)
        data = self._value_refs(root) - assigned - clock
        # Resolved bit-selects (e.g. `core_trap[gi]` -> `[0]`) for the signals
        # this block touches, so each wire is labelled with the bit it carries.
        selects = self._selects_in(root)

        def wire(paths: set, direction: str) -> list[int]:
            ids = []
            for p in sorted(paths):
                nid = self._pick_node(p, ("Net", "Var", "Port"))
                # Only wire real signals — drop genvars/params/enum constants, and
                # memories: those are wired to their addr/din/dout signals with
                # typed pins instead (#112, `_memory_edges`), not to the process.
                if (
                    nid is not None
                    and nid != logic_id
                    and self.nodes[nid]["kind"] in ("Net", "Var", "Port")
                ):
                    seen.add((logic_id, nid, direction, selects.get(p), None, None))
                    ids.append(nid)
            return ids

        port = getattr(sym, "port", None)
        clk_ids = wire(clock, "in")
        wire(data, "in")
        wire(assigned, "inout" if port is not None and port[1] == "inout" else "out")
        if port is not None:
            far = {"in": "out", "out": "in"}.get(port[1], "inout")
            seen.add((logic_id, port[0], far, None, None, None))
        # A block that states a literal rather than computing one records that
        # literal, so the schematic can label the net it drives `pcpi_mul_wr =
        # 1'b0` (#298) instead of leaving a tied net indistinguishable from a
        # live one. Both guards are the claim itself: exactly one assignment
        # (several would be several values, and the net-level statement no
        # longer has a single subject) and no data reads (a block that reads a
        # signal computes a value rather than stating one). Sequential roles are
        # excluded — an FF's output is its *state*, not its RHS.
        if role in ("assign", "comb") and not data and len(stated) == 1:
            rhs = stated[0]
            tie = self._const_input(rhs) if rhs is not None else None
            if tie is not None:
                self.nodes[logic_id]["const"] = tie[1]
        # Wire any memory this block accesses to its real addr/din/dout signals
        # (word_idx / wdata / rdata), with typed pins — replaces the plain
        # process↔memory edge (#112). Read/write *enable* pins stay deferred (#157).
        self._memory_edges(root, seen, port)
        # Tell the renderer which pin is the clock (draws the FF clock notch).
        # With several timing signals (async reset) the reset is the event whose
        # signal the body *also reads* (#59) — a structural fact, never a name
        # guess. When that rule disambiguates, `type` names the true clock and
        # `reset` the async-reset's canonical path; otherwise fall back to the
        # first wired timing signal and emit no reset.
        if clk_ids:
            clock_name = self.nodes[clk_ids[0]]["name"]
            if len(clk_ids) > 1:
                body_reads = self._value_refs(
                    getattr(getattr(sym, "body", None), "stmt", None)
                )
                clocks = [i for i in clk_ids if self.nodes[i]["path"] not in body_reads]
                resets = [i for i in clk_ids if self.nodes[i]["path"] in body_reads]
                if len(clocks) == 1:
                    clock_name = self.nodes[clocks[0]]["name"]
                    if len(resets) == 1:
                        self.nodes[logic_id]["reset"] = self.nodes[resets[0]]["path"]
            self.nodes[logic_id]["type"] = clock_name
        # A latch's gate: the sole signal read by the body's top-level
        # conditional and not assigned by the block (#59). Anything else —
        # compound gate, no top-level conditional — emits nothing (no guess).
        if role == "latch":
            gate = self._gating_condition_refs(sym) - assigned
            if len(gate) == 1:
                eid = self._pick_node(next(iter(gate)), ("Net", "Var", "Port"))
                if eid is not None and self.nodes[eid]["kind"] in ("Net", "Var", "Port"):
                    self.nodes[logic_id]["enable"] = self.nodes[eid]["path"]

    # -- gate-level projection (#157, ADR 0005) ------------------------------
    # slang operator name -> primitive NodeKind. Operators that share a glyph and
    # meaning fold together (all comparisons -> Cmp, all shifts -> Shift); the
    # exact operator is preserved on the node's `op` field for the label. Div/Mod/
    # Power render as a labelled Mul-family box (ADR 0005 out-of-scope note).
    _BINOP_KIND = {
        "BinaryAnd": "And", "LogicalAnd": "And",
        "BinaryOr": "Or", "LogicalOr": "Or",
        "BinaryXor": "Xor",
        "BinaryXnor": "Xnor",
        "Add": "Add",
        "Subtract": "Sub",
        "Multiply": "Mul", "Divide": "Mul", "Mod": "Mul", "Power": "Mul",
        "Equality": "Cmp", "Inequality": "Cmp",
        "CaseEquality": "Cmp", "CaseInequality": "Cmp",
        "WildcardEquality": "Cmp", "WildcardInequality": "Cmp",
        "LessThan": "Cmp", "GreaterThan": "Cmp",
        "LessThanEqual": "Cmp", "GreaterThanEqual": "Cmp",
        "LogicalShiftLeft": "Shift", "LogicalShiftRight": "Shift",
        "ArithmeticShiftLeft": "Shift", "ArithmeticShiftRight": "Shift",
    }
    # Associative logic operators whose same-op chain collapses to one N-input gate
    # (`a & b & c` -> one 3-input And). Datapath/compare/shift ops stay binary.
    _ASSOC = {"And", "Or", "Xor", "Xnor"}
    # Reduction unary operators fold into the matching gate kind — a reduction-AND
    # *is* an And gate with one wide input; the negated reductions (`~&`, `~|`,
    # `~^`) carry the output bubble (ADR 0005 §2).
    _REDUCE = {
        "BitwiseAnd": "And", "BitwiseOr": "Or", "BitwiseXor": "Xor",
        "BitwiseNand": "Nand", "BitwiseNor": "Nor", "BitwiseXnor": "Xnor",
    }
    # A `~`/`!` directly wrapping an associative gate chain folds the bubble onto
    # the gate (`~(a & b)` -> one Nand), instead of a redundant inverter on a gate.
    _FOLD = {"And": "Nand", "Or": "Nor", "Xor": "Xnor"}

    def _add_gate(
        self, kind: str, expr: Any, parent: int, op: Optional[str] = None
    ) -> int:
        """Emit a synthesized gate/mux primitive node as a flat child of the logic
        block `parent`. Its path extends `_add_logic`'s scheme with a per-kind
        synthetic segment (`…$and{nid}` / `…$mux{nid}`); `def_range` is the
        sub-expression's own span (`_range_from_expr`)."""
        nid = len(self.nodes)
        base = self.nodes[parent]["path"]
        tag = kind.lower()
        path = f"{base}.${tag}{nid}"
        node: dict[str, Any] = {
            "id": nid,
            "kind": kind,
            "name": tag,
            "path": path,
            "parent": parent,
            "children": [],
            "symbol_key": path,
            "def_range": self._range_from_expr(expr),
            "inst_range": None,
            "type": None,
            "dir": None,
            "const": None,
            "modport": None,
            "drivers": [],
            "loads": [],
        }
        # The exact operator (`Equality`, `LessThan`, `Divide`, `LogicalShiftLeft`,
        # …) so the frontend can label a Cmp/Shift/Mul box, which the coarse kind
        # alone cannot disambiguate.
        if op is not None:
            node["op"] = op
        self.nodes.append(node)
        self.nodes[parent]["children"].append(nid)
        return nid

    def _leaf_signal(self, expr: Any) -> Optional[str]:
        """Canonical path if `expr` reads a single signal (a name, or a
        bit/part/member select of one) — a gate input wired straight to that
        signal. None for a compound expression (which decomposes further).

        The bit-select is peeled to the base signal and *not* carried onto the
        gate input edge (the 6-tuple's `select` slot stays None in `_wire_input`),
        unlike `_logic_edges`' process-level wiring. A gate reading `a[3:0]` thus
        renders wired to whole `a` — a known fidelity simplification of the opt-in
        gate view, deferred to a follow-up slice."""
        if expr is None:
            return None
        k = _kind_name(expr)
        if "NamedValue" in k or "HierarchicalValue" in k:
            return self._value_sym_path(getattr(expr, "symbol", None))
        if "ElementSelect" in k or "RangeSelect" in k or "MemberAccess" in k:
            return self._leaf_signal(getattr(expr, "value", None))
        return None

    @staticmethod
    def _flatten_assoc(expr: Any, op: str) -> list[Any]:
        """Operands of a same-operator associative chain: `a & b & c` (parsed as
        `(a & b) & c`) -> [a, b, c]."""
        out: list[Any] = []

        def rec(e: Any) -> None:
            if e is not None and "BinaryOp" in _kind_name(e) and _op_name(e) == op:
                rec(getattr(e, "left", None))
                rec(getattr(e, "right", None))
            else:
                out.append(e)

        rec(expr)
        return out

    def _emit_expr(
        self, expr: Any, logic_id: int, seen: set
    ) -> Optional[tuple[str, Any]]:
        """Decompose `expr` into gate/mux nodes (children of `logic_id`), returning
        the endpoint that carries its result: ``("sig", path)`` for a bare signal,
        ``("node", nid)`` for a synthesized primitive, or None (constant / not
        decomposable) — no wire."""
        if expr is None:
            return None
        k = _kind_name(expr)
        # Implicit width/sign conversions slang inserts are transparent to the view.
        if "Conversion" in k or "Cast" in k:
            return self._emit_expr(getattr(expr, "operand", None), logic_id, seen)
        if "LValueReference" in k:  # the target of `y += b`, read back
            return self._env.get(None)
        sig = self._leaf_signal(expr)
        if sig is not None:
            read = (sig, self._select_text(expr))
            if read in self._env:
                return self._env[read]
            # A named leaf referencing a parameter (#199): keep its node/path for
            # cross-probe but carry the parameter's resolved value too.
            pv = self._param_value(expr)
            if pv is not None:
                # An enum member has no node of its own to wire to (#329).
                if "EnumValue" in _kind_name(expr.symbol):
                    return ("const", pv, expr)
                return ("param", sig, pv)
            return ("sig", sig)
        if "ConditionalOp" in k:
            return self._emit_mux(expr, logic_id, seen)
        if "BinaryOp" in k:
            op = _op_name(expr)
            kind = self._BINOP_KIND.get(op)
            if kind is None:
                return self._const_input(expr)
            if kind in self._ASSOC:
                operands = self._flatten_assoc(expr, op)
            else:
                operands = [getattr(expr, "left", None), getattr(expr, "right", None)]
            return self._emit_gate(kind, expr, operands, logic_id, seen, op)
        if "UnaryOp" in k:
            op = _op_name(expr)
            operand = getattr(expr, "operand", None)
            if op in ("BitwiseNot", "LogicalNot"):
                fold = self._fold_not(operand)
                if fold is not None:
                    folded_kind, inner_op = fold
                    operands = self._flatten_assoc(operand, inner_op)
                    return self._emit_gate(folded_kind, expr, operands, logic_id, seen, op)
                return self._emit_gate("Not", expr, [operand], logic_id, seen, op)
            red = self._REDUCE.get(op)
            if red is not None:
                return self._emit_gate(red, expr, [operand], logic_id, seen, op)
            if op == "Plus":
                # Unary `+` is identity -> a buffer (bare triangle, ADR 0005 §2).
                return self._emit_gate("Buf", expr, [operand], logic_id, seen, op)
            # Unary `-` (Minus) has no distinct taxonomy glyph and stays
            # process-level (no gate), like Div/Mod's datapath deferral — unless
            # it folds to a constant, in which case surface the value (#199).
            return self._const_input(expr)
        # A bit concatenation / replication (#199) becomes a `Concat` primitive box
        # gathering its elements, so a mux data branch like `{x[31:2], 2'b00}` renders
        # with its input instead of vanishing.
        if "Concatenation" in k:
            operands = list(getattr(expr, "operands", None) or [])
            if operands:
                return self._emit_gate("Concat", expr, operands, logic_id, seen)
        if "Replication" in k:
            inner = getattr(expr, "concat", None)
            if inner is not None:
                return self._emit_gate("Concat", expr, [inner], logic_id, seen)
        return self._const_input(expr)

    def _fold_not(self, operand: Any) -> Optional[tuple[str, str]]:
        """If `operand` is an associative gate chain, the (folded kind, inner op)
        so `~(a & b)` becomes one Nand — else None (a plain inverter)."""
        if operand is None or "BinaryOp" not in _kind_name(operand):
            return None
        inner_op = _op_name(operand)
        folded = self._FOLD.get(self._BINOP_KIND.get(inner_op, ""))
        return (folded, inner_op) if folded is not None else None

    def _emit_gate(
        self,
        kind: str,
        expr: Any,
        operand_exprs: list[Any],
        logic_id: int,
        seen: set,
        op: Optional[str] = None,
    ) -> tuple[str, int]:
        nid = self._add_gate(kind, expr, logic_id, op)
        for oe in operand_exprs:
            self._wire_input(nid, self._emit_expr(oe, logic_id, seen), seen)
        return ("node", nid)

    def _emit_mux(self, expr: Any, logic_id: int, seen: set) -> tuple[str, int]:
        """A `?:` conditional -> a Mux: select on the south wall (`mux_port` sel),
        the true branch as D1 and the false branch as D0 (both west). Each input
        expression decomposes recursively."""
        nid = self._add_gate("Mux", expr, logic_id, "Conditional")
        conds = getattr(expr, "conditions", None) or []
        # A plain `sel ? a : b` has one condition. A pattern/`&&&`-joined ternary
        # (`c1 &&& c2 ? a : b`) is rare in RTL; we take the first condition as the
        # select and leave the rest process-level rather than guess a gate for them.
        sel = getattr(conds[0], "expr", None) if conds else None
        self._wire_input(nid, self._emit_expr(sel, logic_id, seen), seen, "sel")
        self._wire_input(
            nid, self._emit_expr(getattr(expr, "left", None), logic_id, seen), seen, "d1"
        )
        self._wire_input(
            nid, self._emit_expr(getattr(expr, "right", None), logic_id, seen), seen, "d0"
        )
        return ("node", nid)

    def _const_input(self, expr: Any) -> Optional[tuple[str, Any, Any]]:
        """A hard-coded literal operand (`8'hFF`, `'x`, #199) → a ``("const", lit,
        expr)`` tie, or None if the sub-expression isn't a bare literal/constant."""
        lit = self._const_str(expr)
        if lit is None:
            lit = self._literal_value(expr)
        return ("const", lit, expr) if lit is not None else None

    def _literal_value(self, expr: Any) -> Optional[str]:
        """The value of a bare integer literal (#199). slang leaves `.constant`
        unset for a literal in a non-constant context (e.g. an `'x` don't-care
        branch of a mux), but the `SVInt` is always on `.value` — so a `sel ? a :
        'x` else-branch still ties instead of vanishing."""
        k = _kind_name(expr)
        if "IntegerLiteral" not in k:  # covers Unbased/UnsizedIntegerLiteral too
            return None
        v = getattr(expr, "value", None)
        s = str(v) if v is not None else ""
        return s if s and s != "None" else None

    def _param_value(self, expr: Any) -> Optional[str]:
        """The resolved value of a parameter (#199) or enum member (#329) reference,
        else None. Such a `NamedValue` carries no `.constant`, but its symbol holds
        the elaborated `.value` (e.g. `8'd170`)."""
        sym = getattr(expr, "symbol", None)
        if sym is None or not any(
            k in _kind_name(sym) for k in ("Parameter", "EnumValue")
        ):
            return None
        val = getattr(sym, "value", None)
        s = str(val) if val is not None else ""
        return s if s and s != "None" else None

    def _add_const(self, lit: str, gate_id: int, expr: Any) -> int:
        """A synthetic `Const` node carrying a literal operand's value (#199), a flat
        child of the gate's logic block. The schematic turns it into a tie value on
        the gate input, rendered like an instance-port constant tie."""
        nid = len(self.nodes)
        parent = self.nodes[gate_id]["parent"]
        base = self.nodes[parent]["path"]
        path = f"{base}.$const{nid}"
        self.nodes.append(
            {
                "id": nid,
                "kind": "Const",
                "name": "const",
                "path": path,
                "parent": parent,
                "children": [],
                "symbol_key": path,
                "def_range": self._range_from_expr(expr),
                "inst_range": None,
                "type": None,
                "dir": None,
                "const": lit,
                "modport": None,
                "drivers": [],
                "loads": [],
            }
        )
        self.nodes[parent]["children"].append(nid)
        return nid

    def _wire_input(
        self,
        gate_id: int,
        endpoint: Optional[tuple[str, Any]],
        seen: set,
        mux_port: Optional[str] = None,
    ) -> None:
        """Wire a resolved endpoint into `gate_id` as an input. A ``("node", nid)``
        is another primitive (gate-to-gate); a ``("sig", path)`` resolves to the real
        scalar/bus signal it reads; ``("const", lit, expr)`` synthesizes a literal
        tie node; ``("param", path, lit)`` wires to a parameter's node and stamps its
        resolved value (#199)."""
        if endpoint is None:
            return
        tag = endpoint[0]
        if tag == "node":
            seen.add((gate_id, endpoint[1], "in", None, None, mux_port))
            return
        if tag == "const":
            cid = self._add_const(endpoint[1], gate_id, endpoint[2])
            seen.add((gate_id, cid, "in", None, None, mux_port))
            return
        if tag == "param":
            _, path, lit = endpoint
            sid = self._pick_node(path, ("Param", "Net", "Var", "Port"))
            if sid is not None and sid != gate_id:
                if self.nodes[sid]["kind"] == "Param":
                    self.nodes[sid]["const"] = lit
                seen.add((gate_id, sid, "in", None, None, mux_port))
            return
        val = endpoint[1]
        # `Memory` is accepted alongside scalar signals (#206): a gate/mux operand that
        # reads an array element (`cpuregs[decoded_rs1]`) resolves via `_leaf_signal` to
        # the whole array node, so the input wires to the memory — the index being the
        # same fidelity simplification as a peeled bit-select. Without it the branch was
        # dropped, leaving those muxes one input short.
        sid = self._pick_node(val, ("Net", "Var", "Port", "Memory"))
        if (
            sid is not None
            and sid != gate_id
            and self.nodes[sid]["kind"] in ("Net", "Var", "Port", "Memory")
        ):
            seen.add((gate_id, sid, "in", None, None, mux_port))

    def _block_assignments(self, sym: Any) -> list[tuple[Any, Any, Any]]:
        """Every ``(node, lhs, rhs)`` this block drives, for gate decomposition.
        `node` is the pyslang Assignment expression (``None`` for a net-declaration
        initializer, #110), used to exclude assignments the statement pre-pass already
        lowered (see `_lower_stmts`); `lhs` is an l-value expression, or ``("path",
        str)`` for the net-init target and ``("node", id)`` for an instance port (which
        are not in the expression tree)."""
        tp = getattr(sym, "target_path", None)
        if tp is not None:
            return [(None, ("path", tp), getattr(sym, "assignment", None))]
        port = getattr(sym, "port", None)
        if port is not None and port[1] == "in":
            return [(None, ("node", port[0]), sym.assignment)]
        root = getattr(sym, "assignment", None) or sym
        out: list[tuple[Any, Any, Any]] = []

        def cb(n: Any) -> None:
            if _is_assignment(n):
                out.append((n, getattr(n, "left", None), getattr(n, "right", None)))

        try:
            root.visit(cb)
        except Exception:
            pass
        return out

    def _gate_block(self, logic_id: int, sym: Any, role: str, seen: set) -> None:
        """Decompose one logic block's driven expressions into a gate/mux network
        feeding the block's assigned signals. Runs *in addition* to `_logic_edges`;
        the root primitive of each RHS wires out to that assignment's l-value.

        A `case`/`casez`/`casex` (#207) or `if`/`else` (#215) statement is first
        lowered structurally into a mux chain (`_lower_stmts`); the branch
        assignments it deals with are then skipped by the flat pass below so they are
        not double-wired."""
        self._emitted, self._replaced = {}, set()
        body = getattr(sym, "body", None)
        if body is not None:
            self._eval = EvalContext(sym)
            first, children = len(self.nodes), len(self.nodes[logic_id]["children"])
            wires: set = set()
            self._last_write = self._scan_last_writes(body)
            try:
                self._lower_stmts(body, logic_id, wires)
                seen |= wires
            except RecursionError:
                # Nested too deeply: leave the whole block to the flat pass.
                del self.nodes[first:], self.nodes[logic_id]["children"][children:]
                self._emitted, self._replaced = {}, set()
        for node, lhs, rhs in self._block_assignments(sym):
            key = self._assign_key(node)
            if key is not None and (key in self._emitted or key in self._replaced):
                continue
            out = self._emit_expr(rhs, logic_id, seen)
            if out is None or out[0] != "node":
                # A bare signal / constant RHS (`assign y = x;`) has no gate — the
                # direct wire is already carried by the process-level edges.
                continue
            self._wire_out(out[1], lhs, seen)

    def _wire_out(self, root_id: int, lhs: Any, seen: set) -> None:
        """Wire a root primitive `root_id` out to the l-value `lhs` (an expression,
        ``("path", str)`` for a net-init target, or ``("node", id)`` for an instance
        port, whose path would lead to the net inside the instance)."""
        if isinstance(lhs, tuple) and lhs and lhs[0] == "node":
            seen.add((root_id, lhs[1], "out", None, None, None))
            return
        if isinstance(lhs, tuple) and lhs and lhs[0] == "path":
            targets = {lhs[1]}
        elif lhs is not None:
            targets = self._lvalue_bases(lhs)
        else:
            targets = set()
        for lp in sorted(targets):
            sid = self._pick_node(lp, ("Net", "Var", "Port"))
            if (
                sid is not None
                and sid != root_id
                and self.nodes[sid]["kind"] in ("Net", "Var", "Port")
            ):
                seen.add((root_id, sid, "out", None, None, None))

    # -- statement -> mux-tree lowering (#207 `case`, #215 `if`/`else`) --------
    #
    # The flat `_block_assignments` visit throws away the enclosing statement
    # structure, so a branch like `alu_out = alu_add_sub;` arrives as a bare-signal
    # RHS and emits no gate — leaving the read signal's producer readerless, and an
    # `if (c) y = a; else y = b;` arrives as two independent writes to `y` with the
    # condition `c` dropped entirely. This pass walks the block's statements in
    # source order, tracks each l-value's most-recent value (the fall-through
    # default), and rewrites every `case` (#207) and every `if`/`else` (#215) into a
    # right-leaning Mux chain (ADR 0005 §1; reuses the existing `Mux` kind +
    # `mux_port` sel/d0/d1 roles, so no schema change).
    #
    # A signal's value is the writes that make it up, oldest first (`_Write`): one for a
    # whole signal, several when the block stores to it part by part. A signal with no
    # entry has not been written yet, so it holds its value.
    # The wire-out to the real signal happens once, at the end of `_lower_stmts`,
    # from each l-value's *final* value — so a `case` nested inside an `if` feeds
    # the outer Mux instead of driving the signal a second time.

    def _flatten_stmts(self, stmt: Any) -> list[Any]:
        """The statement sequence in source order, peeling the structural wrappers
        (`Timed` timing controls, `Block` begin/end, `List`) — mirrors the peeling in
        `_gating_condition_refs`. Does *not* descend into `if`/`case` branches; the
        lowering recurses into those itself (`_lower_branch`)."""
        out: list[Any] = []

        def rec(s: Any) -> None:
            if s is None:
                return
            k = self._stmt_kind(s)
            if k == "Timed":
                rec(getattr(s, "stmt", None))
            elif k == "Block":
                rec(getattr(s, "body", None))
            elif k == "List":
                for it in getattr(s, "list", None) or []:
                    rec(it)
            else:
                out.append(s)

        rec(stmt)
        return out

    def _assign_key(self, assign: Any) -> Optional[tuple]:
        """A stable identity for an assignment expression — its source-range byte
        offsets (plus the buffer: a macro expansion has its own) — so the statement
        pre-pass can tell the flat pass which assignments it already lowered. Keyed
        on source (not ``id()``): pyslang re-wraps a node on each traversal, so
        wrapper ``id()`` is unstable across the two passes (its reuse is even hash-seed
        dependent). The keys are only used within one block, so identical offsets across
        replicated scopes (e.g. `g_lane[0/1]`) never cross-contaminate."""
        if assign is None:
            return None
        try:
            sr = assign.sourceRange
            return (sr.start.buffer.id, sr.start.offset, sr.end.offset)
        except Exception:
            return None

    def _source_pos(self, sl: Any) -> tuple[int, int]:
        """A location as (buffer, offset), taking a macro's text to be at its use."""
        sl = self.sm.getFullyExpandedLoc(sl)
        return (sl.buffer.id, sl.offset)

    @staticmethod
    def _select_text(expr: Any) -> str:
        """The source of a select without its spacing."""
        return "".join(str(getattr(expr, "syntax", None)).split())

    def _part(self, expr: Any) -> _Part:
        """The part of its signal that a name or a select of one stands for."""
        k = _kind_name(expr)
        if "NamedValue" in k or "HierarchicalValue" in k:
            return _Part(WHOLE, WHOLE)
        if self._leaf_signal(expr) is None:
            return _Part(WHOLE, ())
        path = ValuePath(expr, self._eval)
        if path.lspBounds is None:
            return _Part(WHOLE, ())
        bits = (tuple(path.lspBounds),)
        if path.isFullyStatic:
            return _Part(bits, bits)
        # `y[i]` twice is the same bit if the block does not change `i`.
        index = self._index_refs(expr)
        if index & self._last_write.keys():
            return _Part(bits, ())
        # The paths tell an inner variable from an outer one of the same name.
        return _Part(bits, (), (self._select_text(expr), *sorted(index)))

    def _index_refs(self, expr: Any) -> set[str]:
        """The signals that decide which part a select picks."""
        out: set[str] = set()
        while (inner := getattr(expr, "value", None)) is not None:
            for index in ("selector", "left", "right"):
                if (e := getattr(expr, index, None)) is not None:
                    out |= self._value_refs(e)
            expr = inner
        return out

    def _lvalue_parts(self, lhs: Any) -> dict[str, _Part]:
        """Each signal an assignment LHS stores to, with the part it stores."""
        k = _kind_name(lhs)
        if "Concatenation" in k and "Streaming" not in k:
            out: dict[str, _Part] = {}
            for op in getattr(lhs, "operands", None) or []:
                for lp, part in self._lvalue_parts(op).items():
                    out[lp] = out[lp].join(part) if lp in out else part
            return out
        return {lp: self._part(lhs) for lp in sorted(self._lvalue_bases(lhs))}

    def _written(self, node: Any, sure: bool = True) -> list[_Store]:
        """Every store under `node`. `sure` says that `node` itself always runs."""
        out: list[_Store] = []

        def cb(n: Any) -> Any:
            if sure and _may_not_run(n):
                out.extend(self._written(n, False))
                return VisitAction.Skip
            if (target := _store_target(n)) is not None:
                blocking = not getattr(n, "isNonBlocking", False)
                out.append(_Store(n, target, blocking, sure and not _reads_target(n)))
            elif "Call" in _kind_name(n) and isinstance(n.subroutine, SubroutineSymbol):
                out.extend(_Store(n, *store, False) for store in self._stored_by_call(n))
            return VisitAction.Advance

        if node is not None:
            node.visit(cb)
        return out

    def _stored_by_call(self, call: Any) -> list[tuple[Any, bool]]:
        """What a call stores to other than its output arguments, which slang presents
        as assignments: its `ref` arguments and the signals its body names, or the body
        of another function or task it calls."""
        sub = call.subroutine
        if sub not in self._call_stores:
            subs, out = [sub], []

            def cb(n: Any) -> None:
                if (target := _store_target(n)) is not None:
                    out.append((target, not getattr(n, "isNonBlocking", False)))
                elif "Call" in _kind_name(n) and isinstance(n.subroutine, SubroutineSymbol):
                    if n.subroutine not in subs:
                        subs.append(n.subroutine)

            for s in subs:  # grows as calls turn up
                s.body.visit(cb)
            # Once each, and without the variables of the call itself: every statement
            # that makes the call goes through them.
            once = {
                (*sorted(self._lvalue_bases(t)), self._select_text(t), blocking): (t, blocking)
                for t, blocking in out
                if getattr(getattr(t, "symbol", None), "lifetime", None)
                != VariableLifetime.Automatic
            }
            self._call_stores[sub] = list(once.values())
        refs = [
            (arg, True)
            for arg, formal in zip(call.arguments, sub.arguments)
            if formal.direction == ArgumentDirection.Ref
            and not formal.flags & VariableFlags.Const
        ]
        return refs + self._call_stores[sub]

    def _scan_last_writes(self, body: Any) -> dict[str, tuple[int, int]]:
        """Where the last blocking write to each signal ends."""
        out: dict[str, tuple[int, int]] = {}
        for store in self._written(body):
            pos = self._source_pos(store.at.sourceRange.end)
            for lp in self._lvalue_bases(store.target):
                # A `default:` is visited last, wherever it stands, so compare positions.
                # Those in two files (an `include`) cannot be: there the later visit wins.
                old = out.get(lp)
                if store.blocking and (old is None or old[0] != pos[0] or old < pos):
                    out[lp] = pos
        return out

    def _leaf_reads(self, expr: Any) -> list[Any]:
        """The names and selects `_emit_expr` would wire up as single signals."""
        out: list[Any] = []

        def cb(n: Any) -> Any:
            if self._leaf_signal(n) is None:
                return VisitAction.Advance
            out.append(n)
            return VisitAction.Skip

        expr.visit(cb)
        return out

    def _capture_reads(
        self, exprs: list, logic_id: int, seen: set, values: dict, branches: bool = False
    ) -> dict:
        """The reads in `exprs` that must not come off the net. A net carries the
        block's last value, so a blocking read followed by another write to the same
        signal (`y = y ^ b`) takes the value as of this statement instead.
        Non-blocking writes land later, so reads of them do use the net. `branches`:
        `exprs` choose between statements, any of which may be the one that writes."""
        env: dict[Optional[tuple], Optional[tuple]] = {}
        for expr in exprs:
            for leaf in self._leaf_reads(expr):
                sig = self._leaf_signal(leaf)
                key = (sig, self._select_text(leaf))
                last = self._last_write.get(sig)
                if sig not in values or last is None or key in env:
                    continue
                pos = self._source_pos(leaf.sourceRange.start)
                # Across files, take the captured value: it is always right, only drawn
                # less directly than the net.
                if branches or pos[0] != last[0] or pos[1] <= last[1]:
                    ep = self._current(leaf, logic_id, seen, values)
                    if ep != ("sig", sig):
                        env[key] = ep
        return env

    def _current(
        self, leaf: Any, logic_id: int, seen: set, values: dict
    ) -> Optional[tuple]:
        """What `leaf` reads at this point of the block: the writes that reach its bits,
        and the net for bits the block has not written, which another block may drive."""
        sig = self._leaf_signal(leaf)
        read = self._part(leaf)
        left = read.may
        found: list[Optional[tuple]] = []
        for w in reversed(values.get(sig, ())):
            if _without(left, w.part.may) == left:
                continue
            found.append(self._resolve(w.value, logic_id, seen))
            same = read.select is not None and read.select == w.part.select
            left = () if same else _without(left, w.part.must)
            if not left:
                break
        if left:
            found.append(("sig", sig))
        return self._gather(found[::-1], leaf, logic_id, seen)

    def _gather(
        self, parts: list[Optional[tuple]], at: Any, logic_id: int, seen: set
    ) -> Optional[tuple]:
        """One endpoint for a value made of `parts`, the way a source concatenation is
        drawn. Which bits each one covers is dropped, like the select on any other gate
        input. A part that cannot be drawn leaves its input out."""
        if len(parts) < 2 or not any(parts):
            return parts[0] if parts else None
        nid = self._add_gate("Concat", at, logic_id)
        for ep in parts:
            self._wire_input(nid, ep, seen)
        return ("node", nid)

    def _emit_in(
        self, env: dict, expr: Any, logic_id: int, seen: set
    ) -> Optional[tuple]:
        """`_emit_expr` with the reads in `env` taking the values given there."""
        self._env = env
        try:
            return self._emit_expr(expr, logic_id, seen)
        finally:
            self._env = {}

    def _resolve(
        self, value: Optional[tuple], logic_id: int, seen: set
    ) -> Optional[tuple]:
        """Turn a written value into a wireable endpoint. An ``("assign", ...)`` is
        emitted now — only here, so an assignment the lowering never actually uses still
        reaches the flat pass — and once, however many readers it has. An
        already-emitted endpoint passes through."""
        if value is None or value[0] != "assign":
            return value
        _, node, env = value
        key = self._assign_key(node)
        if key not in self._emitted:
            if _is_assignment(node):
                ep = self._emit_in(env, node.right, logic_id, seen)
            else:  # `y++` is `y + 1`
                up = _op_name(node).endswith("increment")
                nid = self._add_gate(
                    "Add" if up else "Sub", node, logic_id, "Add" if up else "Subtract"
                )
                self._wire_input(nid, env[None], seen)
                self._wire_input(nid, ("const", "1", node), seen)
                ep = ("node", nid)
            self._emitted[key] = ep
        return self._emitted[key]

    def _resolve_writes(
        self, writes: Writes, logic_id: int, seen: set
    ) -> Optional[tuple]:
        """The endpoint of a signal's whole value; None if it is not written yet."""
        eps = [self._resolve(w.value, logic_id, seen) for w in writes]
        at = next(
            (w.value[1] for w in reversed(writes) if w.value and w.value[0] == "assign"), None
        )
        return self._gather(eps, at, logic_id, seen)

    def _needs_lowering(self, writes: Writes) -> bool:
        """Whether the flat pass would lose or misread this final value: it reads
        every signal off its net, and skips the assignments dealt with here."""
        for w in writes:
            if w.value is None:
                continue
            if w.value[0] == "node":
                return True
            if w.value[0] == "assign":
                key = self._assign_key(w.value[1])
                if w.value[2] or key in self._emitted or key in self._replaced:
                    return True
        return False

    def _lower_stmts(self, body: Any, logic_id: int, seen: set) -> None:
        """Lower `body`'s `case` (#207) and `if`/`else` (#215) statements into Mux
        trees, then wire each l-value's final lowered root out to its signal."""
        # A signal that only loops, calls and the like write is left to the flat pass.
        self._lowered = {lp for lp, plain in self._branch_writes([body]) if plain}
        # The expressions they write with, and the plain assignments, which one of them
        # can keep out of every Mux.
        self._unlowered: list[Any] = []
        # lhs path -> its writes so far, used as the next structure's fall-through
        # default (e.g. picorv32's `alu_out = 'bx;`).
        values: dict[str, Writes] = {}
        self._lower_seq(body, logic_id, seen, values)
        # Wire out once, from the final value — sorted for deterministic output.
        for lp in sorted(values):
            if self._needs_lowering(values[lp]):
                v = self._resolve_writes(values[lp], logic_id, seen)
                if v is not None and v[0] == "node":
                    self._wire_out(v[1], ("path", lp), seen)
        # Those have no say in a signal whose final value is known, other than as it.
        known = {lp for lp, ws in values.items() if all(w.value is not None for w in ws)}
        final = {
            self._assign_key(w.value[1])
            for ws in values.values()
            for w in ws
            if w.value and w.value[0] == "assign"
        }
        for expr in self._unlowered:
            if _is_assignment(expr) and self._lvalue_bases(expr.left) <= known:
                if (key := self._assign_key(expr)) not in final:
                    self._replaced.add(key)

    def _lower_seq(self, body: Any, logic_id: int, seen: set, values: dict) -> None:
        """Fold one statement sequence into `values` in source order: a plain
        assignment becomes that l-value's value, a `case`/`if` rewrites its l-values
        into Mux chains over whatever they held coming in."""
        for s in self._flatten_stmts(body):
            k = self._stmt_kind(s)
            for store in self._unlowered_writes(s):
                self._unlowered.append(store.at)
                for lp, part in self._lvalue_parts(store.target).items():
                    if not store.sure:
                        part = _Part(part.may, ())
                    self._store(values, lp, _Write(part, None))
            assign = self._plain_assign(s)
            if assign is not None:
                self._unlowered.append(assign)
                target = _store_target(assign)
                rhs = [assign.right] if _is_assignment(assign) else []
                env = self._capture_reads(rhs, logic_id, seen, values)
                if _reads_target(assign):
                    env[None] = self._current(target, logic_id, seen, values)
                for lp, part in self._lvalue_parts(target).items():
                    self._store(values, lp, _Write(part, ("assign", assign, env)))
            elif k == "Case":
                self._emit_case_stmt(s, logic_id, seen, values)
            elif k == "Conditional":
                self._emit_cond_stmt(s, logic_id, seen, values)

    def _store(self, values: dict, lp: str, new: _Write) -> None:
        """Add a write to `lp`'s value, in place of the ones it covers. Those are kept
        from the flat pass too, which would wire them out as further drivers."""
        if new.value is None and not new.part.must and new in values.get(lp, ()):
            return
        low, high = new.part.may[0][0], new.part.may[-1][1]
        kept = []
        for w in values.get(lp, ()):
            # Cheap test first: a table of part writes compares each with all others.
            if w.part.may[0][0] > high or w.part.may[-1][1] < low:
                kept.append(w)
                continue
            same = new.part.select is not None and new.part.select == w.part.select
            if same or not _without(w.part.may, new.part.must):
                if w.value is not None and w.value[0] == "assign":
                    self._replaced.add(self._assign_key(w.value[1]))
            else:
                kept.append(w)
        values[lp] = (*kept, new)

    def _plain_assign(self, stmt: Any) -> Optional[Any]:
        """The assignment, `++` or `--` a statement consists of, else None — also for
        `{a, b} += c`, whose old value is not a single signal's."""
        if self._stmt_kind(stmt) != "ExpressionStatement":
            return None
        target = _store_target(stmt.expr)
        if target is None or _reads_target(stmt.expr) and self._leaf_signal(target) is None:
            return None
        return stmt.expr

    def _unlowered_writes(self, stmt: Any) -> list[_Store]:
        """What a statement stores in ways this pass does not follow: in a loop, or on
        the side of an expression (`ok = parse(a, val)` with an output `val`)."""
        k = self._stmt_kind(stmt)
        if k == "Case":
            exprs = [stmt.expr, *(e for i in stmt.items for e in i.expressions)]
        elif k == "Conditional":  # an `else if` counts too: its condition may run
            exprs = [c for c, _ in self._cond_chain(stmt)[0]]
        elif (assign := self._plain_assign(stmt)) is not None:
            exprs = [assign.right] if _is_assignment(assign) else []
        else:
            exprs = [stmt]
        return [w for i, e in enumerate(exprs) for w in self._written(e, sure=i == 0)]

    # -- if/else -> mux tree (#215) -------------------------------------------

    def _cond_chain(self, stmt: Any) -> tuple[list[tuple[Any, Any]], Any]:
        """Flatten an `if` / `else if` cascade into ``([(cond, body), ...], else)``.
        slang nests an `else if` as the parent's `ifFalse`, so the chain is walked
        rather than recursed — giving the same priority-ordered branch list
        `_emit_case_stmt` builds, and a final `else` body (None if absent)."""
        branches: list[tuple[Any, Any]] = []
        s = stmt
        while s is not None and self._stmt_kind(s) == "Conditional":
            conds = getattr(s, "conditions", None) or []
            # A `&&&`-joined / pattern condition is rare in RTL; take the first as
            # the select rather than guess a gate for the rest (mirrors `_emit_mux`).
            cexpr = getattr(conds[0], "expr", None) if conds else None
            branches.append((cexpr, getattr(s, "ifTrue", None)))
            s = getattr(s, "ifFalse", None)
            # Generated code writes `else begin if … end`, which must not nest here.
            if len(inner := self._flatten_stmts(s)) == 1:
                s = inner[0]
        return branches, s

    def _branch_writes(self, bodies: list[Any]) -> Iterator[tuple[str, bool]]:
        """Every signal written anywhere under `bodies`, in source order, and whether
        the lowering follows that write. Descends through nested `if`/`case` so one
        pass over the construct knows all the signals it writes."""
        for body in bodies:
            for s in self._flatten_stmts(body):
                for store in self._unlowered_writes(s):
                    for lp in sorted(self._lvalue_bases(store.target)):
                        yield lp, False
                k = self._stmt_kind(s)
                if k == "Case":
                    yield from self._branch_writes([*(i.stmt for i in s.items), s.defaultCase])
                elif k == "Conditional":
                    branches, else_body = self._cond_chain(s)
                    yield from self._branch_writes([*(b for _, b in branches), else_body])
                elif (assign := self._plain_assign(s)) is not None:
                    for lp in sorted(self._lvalue_bases(_store_target(assign))):
                        yield lp, True

    def _assigned_lvalues(self, bodies: list[Any]) -> list[str]:
        """The signals under `bodies` that each get their own Mux chain, in first-seen
        order."""
        found = dict.fromkeys(lp for lp, _ in self._branch_writes(bodies))
        return [lp for lp in found if lp in self._lowered]

    def _lower_branch(
        self, body: Any, logic_id: int, seen: set, values: dict
    ) -> dict[str, Writes]:
        """What one branch body makes of the signals it writes. It starts from the
        incoming `values`, so a nested `if` with no `else` inherits the enclosing
        default. A signal it does *not* write is not in the result: its value is the
        incoming one (rather than the `else`'s). Recurses through nested `if`/`case` via
        `_lower_seq`, which is how a `case` inside an `if` — never reachable under #207's
        top-level-only pre-pass — gets lowered at all."""
        local = dict(values)
        if body is not None:
            self._lower_seq(body, logic_id, seen, local)
        return {lp: ws for lp, ws in local.items() if ws is not values.get(lp)}

    def _collapse(
        self, writes: Writes, logic_id: int, seen: set
    ) -> tuple[Optional[_Part], Optional[tuple]]:
        """A signal's writes as one: the part they cover together, and one endpoint. An
        unknown write leaves no endpoint, unless a Mux would lose its reader."""
        part = writes[0].part if writes else None
        for w in writes[1:]:
            part = part.join(w.part)
        if any(w.value is None for w in writes) and not any(
            w.value is not None and w.value[0] == "node" for w in writes
        ):
            return part, None
        return part, self._resolve_writes(writes, logic_id, seen)

    def _emit_branches(
        self,
        branches: list[tuple[Callable[[], Optional[tuple]], Any, Any]],
        else_body: Any,
        order: list[str],
        logic_id: int,
        seen: set,
        values: dict,
        exclusive: bool = False,
    ) -> None:
        """Fold ``(select, source expr, body)`` branches (priority order) into a
        right-leaning Mux chain per l-value in `order`: the branch's value is D1, the
        rest of the chain (next branch, then `else_body`'s value) D0. An absent
        `else_body` leaves every l-value at its incoming value, so a combinational
        `if` or `case` does not read as a latch in the view. `exclusive`: no two of the
        selects are ever true together."""
        # Gathered once and shared by every branch that does not overwrite it.
        for lp in order:
            if len(values.get(lp, ())) > 1:
                values[lp] = (_Write(*self._collapse(values[lp], logic_id, seen)),)
        else_vals = self._lower_branch(else_body, logic_id, seen, values)
        branch_vals = [self._lower_branch(b, logic_id, seen, values) for _, _, b in branches]
        sels: dict[int, Optional[tuple]] = {}
        for lp in order:
            prior = values.get(lp)
            rest = last = else_vals.get(lp, prior)
            for i in reversed(range(len(branches))):
                val = branch_vals[i].get(lp, prior)
                # No Mux where both ways leave the signal alone. In an exclusive chain
                # the way past this branch ends in the `else`, whatever is in between.
                # Without this a register decoder grows with the square of its size.
                if val is prior and (rest is prior or exclusive and last is prior):
                    continue
                select, at, _ = branches[i]
                if i not in sels:
                    sels[i] = select()
                nid = self._add_gate("Mux", at, logic_id, "Conditional")
                part, ep = self._collapse(val or (), logic_id, seen)
                rest_part, rest_ep = self._collapse(rest or (), logic_id, seen)
                self._wire_input(nid, sels[i], seen, "sel")
                self._wire_input(nid, ep, seen, "d1")
                self._wire_input(nid, rest_ep, seen, "d0")
                part = part.join(rest_part) if part and rest_part else part or rest_part
                rest = (_Write(part, ("node", nid)),)
            values[lp] = rest

    def _emit_cond_stmt(
        self, stmt: Any, logic_id: int, seen: set, values: dict
    ) -> None:
        """Lower one `if`/`else if`/`else`, the statement form of `_emit_mux`: each
        condition is the select of its branch's Muxes."""
        branches, else_body = self._cond_chain(stmt)
        order = self._assigned_lvalues([b for _, b in branches] + [else_body])
        if not order:
            return
        conds = [c for c, _ in branches if c is not None]
        env = self._capture_reads(conds, logic_id, seen, values)
        self._emit_branches(
            [(partial(self._emit_in, env, c, logic_id, seen), c, b) for c, b in branches],
            else_body, order, logic_id, seen, values,
        )

    # -- case -> mux tree (#207) -----------------------------------------------

    def _emit_case_stmt(
        self, case: Any, logic_id: int, seen: set, values: dict
    ) -> None:
        """Lower one `case` as the `if`/`else if` chain it stands for: each item's
        label match is a condition, `default:` the final `else` (#329)."""
        items = [
            (list(getattr(i, "expressions", None) or []), getattr(i, "stmt", None))
            for i in getattr(case, "items", None) or []
        ]
        default = getattr(case, "defaultCase", None)
        if not items:
            return self._lower_seq(default, logic_id, seen, values)
        order = self._assigned_lvalues([b for _, b in items] + [default])
        if not order:
            return
        case_expr = getattr(case, "expr", None)
        all_labels = [lbl for labels, _ in items for lbl in labels]
        env = self._capture_reads(
            [case_expr, *all_labels], logic_id, seen, values, branches=True
        )
        operand = self._emit_in(env, case_expr, logic_id, seen)
        case_true = self._is_case_true(case_expr)
        # The other forms take don't-care bits in their labels.
        plain = str(getattr(case, "condition", "")).endswith("Normal")
        op = "Equality" if plain else "WildcardEquality"
        self._emit_branches(
            [
                (
                    partial(
                        self._case_select, operand, op, case_true, labels, env, logic_id, seen
                    ),
                    labels[0],
                    body,
                )
                for labels, body in items
            ],
            default, order, logic_id, seen, values,
            exclusive=(
                self._all_differ(all_labels)
                if plain
                else self._never_overlap(all_labels, case.condition)
            ),
        )

    def _all_differ(self, labels: list) -> bool:
        """Whether `labels` are constants without two equal ones. slang has brought them
        to one type, so equal values print alike."""
        values = [lbl.eval(self._eval) for lbl in labels]
        return all(isinstance(v.value, pyslang.SVInt) for v in values) and len(
            {str(v) for v in values}
        ) == len(values)

    def _never_overlap(self, labels: list, condition: Any) -> bool:
        """Whether every two of these don't-care labels are constants that differ in a
        bit neither leaves open."""
        wild = "zZ?" if condition == CaseStatementCondition.WildcardJustZ else "xXzZ?"
        fixed: list[tuple[int, int]] = []  # the bits that count, and their values
        for lbl in labels:
            value = lbl.eval(self._eval).value
            if not isinstance(value, pyslang.SVInt):
                return False
            bits = [str(value[i]) for i in range(value.bitWidth)]
            if any(b not in "01" and b not in wild for b in bits):
                return False
            fixed.append(
                (
                    sum(1 << i for i, b in enumerate(bits) if b in "01"),
                    sum(1 << i for i, b in enumerate(bits) if b == "1"),
                )
            )
        return all((v ^ w) & m & n for (m, v), (n, w) in combinations(fixed, 2))

    def _case_select(
        self,
        operand: Optional[tuple],
        op: str,
        case_true: bool,
        labels: list,
        env: dict,
        logic_id: int,
        seen: set,
    ) -> Optional[tuple]:
        """The Mux select for one case item. `case (1'b1)` uses a one-bit label
        directly (the label *is* the boolean); otherwise the controlling expression's
        endpoint `operand` is compared to each label. A comma-list item
        (`2'b00, 2'b01:`) ORs its per-label conditions."""
        conds: list[tuple] = []
        for lbl in labels:
            if case_true and self._is_one_bit(lbl):
                ep = self._emit_in(env, lbl, logic_id, seen)
            elif "ValueRange" in _kind_name(lbl):
                ep = self._emit_range_match(operand, lbl, env, logic_id, seen)
            else:
                ep = self._emit_cmp(operand, op, lbl, lbl, env, logic_id, seen)
            # A match that cannot be drawn leaves the whole select out: an OR of
            # the others would claim the item needs one of them.
            if ep is None:
                return None
            conds.append(ep)
        if len(conds) == 1:
            return conds[0]
        nid = self._add_gate("Or", labels[0], logic_id, "BinaryOr")
        for c in conds:
            self._wire_input(nid, c, seen)
        return ("node", nid)

    def _emit_cmp(
        self,
        operand: Optional[tuple],
        op: str,
        label: Any,
        at: Any,
        env: dict,
        logic_id: int,
        seen: set,
    ) -> tuple:
        """A `Cmp` of the case operand against a label, spanning `at` in the source."""
        nid = self._add_gate("Cmp", at, logic_id, op)
        self._wire_input(nid, operand, seen)
        self._wire_input(nid, self._emit_in(env, label, logic_id, seen), seen)
        return ("node", nid)

    def _emit_range_match(
        self, operand: Optional[tuple], rng: Any, env: dict, logic_id: int, seen: set
    ) -> Optional[tuple]:
        """A `[lo:hi]` label of `case … inside`: a comparison per bound, ANDed. An
        open bound (`$`) needs none."""
        if not str(rng.syntax.op.kind).endswith("Colon"):
            return None  # `[a +/- b]`
        cmps = [
            self._emit_cmp(operand, op, bound, rng, env, logic_id, seen)
            for op, bound in (
                ("GreaterThanEqual", rng.left), ("LessThanEqual", rng.right)
            )
            if "Unbounded" not in _kind_name(self._peel_casts(bound))
        ]
        if len(cmps) < 2:
            return cmps[0] if cmps else None
        nid = self._add_gate("And", rng, logic_id, "LogicalAnd")
        for c in cmps:
            self._wire_input(nid, c, seen)
        return ("node", nid)

    @staticmethod
    def _peel_casts(expr: Any) -> Any:
        """`expr` without the width/sign conversions slang wraps around it."""
        while expr is not None and any(
            c in _kind_name(expr) for c in ("Conversion", "Cast")
        ):
            expr = getattr(expr, "operand", None)
        return expr

    def _is_one_bit(self, expr: Any) -> bool:
        return getattr(getattr(self._peel_casts(expr), "type", None), "bitWidth", 0) == 1

    def _is_case_true(self, expr: Any) -> bool:
        """True for the `case (1'b1)` one-hot idiom — controlling expr is the literal
        `1'b1`, so each item label is itself the branch predicate (no comparator)."""
        return self._literal_value(self._peel_casts(expr)) == "1'b1"

    def _members(self, sym: Any):
        body = getattr(sym, "body", None)
        if body is not None:
            return body
        if getattr(sym, "isScope", False):
            return sym
        return None

    def _walk(
        self,
        sym: Any,
        parent: Optional[int],
        block: Optional[tuple[str, str]] = None,
        block_no: int = 0,
    ) -> None:
        """Emit `sym` and everything below it.

        `block` is the enclosing procedural block when it is, or is inside, an unnamed
        one: its path as slang gives it, and its canonical path. `block_no` is the
        position of an unnamed block among those of its scope (0 for anything else).
        """
        kname = _kind_name(sym)
        kind = _KIND_MAP.get(kname)

        if block is not None or block_no:
            raw = getattr(sym, "hierarchicalPath", "") or ""
            path = block[1] + raw[len(block[0]) :] if block is not None else raw
            if block_no:
                path = f"{path}.${'else' if _in_assertion_else(sym) else 'blk'}{block_no}"
            if kname == "StatementBlock":
                block = (raw, path)
            else:
                self._unnamed_blocks.register(sym, raw, path)

        # A generate branch the elaboration discarded is not part of the design, so it
        # is not part of the model (#178). Every branch of an unnamed if-generate
        # shares one LRM-implicit name (`genblk1`), so emitting the dead ones put
        # several nodes on one canonical path — the tree drew a row per branch, and
        # `find`-by-path answered with whichever came first. Worse, a dead branch's
        # members are real symbols: `picorv32`'s `if (TWO_CYCLE_ALU)` branch emitted its
        # `always @(posedge clk)` as an `Ff` that double-drove `alu_add_sub` alongside
        # the live `always @*` — logic no simulator would ever run.
        #
        # `isUninstantiated` is the only sound test. Not `name == ""`: a generate-for's
        # iteration blocks (`g_lane[0]`) are unnamed and very much live. Returning,
        # rather than just skipping the node, is what drops the dead members with it —
        # descending would reparent them onto the enclosing scope.
        if kind == "GenBlock" and getattr(sym, "isUninstantiated", False):
            return

        # A process / continuous assign becomes a logic spine node: an inferred
        # register (`ff`) or a combinational block (`comb`). Its read/assigned (and
        # clock) wiring is recovered later in `_logic_edges`.
        role = self._logic_role(sym)
        if role is not None:
            logic_id = self._add_logic(sym, parent, role)
            self.logic_blocks.append((logic_id, sym, role))
            return

        # `initial` stays non-logic (ADR 0004); collect it for the $readmemh
        # INIT-marker pass, then keep descending as before (#112).
        if self._is_initial(sym):
            self.init_blocks.append(sym)

        # Skip the auto-generated internal variable backing a port (the Port node
        # already represents that signal), to avoid duplicate same-path nodes.
        if kind == "Var" and getattr(sym, "isCompilerGenerated", False):
            return

        # A variable with an unpacked dimension (`logic [W-1:0] ram [0:N-1]`) is a
        # memory array — retag so the drilled logic view draws a MEMORY glyph
        # instead of a wire. Process-granularity per ADR 0004: the box maps to the
        # array's own `def_range`, so cross-probe stays a lookup (#112).
        mem_depth: Optional[int] = None
        if kind == "Var":
            mem_depth = self._memory_depth(sym)
            if mem_depth is not None:
                kind = "Memory"

        if kname == "InterfacePort":
            iface = (sym.connection or [None])[0]
            self._add_interface_port(sym, parent, iface, sym.declaredRange or [])
            return

        my_id = parent
        if kind is not None:
            # An interface instance is a slang `Instance` whose definition is an
            # interface; retag it so the schematic can draw a signal bundle.
            if kind == "Instance" and _is_interface_instance(sym):
                kind = "Interface"
            my_id = self._add(sym, kind, parent)
            if kind == "Memory" and mem_depth is not None:
                self.nodes[my_id]["mem_depth"] = mem_depth
            # Both module and interface instances carry port connections (an
            # interface has its own ports, e.g. `.clk`), so collect both for edge
            # extraction. The slang symbol kind is `Instance` for each.
            if kname == "Instance":
                self.instances.append((my_id, sym))
            # `wire w = expr;` — a net declaration initializer is a continuous
            # assign the member walk otherwise misses (#110): emit an Assign
            # node so the cone through `w` stays traceable. A *variable*
            # initializer runs once at time zero (like `initial`) and stays
            # non-logic. Passing the net symbol anchors `def_range` at the
            # declaration for source cross-probe.
            if kind == "Net":
                init = getattr(sym, "initializer", None)
                if init is not None:
                    aid = self._add_logic(sym, parent, "assign")
                    self.logic_blocks.append(
                        (aid, _NetInitializer(init, self.nodes[my_id]["path"]), "assign")
                    )

        members = self._members(sym)
        if members is None:
            return
        # Only descend through scopes that can hold spine nodes.
        try:
            iterator = list(members)
        except TypeError:
            return
        blocks = 0
        for child in iterator:
            unnamed = _kind_name(child) == "StatementBlock" and not getattr(child, "name", "")
            blocks += unnamed
            self._walk(
                child, my_id if kind is not None else parent, block, blocks if unnamed else 0
            )

    # -- connectivity --------------------------------------------------------
    def _expr_refs(self, expr: Any) -> list[str]:
        """Canonical paths of the symbol(s) a port-connection expression refers to.

        Uses slang's blessed resolution — the expression's `symbol` and
        `getSymbolReference()` — which covers named/hierarchical values, member
        access (interface signals), and simple assignment/select connections.
        A compound expression (`{p, q}`, `~rst`) refers to no single symbol and yields
        nothing: `_add_port_expr` gives it a node of its own.
        """
        out: list[str] = []
        if expr is None:
            return out
        path = self._value_sym_path(getattr(expr, "symbol", None))
        if path:
            out.append(path)
        getref = getattr(expr, "getSymbolReference", None)
        if callable(getref):
            try:
                path = self._value_sym_path(getref())
            except Exception:
                path = None
            if path:
                out.append(path)
        return out

    def _add_port_expr(
        self, inst_id: int, inst: Any, port_id: int, direction: str, expr: Any
    ) -> None:
        """Emit the Assign node of an expression on an instance port (#330), beside the
        instance. `_edges` wires it like any other logic block."""
        nid = self._add_logic(inst, self.nodes[inst_id]["parent"], "assign")
        self.nodes[nid]["def_range"] = self._range_from_expr(expr)
        self.logic_blocks.append((nid, _PortExpression(expr, (port_id, direction)), "assign"))

    def _const_str(self, expr: Any) -> Optional[str]:
        """The literal value of a constant-tied connection (`.irq(32'd0)`), else
        None. Used to annotate inputs driven by a constant rather than a net."""
        try:
            c = expr.constant
        except Exception:
            return None
        if c is None or getattr(c, "bad", False):
            return None
        s = str(c)
        return s if s and s != "None" else None

    def _port_tie(self, expr: Any, scope: Any) -> Optional[str]:
        """The value of a constant expression on an instance port, else None. None too
        for an unpacked array or struct, whose value lists every element, and for a call
        to a user function, which may keep state between calls (#330)."""
        calls: list[Any] = []

        def cb(n: Any) -> None:
            if "Call" in _kind_name(n) and not n.isSystemCall:
                calls.append(n)

        expr.visit(cb)
        if calls or expr.type.isAggregate:
            return None
        lit = self._const_str(expr)
        if lit is None:
            # slang only folds literals by itself, not `P == 3` or an enum member.
            val = expr.eval(EvalContext(scope))
            lit = None if val.value is None else str(val)
        return lit

    def _pick_node(self, path: str, prefer: tuple[str, ...]) -> Optional[int]:
        """Resolve a path to a node id, preferring the given kinds in order.

        Modport pins share their member's path but are views, never the member
        itself — skip them whenever anything else exists at the path, so logic
        and connection endpoints land on the real signal regardless of the
        declaration order of consumer and interface instance."""
        ids = self._by_path.get(path)
        if not ids:
            return None
        real = [t for t in ids if t[0] not in self._modport_pin_ids] or ids
        for want in prefer:
            for nid, kind in real:
                if kind == want:
                    return nid
        return real[0][0]

    def _edges(self) -> list[dict[str, Any]]:
        # path -> [(id, kind)] for resolving connection endpoints.
        self._by_path: dict[str, list[tuple[int, str]]] = {}
        for n in self.nodes:
            self._by_path.setdefault(n["path"], []).append((n["id"], n["kind"]))

        dir_map = {"In": "in", "Out": "out", "InOut": "inout"}
        # Collect as a set keyed by (port, endpoint, dir, select, mem_port,
        # mux_port), then sort, so the output is canonical regardless of pyslang
        # container iteration order. `select` is the resolved bit-select (e.g.
        # `[0]`) or None for the whole signal; `mem_port` tags a memory-array pin
        # ("addr"/"din"/"dout", #112); `mux_port` tags a gate-level mux input
        # ("sel"/"d0"/"d1", #157). All but the first three are None on an ordinary
        # edge.
        seen_edges: set[
            tuple[int, int, str, Optional[str], Optional[str], Optional[str]]
        ] = set()
        for inst_id, sym in self.instances:
            conns = getattr(sym, "portConnections", None)
            if conns is None:
                continue
            for c in conns:
                port = getattr(c, "port", None)
                expr = getattr(c, "expression", None)
                # Interface ports are wired below, from `interface_ports`: the expression
                # of an array names no interface.
                if port is None or expr is None or _kind_name(port) == "InterfacePort":
                    continue
                port_path = getattr(port, "hierarchicalPath", None)
                port_id = self._pick_node(port_path, ("Port", "Var", "Net")) if port_path else None
                # A port without a node of its own: anchor the wire to the box.
                if port_id is None:
                    port_id = inst_id
                direction = dir_map.get(
                    str(getattr(port, "direction", "")).split(".")[-1], "inout"
                )
                selects = self._selects_in(expr)
                wired = False
                for rp in self._expr_refs(expr):
                    end_id = self._pick_node(rp, ("Net", "Var", "Port", "Instance"))
                    if end_id is not None and end_id != port_id:
                        wired = True
                        seen_edges.add(
                            (port_id, end_id, direction, selects.get(rp), None, None)
                        )
                if wired or expr.bad or self.nodes[port_id]["kind"] != "Port":
                    continue
                # Input tied to a constant (no net): record it on the port so the
                # schematic can show its driver (e.g. 32'd0).
                lit = self._port_tie(expr, sym)
                if lit is not None:
                    self.nodes[port_id]["const"] = lit
                else:
                    self._add_port_expr(inst_id, sym, port_id, direction, expr)

        for port_id, iface in self.interface_ports:
            end_id = self._pick_node(iface.hierarchicalPath, ("Interface",))
            if end_id is not None:
                seen_edges.add((port_id, end_id, "inout", None, None, None))

        # A modport member pin connects to its underlying bundle member — the
        # same shape as a module port connection, so the schematic can wire and
        # filter interface pins uniformly with instance pins.
        for pid, mpath, d in self.modport_pins:
            end_id = self._pick_node(mpath, ("Net", "Var", "Port"))
            if end_id is not None and end_id != pid:
                seen_edges.add((pid, end_id, d, None, None, None))

        for logic_id, logic_sym, role in self.logic_blocks:
            self._logic_edges(logic_id, logic_sym, role, seen_edges)

        # Optional gate-level projection (#157): after the process-level edges are
        # wired, decompose each block's expressions into gate/mux nodes + edges.
        # Additive — the process nodes/edges above are untouched, so the schematic
        # can render either projection over the same spine.
        if self.gate_level:
            for logic_id, logic_sym, role in self.logic_blocks:
                self._gate_block(logic_id, logic_sym, role, seen_edges)

        edges: list[dict[str, Any]] = []
        ordered = sorted(
            seen_edges,
            key=lambda t: (t[0], t[1], t[2], t[3] or "", t[4] or "", t[5] or ""),
        )
        for i, (p, e, d, s, mp, xp) in enumerate(ordered):
            edge: dict[str, Any] = {"id": i, "port": p, "endpoint": e, "dir": d}
            if s is not None:
                edge["select"] = s
            if mp is not None:
                edge["mem_port"] = mp
            if xp is not None:
                edge["mux_port"] = xp
            edges.append(edge)
        return edges

    def _apply_inits(self) -> None:
        """Attribute each `initial $readmemh/$readmemb(FILE, ram)` to its target
        memory as `init_source` metadata (the INIT marker). Runs after `_edges`
        so `_by_path` resolves the memory node. `initial` is never a logic node
        (ADR 0004) — this only annotates the array (#112)."""
        for ib in self.init_blocks:
            calls: list[Any] = []

            def collect(n: Any) -> None:
                if "Call" in _kind_name(n) and getattr(n, "isSystemCall", False):
                    if getattr(n, "subroutineName", "") in ("$readmemh", "$readmemb"):
                        calls.append(n)

            try:
                ib.visit(collect)
            except Exception:
                continue
            for call in calls:
                args = list(getattr(call, "arguments", None) or [])
                if len(args) < 2:
                    continue
                # slang models the memory (output) arg as an Assignment to it.
                mem_arg = args[1]
                left = getattr(mem_arg, "left", mem_arg)
                targets = self._lvalue_bases(left)
                # The source-file arg: a parameter/net name, else a string literal.
                src_sym = getattr(args[0], "symbol", None)
                source = getattr(src_sym, "name", None)
                if not source:
                    c = getattr(args[0], "constant", None)
                    source = str(c) if c is not None and not getattr(c, "bad", False) else "$readmem"
                for tp in targets:
                    nid = self._pick_node(tp, ("Memory", "Var"))
                    if nid is not None and self.nodes[nid]["kind"] == "Memory":
                        self.nodes[nid]["init_source"] = source

    # -- identifier occurrences (#225) ---------------------------------------
    def _enclosing_scope(self, nid: Optional[int]) -> Optional[str]:
        """Path of the nearest *ancestor* instance/interface of `nid` — the elaborated
        scope whose body physically contains this node's declaration. `None` at the
        top (a top instance's own name token is a module definition, not a member)."""
        cur = self.nodes[nid]["parent"] if nid is not None else None
        while cur is not None:
            node = self.nodes[cur]
            if node["kind"] in ("Instance", "Interface"):
                return node["path"]
            cur = node["parent"]
        return None

    @staticmethod
    def _name_ref_rel(sym_path: str, scope_path: Optional[str]) -> str:
        """A symbol path expressed *relative to* its enclosing elaborated scope.

        This is what makes one source span serve every instantiation of a module:
        `clk` inside `picorv32` is `clk` whether the reader is looking at
        `soc.g_lane[0].core` or `[1]`. A symbol that is not under the scope (a
        package parameter like `soc_pkg::XLEN`, a cross-hierarchy reference) is
        stored absolute with a leading `/` — a character SV paths never contain — so
        the consumer can tell the two apart without guessing.
        """
        if scope_path and sym_path.startswith(scope_path + "."):
            return sym_path[len(scope_path) + 1 :]
        return "/" + sym_path

    def _add_name_ref(self, start: Any, end: Any, pasted: bool, cls: str, rel: str) -> None:
        """Record one identifier occurrence, deduped by (file, offset). A name that
        only a macro's own text or token pasting gives is written nowhere in the files
        (the call is not that name), so it yields no record.

        The same span is reached once per elaborated instance of its module, so
        dedup keeps the record with the **shortest `rel`** — which is the one taken
        against the innermost enclosing instance, i.e. the correct scope. Equal
        `rel`s (the port/backing-net dual declaration) break by `_NAME_CLASS_RANK`.
        """
        try:
            start, end, written = self._file_span(start, end, pasted)
            if not written:
                return
            loc = self._loc(start)
            fid = self._file_id(self.sm.getFileName(start))
        except Exception:
            return
        span = end.offset - loc["offset"]
        if span <= 0:
            return
        key = (fid, loc["offset"])
        prev = self._name_ref_index.get(key)
        if prev is not None:
            better = (len(rel), _NAME_CLASS_RANK.get(cls, 99)) < (
                len(prev["rel"]),
                _NAME_CLASS_RANK.get(prev["class"], 99),
            )
            if not better:
                return
        self._name_ref_index[key] = {
            "file": fid,
            "line": loc["line"],
            "col": loc["col"],
            "offset": loc["offset"],
            "len": span,
            "class": cls,
            "rel": rel,
        }

    def _add_decl_ref(self, sl: Any, name: str, cls: str, rel: str) -> None:
        """Record the name token of a declaration at `sl`."""
        end = SourceLocation(sl.buffer, sl.offset + len(name))
        self._add_name_ref(sl, end, self._is_pasted(sl, name), cls, rel)

    def _scan_name_refs(self) -> None:
        """Collect every identifier occurrence the elaboration can classify (#225).

        Two sources, both authoritative:

        * **declarations** — each spine node's own name token (`sym.location` plus the
          name's length), classified by the node kind the walk already assigned;
        * **references** — every `NamedValue`/`HierarchicalValue` in an instance body,
          classified by the symbol slang resolved it to and spanned by the expression's
          own `sourceRange`. This is the span `_value_refs` computes and discards.

        An identifier the elaboration cannot classify simply yields no record: it stays
        default-colored, which is the point — no name guessing.
        """
        self._name_ref_index.clear()

        for nid, sym in self._decl_syms:
            node = self.nodes[nid]
            cls = _NAME_CLASS_BY_NODE_KIND.get(node["kind"])
            if cls is None or nid in self._modport_pin_ids:
                continue  # logic/gate nodes declare nothing; a modport pin is a view
            scope = self._enclosing_scope(nid)
            if node["kind"] in ("Instance", "Interface"):
                # The definition's own name token (`module picorv32`) — the same span
                # for every instantiation, so it dedups to one record. `rel` is empty:
                # the token names the scope itself, not a member of it.
                defn = getattr(getattr(sym, "body", None), "definition", None) or getattr(
                    sym, "interfaceDef", None
                )
                dname = getattr(defn, "name", None)
                if defn is not None and dname:
                    self._add_decl_ref(defn.location, dname, "module", "")
                if scope is None:
                    # A top instance has no instantiation site — its `location` *is* the
                    # definition name token just emitted.
                    continue
            name = getattr(sym, "name", "")  # a node's can have an array index
            loc = getattr(sym, "location", None)
            if name and loc is not None:
                self._add_decl_ref(loc, name, cls, self._name_ref_rel(node["path"], scope))

        for nid, sym in self.instances:
            scope = self.nodes[nid]["path"]
            body = getattr(sym, "body", None)
            if body is None:
                continue

            def cb(n: Any, _scope: str = scope) -> None:
                k = _kind_name(n)
                if "NamedValue" not in k and "HierarchicalValue" not in k:
                    return
                target = getattr(n, "symbol", None)
                cls = _NAME_CLASS_BY_SYM_KIND.get(_kind_name(target)) if target else None
                path = self._value_sym_path(target)
                if cls is None or not path:
                    return
                try:
                    sr = n.sourceRange
                except Exception:
                    return
                rel = self._name_ref_rel(path, _scope)
                self._add_name_ref(sr.start, sr.end, self._has_pasted_end(n.syntax), cls, rel)

            try:
                body.visit(cb)
            except Exception:
                continue

        self.name_ref_rows = [
            self._name_ref_index[k] for k in sorted(self._name_ref_index)
        ]

    def build(self) -> dict[str, Any]:
        root = self.comp.getRoot()
        # Slang's analysis pass flags `always_comb` blocks that infer a latch; used
        # by `_logic_role` to classify them `Latch` rather than `Comb`.
        self._inferred_latch_locs = self._collect_inferred_latches()
        for top in root.topInstances:
            self._walk(top, None)
        edges = self._edges()
        self._apply_inits()
        # HLS C↔RTL provenance (#159): opt-in, so the default output is byte-identical.
        # Runs after the walk so every RTL file is registered before it tags languages.
        if self.hls_map:
            self._scan_hls_provenance()
            self._register_declared_c_sources()
        # Identifier-occurrence spans (#225): opt-in, and runs after the walk so every
        # node (and its declaring symbol) exists to classify against.
        if self.name_refs:
            self._scan_name_refs()
        model: dict[str, Any] = {
            "schema_version": SCHEMA_VERSION,
            "design": root.topInstances[0].name if root.topInstances else "",
            "generator": {"tool": "pyslang", "version": pyslang.__version__},
            "files": self.files,
            "nodes": self.nodes,
            "edges": edges,
            "enums": {k: e for k, e in self.enums.items() if e is not None},
        }
        # Only emit source_map when the pass ran and found correspondences, so a
        # flag-off (or empty-result) run stays byte-identical to the pre-#159 output.
        if self.source_map:
            model["source_map"] = self.source_map
        # Same rule for name_refs (#225): absent unless the pass ran and found spans.
        if self.name_ref_rows:
            model["name_refs"] = self.name_ref_rows
        return model


def _resolve(base: str, path: str) -> str:
    return path if os.path.isabs(path) else os.path.normpath(os.path.join(base, path))


def preprocessor_options(defines: Optional[list[str]]) -> PreprocessorOptions:
    """slang options predefining each ``NAME[=VALUE]`` macro (no value means ``1``).

    slang keeps the *first* predefine of a name; simulators let the last one win.
    """
    opts = PreprocessorOptions()
    opts.predefines = list({d.partition("=")[0]: d for d in defines or []}.values())
    return opts


def parse_sources(
    files: list[str], include_dirs: Optional[list[str]], defines: Optional[list[str]]
) -> tuple[SyntaxTree, SourceManager]:
    """Parse `files` and what they include.

    slang takes a Latin-1 ``é`` for the start of a longer character and skips what
    follows, which can be the end of a comment or a string: the code after it is then
    lost. So files with such bytes are parsed again without them.
    """
    replaced: dict[str, str] = {}
    while True:
        # One SourceManager, so that `\`include` directives resolve against the
        # user-supplied include dirs (needed for real cores).
        sm = SourceManager()
        # pyslang's addUserDirectories takes one path per call, not a list.
        for inc in include_dirs or []:
            sm.addUserDirectories(inc)
        for path, text in replaced.items():
            sm.assignText(path, text)
        tree = SyntaxTree.fromFiles(files, sm, Bag([preprocessor_options(defines)]))
        invalid = [d.location for d in tree.diagnostics if d.code == Diags.InvalidUTF8Seq]
        paths = {str(sm.getFullPath(sm.getFullyOriginalLoc(loc).buffer)) for loc in invalid}
        paths -= replaced.keys()
        if not paths:
            return tree, sm
        for path in paths:
            with open(path, "rb") as fh:
                replaced[path] = _as_utf8(fh.read())


def split_defines(value: str) -> list[str]:
    """The ``NAME[=VALUE]`` entries of a ``+define+`` directive's ``+``-separated body."""
    return [d for d in value.split("+") if d]


# The pieces of a filelist token: an escaped quote or space, a quoted run, a plain
# character. A backslash escapes nothing else, so Windows paths survive; shlex can
# only treat every backslash as an escape, or none (which loses `+define+S=\"hi\"`).
# An apostrophe is normally part of a literal (`32'hFF`, `'1`), so it quotes only a
# whole token or a string value (`S='"hi"'`).
_FILELIST_PIECE = (
    r"""\\["' ]|"(?:\\"|[^"])*"|(?<!\S)'[^']*'(?!\S)|(?<==)'"[^']*"'(?=[+\s]|$)|[^\s"]"""
)
_FILELIST_TOKEN = re.compile(rf"\s*((?:{_FILELIST_PIECE})+)")
_ENV_REF = re.compile(r"\$(?:(\w+)|\{(\w+)\}|\((\w+)\))")


def _unquote(piece: re.Match[str]) -> str:
    text = piece.group()
    if len(text) == 1:
        return text
    if text[0] == "\\":
        return text[1]
    body = text[1:-1]
    return body.replace('\\"', '"') if text[0] == '"' else body


def _expand_env(text: str) -> str:
    """Expand ``$NAME`` / ``${NAME}`` / ``$(NAME)``; an unset one stays as written."""
    return _ENV_REF.sub(lambda m: os.environ.get(m[m.lastindex or 0], m[0]), text)


def _filelist_tokens(path: str) -> Iterator[tuple[int, str]]:
    """Yield ``(line number, token)``, unquoted and with environment variables expanded.

    ``//`` and ``#`` open a comment only where a token could start, so ``rtl//a.sv``
    is a path.
    """
    with open(path) as fh:
        for lineno, line in enumerate(fh, 1):
            pos = 0
            while m := _FILELIST_TOKEN.match(line, pos):
                if m[1].startswith(("//", "#")):
                    break
                yield lineno, _expand_env(re.sub(_FILELIST_PIECE, _unquote, m[1]))
                pos = m.end()
            else:
                if line[pos:].strip():
                    raise ValueError(f"{path}:{lineno}: unclosed quote")


def parse_filelist(
    path: str,
    files: list[str],
    include_dirs: list[str],
    seen: Optional[set[str]] = None,
    defines: Optional[list[str]] = None,
) -> None:
    """Parse an EDA-style filelist, appending sources, include dirs and defines.

    Supports the common subset: source paths, ``+incdir+DIR`` (``+``-separated),
    ``-I DIR`` / ``-IDIR``, ``+define+NAME[=VALUE]`` (``+``-separated),
    ``-D NAME[=VALUE]``, nested ``-f FILE`` / ``-F FILE``, ``//`` and ``#`` comments, quoted names
    and environment variables. Paths are resolved relative to the filelist's own
    directory (portable across invocation cwds). Every other directive is reported
    on stderr. Raises OSError for an unreadable filelist, ValueError for a malformed one.
    """
    seen = seen if seen is not None else set()
    defines = defines if defines is not None else []
    ap = os.path.abspath(path)
    if ap in seen:
        return
    seen.add(ap)
    base = os.path.dirname(ap)

    def warn(line: int, directive: str, what: str) -> None:
        # stderr only: stdout carries the model.
        print(f"warning: {ap}:{line}: '{directive}' {what}", file=sys.stderr)

    toks = _filelist_tokens(ap)
    for line, tok in toks:
        value = ""
        if tok in ("-f", "-F", "-I", "-D", "-y", "-v", "-timescale"):
            flag = tok
            _, value = next(toks, (line, ""))
            if not value:
                raise ValueError(f"{ap}:{line}: {flag} needs an argument")
        elif tok.startswith(("-I", "-D")):  # not -f: that would claim `-full64`
            flag, value = tok[:2], tok[2:]
        elif tok.startswith(("+incdir+", "+define+")):
            flag, value = tok[:8], tok[8:]
        else:
            flag = tok

        if flag in ("-f", "-F"):
            parse_filelist(_resolve(base, value), files, include_dirs, seen, defines)
        elif flag == "-I":
            include_dirs.append(_resolve(base, value))
        elif flag == "+incdir+":
            include_dirs.extend(_resolve(base, d) for d in value.split("+") if d)
        elif flag == "-D":
            defines.append(value)
        elif flag == "+define+":
            defines.extend(split_defines(value))
        elif flag == "-v":
            # Dropping the file would black-box every cell the design takes from it.
            warn(line, f"-v {value}", "is not supported; reading it as an ordinary source")
            files.append(_resolve(base, value))
        elif flag.startswith(("+", "-")):
            warn(line, f"{flag} {value}".rstrip(), "is not supported; ignored")
        else:
            files.append(_resolve(base, tok))


def collect_sources(args: argparse.Namespace) -> tuple[list[str], list[str], list[str]]:
    """The sources, include dirs and defines named by a command line and its filelists."""
    files = [f for f in args.files if not f.startswith("+define+")]
    include_dirs: list[str] = list(args.include)
    defines: list[str] = []
    seen: set[str] = set()
    for fl in args.filelist:
        parse_filelist(fl, files, include_dirs, seen, defines)
    # Last, so the command line overrides a filelist.
    for f in args.files:
        if f.startswith("+define+"):
            defines.extend(split_defines(f[len("+define+") :]))
    defines.extend(args.define)
    return files, include_dirs, defines


def build_model(
    files: list[str],
    top: Optional[str] = None,
    include_dirs: Optional[list[str]] = None,
    gate_level: bool = False,
    hls_map: bool = False,
    hls_comment_re: Optional[str] = None,
    hls_src: Optional[list[str]] = None,
    name_refs: bool = False,
    defines: Optional[list[str]] = None,
) -> dict[str, Any]:
    return Elaborator(
        files,
        top,
        include_dirs,
        gate_level=gate_level,
        hls_map=hls_map,
        hls_comment_re=hls_comment_re,
        hls_src=hls_src,
        name_refs=name_refs,
        defines=defines,
    ).build()


def _error_report(el: Elaborator) -> tuple[int, str]:
    """How many compile *errors* the elaboration has, and their rendered text.
    slang reports these as diagnostics, never as an exception — without this a
    caller (the app's designlist flow, CI) gets an empty/partial model with no
    explanation.

    A time scale that only some of the design has is common and leaves nothing out
    of the model, so it is reported as a warning and not counted."""
    code = pyslang.Diags.MissingTimeScale
    errors = [d for d in el.comp.getAllDiagnostics() if d.isError()]
    engine = pyslang.DiagnosticEngine(el.sm)
    engine.setSeverity(code, pyslang.DiagnosticSeverity.Warning)
    client = pyslang.TextDiagnosticClient()
    engine.addClient(client)
    try:
        for d in errors:
            engine.issue(d)
        text = client.getString()
    except Exception:
        text = "(diagnostic rendering failed)\n"
    return sum(d.code != code for d in errors), text


def main(argv: Optional[list[str]] = None) -> int:
    ap = argparse.ArgumentParser(description="Elaborate SV and emit Node-model JSON.")
    ap.add_argument("files", nargs="*", help="SystemVerilog source files.")
    ap.add_argument("--top", help="Top module name (recommended).")
    ap.add_argument(
        "-f",
        "--filelist",
        action="append",
        default=[],
        metavar="FILE",
        help="EDA-style filelist of sources/+incdir+/-I/+define+/-D/-f (repeatable).",
    )
    ap.add_argument(
        "-I",
        "--include",
        action="append",
        default=[],
        metavar="DIR",
        help="Add an include directory (repeatable).",
    )
    ap.add_argument(
        "-D",
        "--define",
        action="append",
        default=[],
        metavar="NAME[=VALUE]",
        help="Define a preprocessor macro, 1 if no value is given (repeatable; "
        "+define+NAME[=VALUE]+... also works). Overrides a filelist's define.",
    )
    ap.add_argument("-o", "--out", default="-", help="Output path ('-' = stdout).")
    ap.add_argument(
        "--gate-level",
        action="store_true",
        help="Also emit the optional gate-level projection: decompose process/"
        "assign expressions into gate/mux primitive nodes (#157). Off by default; "
        "the default output is unchanged.",
    )
    ap.add_argument(
        "--name-refs",
        action="store_true",
        help="Also emit identifier-occurrence spans (#225): every declaration name "
        "token and every resolved value reference, so the source pane can color "
        "identifiers by kind and a click on a usage resolves to the signal it names. "
        "Off by default; the default output is unchanged.",
    )
    ap.add_argument(
        "--hls-map",
        action="store_true",
        help="Also emit the HLS C/C++ <-> RTL provenance map (#159): scan the "
        "generated RTL's line-annotated comments for the originating C source and "
        "emit a source_map. Off by default; the default output is unchanged.",
    )
    ap.add_argument(
        "--hls-comment-re",
        metavar="REGEX",
        help="Override the HLS provenance-comment pattern (needs named groups "
        "'file' and 'line'). Only used with --hls-map.",
    )
    ap.add_argument(
        "--hls-src",
        action="append",
        default=[],
        metavar="PATH",
        help="Declare a C/C++ source FILE or a search-root DIRECTORY (#222). A file "
        "is registered even if no provenance comment references it, so an unmapped "
        "header is still browsable; a directory is searched when resolving a "
        "comment's C path. Repeatable. Only used with --hls-map.",
    )
    args = ap.parse_args(argv)

    try:
        files, include_dirs, defines = collect_sources(args)
    except (OSError, ValueError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1

    if not files:
        ap.error("no source files given (pass files and/or -f FILELIST)")

    try:
        el = Elaborator(
            files,
            args.top,
            include_dirs,
            gate_level=args.gate_level,
            hls_map=args.hls_map,
            hls_comment_re=args.hls_comment_re,
            hls_src=args.hls_src,
            name_refs=args.name_refs,
            defines=defines,
        )
    except OSError as e:  # a source file that is missing or unreadable
        print(f"error: {e}", file=sys.stderr)
        return 1
    model = el.build()
    # Compile errors always render to stderr for visibility, but only an empty
    # design (nothing elaborated) fails the run: the harness stays best-effort
    # about partial models.
    errors, report = _error_report(el)
    print(report, file=sys.stderr, end="")
    if not model["design"]:
        where = f" for top '{args.top}'" if args.top else ""
        hint = " (see diagnostics above)" if report else ""
        print(f"error: elaboration produced no design{where}{hint}", file=sys.stderr)
        return 1
    text = json.dumps(model, indent=2)
    if args.out == "-":
        sys.stdout.write(text + "\n")
    else:
        # newline="\n" so a regeneration on Windows produces the same bytes as on
        # Linux: the goldens are pinned LF (.gitattributes), and the CI staleness
        # check diffs them byte-for-byte. Without it Python's text mode would
        # translate every \n to \r\n and the golden would never match.
        with open(args.out, "w", newline="\n") as f:
            f.write(text + "\n")
    # Read by the app (error count, #338) and the benchmark (node count).
    print(
        f"elaborated {model['design']}: {len(model['nodes'])} nodes, "
        f"{len(model['files'])} files, {errors} errors",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
