// Adapter from our SchematicGraph to an ELK graph, plus a layout helper.
// `toElk` is pure (unit-tested); `layout` runs elkjs — in a worker (#264), so
// the window keeps painting during a scope change.
import type { SchEdge, SchematicGraph, SchNode, SchPort } from "./types";

export interface ElkLabel {
  text: string;
  width?: number;
  height?: number;
  x?: number;
  y?: number;
}
export interface ElkPort {
  id: string;
  width: number;
  height: number;
  layoutOptions: Record<string, string>;
  x?: number;
  y?: number;
  /**
   * FF/latch pins only: the role this pin was placed as. ELK hands unknown keys
   * back untouched, so the renderer draws the role the layout used instead of
   * working it out a second time (#324).
   */
  ffRole?: FfRole;
}
export interface ElkChild {
  id: string;
  width: number;
  height: number;
  labels: ElkLabel[];
  ports: ElkPort[];
  layoutOptions: Record<string, string>;
  x?: number;
  y?: number;
  /**
   * Boxes drawn *inside* this one — an instance the trace descended through
   * (#293). Present only in trace mode, and only on a node some other node
   * names as its `parent`; a graph with no containment omits it entirely and is
   * laid out exactly as it was before, which is what keeps the hierarchy view
   * byte-identical.
   *
   * ELK calls such a node compound and sizes it from its children, so the
   * `width`/`height` computed for the opaque form are advisory once this is set.
   */
  children?: ElkChild[];
  /** Drawn open: it holds boxes, or a wire that runs through it (#403). */
  open?: true;
}
export interface ElkEdge {
  id: string;
  sources: string[];
  targets: string[];
  labels?: ElkLabel[];
  layoutOptions?: Record<string, string>;
}
export interface ElkGraph {
  id: string;
  layoutOptions: Record<string, string>;
  children: ElkChild[];
  edges: ElkEdge[];
}

export const nodeId = (id: number) => `n${id}`;
export const portId = (id: number) => `p${id}`;

// Rough character widths (px) for the fonts used in the schematic, so boxes are
// sized to fit their (now visible) pin and title text without overlap.
const PIN_CH = 6.2; // port-name + width label
const TITLE_CH = 7.5; // instance / (module) title
const ROW_H = 18; // vertical space per pin row
const PIN_HALF = 4; // pin triangle half-height (it extends ±4 around its py)

const pinLabelLen = (p: SchPort) => p.name.length + (p.width ? p.width.length + 1 : 0);

// Pointed-cap size of the interface bundle hexagon (top/bottom apexes). Shared
// with the renderer so layout and glyph agree on the straight-wall zone.
export const IFACE_CAP = 12;

// Gate-level projection primitives (#157) — the 13 boolean/datapath gate kinds a
// dissolved combinational block surfaces. `Mux` is deliberately excluded: it has
// its own trapezoid sizer/glyph, so callers dispatch it separately.
const GATE_KINDS = new Set([
  "And",
  "Or",
  "Xor",
  "Xnor",
  "Nand",
  "Nor",
  "Not",
  "Buf",
  "Add",
  "Sub",
  "Mul",
  "Cmp",
  "Shift",
  "Concat",
]);
export const isGateKind = (k: string): boolean => GATE_KINDS.has(k);

// Process-level logic nodes (combinational process / level latch / continuous
// assign) plus the gate-level primitives (#157). They draw bare pin stubs and
// size compactly — distinct from module instances. (FF/Latch/Assign/Memory and
// every gate dispatch to their own symbol before the generic path, so only Comb
// still reaches the call sites that use this predicate — kept complete so it
// states the kind taxonomy and colours a gate as logic on any generic path.)
export const isLogicKind = (k: string): boolean =>
  k === "Comb" || k === "Latch" || k === "Assign" || k === "Mux" || isGateKind(k);

// --- inferred FF symbol ----------------------------------------------------
export type FfRole = "clk" | "reset" | "enable" | "q" | "data";
// Classify an FF/latch's pins, one role per port in `ports` order: Q on the
// east, then the model role fact (#59 — the harness tags the clock, async-reset
// and latch-enable structurally), then conventional names as a fallback for facts
// the model cannot state (a sync reset or an FF clock-enable is indistinguishable
// from data structurally).
//
// Decided per box, not per pin, because the glyph has one wedge and one bubble
// (#324): a tagged pin claims it, else the first scalar name match does (a bus is
// never a clock or a reset), and every
// further look-alike (`clk_div_sel`, `reset_val`, a second sync reset) is an
// ordinary labelled input row.
// The clock/reset conventions are FF-only: a level latch has neither concept
// in the model, so a latch input merely *named* `clk_div`/`rst_n` stays data.
export function ffRoles(ports: SchPort[], kind: string = "FF"): FfRole[] {
  const claim = (role: "clk" | "reset", name: RegExp, taken = -1): number => {
    const tagged = ports.findIndex((p) => p.side !== "east" && p.role === role);
    if (tagged >= 0 || kind !== "FF") return tagged;
    return ports.findIndex(
      (p, i) =>
        i !== taken && p.side !== "east" && !p.role && !p.width && name.test(p.name),
    );
  };
  const clk = claim("clk", /(^|_)(clk|clock)/i);
  const reset = claim("reset", /(^|_)(rst|reset)/i, clk);
  return ports.map((p, i) => {
    if (p.side === "east") return "q";
    if (i === clk) return "clk";
    if (i === reset) return "reset";
    if (p.role === "enable" || /(^|_)(en|ce|enable)($|_)/i.test(p.name)) return "enable";
    return "data";
  });
}
export const FF_H = 46;
export const FF_W = 56; // default FF box width
const FF_PITCH = 16; // vertical pitch between adjacent west input rows
export const FF_TOP = 10; // top inset of the west input column
// Bottom band of the west wall reserved for the clock wedge (centred at H - 11,
// spanning H-17..H-5): the last input row stops FF_CLK_ZONE above the bottom so
// its pin triangle clears the wedge.
export const FF_CLK_ZONE = 24;
export const FF_LABEL_PAD = 11; // gap from the wall to a pin label (renderer draws at this x)
const FF_EAST_GAP = 20; // room for the Q triangle (depth 8) + clearance
const FF_Q_PITCH = 16; // minimum spacing between adjacent east (output) pins
const FF_Q_TOP = 12; // top inset of the east output column
const FF_Q_BOT = 12; // bottom inset of the east output column

// A storage element (inferred FF or level latch, #115): data + enable inputs as
// labelled rows down the west wall (enable last, just above the clock wedge),
// the async reset as a bubble on the south edge, and one east pin per distinct
// output spread down the right wall — so a register driving several signals shows
// each as its own output rather than one fanned-out pin. Width fits the longest
// input label; height fits the input rows plus wedge, or the output column.
// FIXED_POS so the renderer can match glyphs to ports.
function storageChild(n: SchNode): ElkChild {
  const roles = ffRoles(n.ports, n.kind);
  const by = (r: FfRole) => n.ports.filter((_, i) => roles[i] === r);
  const data = by("data");
  const westPins = [...data, ...by("enable")];
  const [reset] = by("reset");
  const [clk] = by("clk");
  const qs = by("q");
  const rows = westPins.length;

  // The longest west label must fit between the label pad and the Q triangles.
  // A dangling Q is labelled in-box too (#118) — no wire label names it — so
  // reserve room for the longest such label alongside the west rows.
  const wMax = westPins.reduce((m, p) => Math.max(m, pinLabelLen(p)), 0);
  const eMax = qs.reduce((m, p) => (p.dangling ? Math.max(m, pinLabelLen(p)) : m), 0);
  const W = Math.max(
    FF_W,
    FF_LABEL_PAD + (wMax + eMax) * PIN_CH + (eMax ? FF_LABEL_PAD : 0) + FF_EAST_GAP,
  );
  // A latch has no wedge, so its last row only needs the plain top inset below it.
  const bot = clk ? FF_CLK_ZONE : FF_TOP;
  const H = Math.max(
    FF_H,
    rows ? FF_TOP + (rows - 1) * FF_PITCH + bot : 0,
    // Tall enough to spread every output down the east wall at >= FF_Q_PITCH.
    qs.length > 1 ? FF_Q_TOP + (qs.length - 1) * FF_Q_PITCH + FF_Q_BOT : 0,
  );
  const west = (id: number, y: number, ffRole: FfRole): ElkPort => ({
    id: portId(id),
    width: 0,
    height: 0,
    x: 0,
    y,
    layoutOptions: { "elk.port.side": "WEST" },
    ffRole,
  });
  const ports: ElkPort[] = [];
  // Outputs: one east pin each, spread down the right wall (a single output stays
  // centred, matching the classic FF look).
  const span = H - FF_Q_TOP - FF_Q_BOT;
  qs.forEach((p, i) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: W,
      y: qs.length > 1 ? FF_Q_TOP + (span * i) / (qs.length - 1) : H / 2,
      layoutOptions: { "elk.port.side": "EAST" },
      ffRole: "q",
    }),
  );
  westPins.forEach((p, i) =>
    ports.push(west(p.id, FF_TOP + i * FF_PITCH, i < data.length ? "data" : "enable")),
  );
  if (clk) ports.push(west(clk.id, H - 11, "clk"));
  // The async reset draws as a bubble under the box, dead-centre.
  if (reset)
    ports.push({
      id: portId(reset.id),
      width: 0,
      height: 0,
      x: W / 2,
      y: H,
      layoutOptions: { "elk.port.side": "SOUTH" },
      ffRole: "reset",
    });

  return {
    id: nodeId(n.id),
    width: W,
    height: H,
    labels: [{ text: n.kind === "Latch" ? "LE" : "FF" }],
    layoutOptions: { "elk.portConstraints": "FIXED_POS" },
    ports,
  };
}

// A continuous assign, drawn as a small anonymous square (#135): inputs spread
// down the west wall, the single output leaves the east wall centre. No label —
// the wires' net labels carry the meaning; the square only marks "a function
// happens here". Height grows a couple px per input so heavy fan-in reads.
//
// In trace mode the inputs spread much further apart, because each carries a
// control taller than the ~6px pitch this glyph is otherwise happy with — see
// `affordSpread`. This is the only sizer whose geometry varies with the view, and
// it is the only one that may: `Assign` is a plain rounded rect, so its height
// carries no shape semantics (a mux's trapezoid inset, an FF's clock wedge and a
// curved gate's `edgeXAt` are all functions of their height, and would deform).
function assignChild(n: SchNode, opts: LayoutOpts): ElkChild {
  const west = n.ports.filter((p) => p.side !== "east");
  const east = n.ports.filter((p) => p.side === "east");
  const rows = Math.max(west.length, 1);
  const w = 16;
  const afford = opts.affordances === true;
  // Trace mode uses the GATE_TOP/MUX_TOP inset, so the topmost control overhangs
  // the box by 8px into the `nodeNode` gap — the same property every gate has had
  // since #286, rather than a bespoke inset invented for one glyph.
  const top = afford ? 8 : 4;
  const ys = afford ? affordSpread(west, top) : [];
  const h = afford
    ? Math.max(16, (ys.length ? ys[ys.length - 1] : top) + top)
    : Math.max(16, 4 + rows * 6);
  const ports: ElkPort[] = [];
  const span = Math.max(0, h - 2 * top);
  const westY = (i: number) => {
    if (afford) return ys[i];
    return west.length > 1 ? top + (span * i) / (west.length - 1) : h / 2;
  };
  west.forEach((p, i) => {
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: 0,
      y: westY(i),
      layoutOptions: { "elk.port.side": "WEST" },
    });
  });
  // The assigned LHS — normally one output, centred on the east wall.
  east.forEach((p) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: w,
      y: h / 2,
      layoutOptions: { "elk.port.side": "EAST" },
    }),
  );
  return {
    id: nodeId(n.id),
    width: w,
    height: h,
    labels: [],
    layoutOptions: { "elk.portConstraints": "FIXED_POS" },
    ports,
  };
}

// --- gate-level primitives (#157) ------------------------------------------
export const GATE_W = 52; // default gate box width (west lead zone + body; grows for a datapath op label)
export const GATE_H = 40; // default gate box height
const GATE_TOP = 8; // top/bottom inset of the west input column
const GATE_PITCH = 12; // vertical pitch between adjacent west input rows
export const MUX_W = 30; // mux trapezoid width (fixed — the glyph is narrow)
export const MUX_H = 44; // default mux trapezoid height
const MUX_TOP = 8; // top/bottom inset of the west data-input column
const MUX_PITCH = 14; // vertical pitch between adjacent data inputs

// A boolean/datapath gate (And/Or/…/Cmp/Shift): operand inputs spread down the
// west wall, the single result leaves the east wall centre — like an assign, but
// wider so the IEEE distinctive glyph (or a datapath op label) has room. The
// renderer picks the shape from `kind`; layout only needs a fixed box + walled
// ports. FIXED_POS so the renderer's glyph lines up with the ports.
function gateChild(n: SchNode): ElkChild {
  const west = n.ports.filter((p) => p.side !== "east");
  const east = n.ports.filter((p) => p.side === "east");
  const rows = Math.max(west.length, 1);
  // Datapath boxes (Add/Cmp/Shift/…) show the operator label; boolean gates draw
  // a bare glyph, so only widen when there is a label to fit.
  const w = Math.max(GATE_W, n.label.length * TITLE_CH + 16);
  const h = Math.max(GATE_H, 2 * GATE_TOP + (rows - 1) * GATE_PITCH);
  const span = Math.max(0, h - 2 * GATE_TOP);
  // Reserve a west margin for inline const/param tie values (#199), so ELK keeps
  // the neighbouring layer clear of the value text drawn left of the wall.
  const constLen = west.reduce((m, p) => Math.max(m, p.constant?.length ?? 0), 0);
  const leftMargin = constLen ? constLen * 5.6 + 6 : 0;
  const ports: ElkPort[] = [];
  west.forEach((p, i) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: 0,
      y: west.length > 1 ? GATE_TOP + (span * i) / (west.length - 1) : h / 2,
      layoutOptions: { "elk.port.side": "WEST" },
    }),
  );
  east.forEach((p) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: w,
      y: h / 2,
      layoutOptions: { "elk.port.side": "EAST" },
    }),
  );
  return {
    id: nodeId(n.id),
    width: w,
    height: h,
    labels: [],
    layoutOptions: {
      "elk.portConstraints": "FIXED_POS",
      ...(leftMargin
        ? { "elk.margins": `[left=${leftMargin.toFixed(1)},top=0.0,right=0.0,bottom=0.0]` }
        : {}),
    },
    ports,
  };
}

// A gate-level multiplexer (#157): data-branch inputs spread down the west wall,
// the single result on the east wall centre, and the select input on the SOUTH
// wall (the `role === "sel"` pin, from the model's MuxPort::Sel) so the renderer
// can place it under the trapezoid — mirroring the FF reset-bubble placement.
function muxChild(n: SchNode): ElkChild {
  const sel = n.ports.filter((p) => p.role === "sel");
  const data = n.ports.filter((p) => p.side !== "east" && p.role !== "sel");
  const east = n.ports.filter((p) => p.side === "east");
  const rows = Math.max(data.length, 1);
  const w = MUX_W;
  const h = Math.max(MUX_H, 2 * MUX_TOP + (rows - 1) * MUX_PITCH);
  const span = Math.max(0, h - 2 * MUX_TOP);
  // West margin for inline const/param data-branch tie values (#199).
  const constLen = data.reduce((m, p) => Math.max(m, p.constant?.length ?? 0), 0);
  const leftMargin = constLen ? constLen * 5.6 + 6 : 0;
  const ports: ElkPort[] = [];
  data.forEach((p, i) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: 0,
      y: data.length > 1 ? MUX_TOP + (span * i) / (data.length - 1) : h / 2,
      layoutOptions: { "elk.port.side": "WEST" },
    }),
  );
  east.forEach((p) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: w,
      y: h / 2,
      layoutOptions: { "elk.port.side": "EAST" },
    }),
  );
  for (const p of sel)
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: w / 2,
      y: h,
      layoutOptions: { "elk.port.side": "SOUTH" },
    });
  return {
    id: nodeId(n.id),
    width: w,
    height: h,
    labels: [],
    layoutOptions: {
      "elk.portConstraints": "FIXED_POS",
      ...(leftMargin
        ? { "elk.margins": `[left=${leftMargin.toFixed(1)},top=0.0,right=0.0,bottom=0.0]` }
        : {}),
    },
    ports,
  };
}

// --- memory array (#112) ---------------------------------------------------
export const MEM_W = 84; // default memory-array box width
export const MEM_H = 56; // default memory-array box height
export const MEM_LABEL_PAD = 11; // gap from the wall to a pin (role) label
const MEM_TOP = 16; // top band reserved for the name + depth sublabel
const MEM_ROW = 18; // vertical pitch between pin rows
const MEM_BOT = 10; // bottom inset below the last pin row

// The size drawn under a memory's name: `32×32`, or `[0:31]` when the model does not say
// how wide a word is. A pin can't tell: it is a whole signal, which may be wider (#346).
export function memSize(n: SchNode): string | null {
  if (n.memDepth == null) return null;
  return n.memWidth != null ? `${n.memDepth}×${n.memWidth}` : `[0:${n.memDepth - 1}]`;
}

// A memory array: addr/din inputs down the west wall, dout output(s) on the east
// wall, sized to fit the pin (role) labels and the title/depth band. The array
// motif (stacked back-cards, word-row dividers, INIT badge) is decoration drawn
// by the renderer; layout only needs the sized box + walled ports. FIXED_POS so
// the renderer's glyphs line up with the ports.
function memoryChild(n: SchNode): ElkChild {
  const west = n.ports.filter((p) => p.side !== "east");
  const east = n.ports.filter((p) => p.side === "east");
  // A memory pin is labelled by its role (addr/din/dout), not the signal name —
  // the wire label already names the net, and the role reads as a RAM port.
  const roleLen = (p: SchPort) => (p.role ?? p.name).length + (p.width ? p.width.length + 1 : 0);
  const wMax = west.reduce((m, p) => Math.max(m, roleLen(p)), 0);
  const eMax = east.reduce((m, p) => Math.max(m, roleLen(p)), 0);
  const rows = Math.max(west.length, east.length, 1);
  const titleLen = Math.max(n.label.length, memSize(n)?.length ?? 0);
  const W = Math.max(
    MEM_W,
    titleLen * TITLE_CH + 20,
    MEM_LABEL_PAD * 2 + (wMax + eMax) * PIN_CH + 20,
  );
  const H = Math.max(MEM_H, MEM_TOP + rows * MEM_ROW + MEM_BOT);
  const span = H - MEM_TOP - MEM_BOT;
  const sideY = (i: number, len: number) => (len > 1 ? MEM_TOP + (span * i) / (len - 1) : H / 2);
  const ports: ElkPort[] = [];
  west.forEach((p, i) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: 0,
      y: sideY(i, west.length),
      layoutOptions: { "elk.port.side": "WEST" },
    }),
  );
  east.forEach((p, i) =>
    ports.push({
      id: portId(p.id),
      width: 0,
      height: 0,
      x: W,
      y: sideY(i, east.length),
      layoutOptions: { "elk.port.side": "EAST" },
    }),
  );
  return {
    id: nodeId(n.id),
    width: W,
    height: H,
    labels: [{ text: n.label }],
    layoutOptions: { "elk.portConstraints": "FIXED_POS" },
    ports,
  };
}

/// Pure mapping: SchematicGraph -> ELK graph (no geometry yet).
///
/// Ports are given zero width/height on purpose: with a sized port ELK anchors
/// the edge to the port box's *outer* edge (≈ the port size outside the wall) and
/// vertical centre, which left wires floating ~8px off the pins. A zero-size port
/// makes ELK route the edge to exactly the `(x, y)` we set — the box wall, where
/// the renderer draws the pin — so wires meet their pins.
/// Layout knobs that are a property of the *view*, not of the graph (#244 PR4).
export interface LayoutOpts {
  /// Reserve an outboard gutter on each wall for trace mode's ◀/▶ expand controls
  /// and its "+N more" badge. Off for the hierarchy view, which draws neither.
  affordances?: boolean;
  /// Precomputed bundle trunk groups (#428), so the renderer does not compute
  /// `trunkGroups(graph)` twice per render. Computed lazily when omitted.
  trunks?: TrunkGroup[];
}

/// Width of the outboard band a trace affordance occupies, per wall.
///
/// Reserved as a whole-node `elk.margins` — the #199 const-label precedent — so
/// ELK keeps the neighbouring layer clear instead of letting a control land on a
/// box next door. Outboard rather than inboard because the inward band is already
/// spoken for by the pin triangle and its signal-name label.
export const AFFORD_GUTTER = 16;
/**
 * Band reserved *below* a box carrying a south pin, for the control and badge
 * that drop under it (#286). Covers the control at pin+15 and the `+N` badge at
 * pin+25, plus clearance.
 */
export const AFFORD_SOUTH_DROP = 28;
/**
 * Minimum vertical distance between two pins that both carry a trace control
 * (#295) — the height of the control's hit rect.
 *
 * A control on a west/east pin at `py` is an 18x16 rect spanning `[py-16, py]`
 * (glyph baseline `py-5`, rect top `y-11`). Anything closer than 16 and the two
 * rects overlap, so adjacent pins steal each other's clicks — which is exactly
 * what an assign's ~6px pitch does.
 */
export const AFFORD_PITCH = 16;
/**
 * Extra drop owed to a pin whose `+N` badge is drawn (#295).
 *
 * The badge hangs *below* its control, spanning `[py-2, py+14]`, so the next pin
 * down needs `16 + 14` to clear it. Charged per badged row rather than uniformly:
 * a badge exists only where the fan-out cap actually dropped connections, and a
 * flat 30 would make a 4-input assign 16x106.
 */
export const AFFORD_BADGE_DROP = 14;

/// Pin `y`s down a wall, spaced so no control (or badge) overlaps its neighbour.
///
/// Cumulative rather than an even spread over a span, because the room a row owes
/// the next one depends on whether *it* carries a badge.
function affordSpread(ports: SchPort[], top: number): number[] {
  const ys: number[] = [];
  let y = top;
  ports.forEach((_, i) => {
    if (i) y += AFFORD_PITCH + (ports[i - 1].more ? AFFORD_BADGE_DROP : 0);
    ys.push(y);
  });
  return ys;
}

/** Height of a container's title band — the instance path sits in it (#293). */
export const CONTAINER_LABEL_H = 22;
/** Breathing room between a container's wall and the boxes it holds (#293). */
export const CONTAINER_PAD = 14;

/// Extra room for the widest "+N" badge on one wall, on top of the gutter. Sized
/// like the const-label (5.6 px/char at 9 px), since it is the same kind of small
/// outboard text.
function badgeWidth(ports: SchPort[]): number {
  const widest = ports.reduce((m, p) => Math.max(m, p.more ? `+${p.more}`.length : 0), 0);
  return widest ? widest * 5.6 + 4 : 0;
}

/// Merge a trace affordance gutter into a child's `elk.margins`.
///
/// Applied once, here, rather than threaded through all six per-kind sizers: it is
/// the same reservation for every box shape, and the sizers already disagree about
/// whether they emit margins at all (only gate/mux do, for #199). Parses any left
/// margin they set so the two reservations add instead of clobbering each other.
///
/// One sizer is nonetheless affordance-aware — `assignChild` (#295). The gutter is
/// horizontal, and an assign's problem is vertical: its pins are closer together
/// than a control is tall, which no outboard margin can fix. Only that glyph, and
/// only because its height means nothing to its shape.
function withAffordanceMargins(child: ElkChild, n: SchNode, on: boolean): ElkChild {
  if (!on) return child;
  const west = n.ports.filter((p) => p.side !== "east");
  const east = n.ports.filter((p) => p.side === "east");
  if (!west.length && !east.length) return child;
  const prev = child.layoutOptions["elk.margins"];
  const prevLeft = prev ? Number(/left=([\d.]+)/.exec(prev)?.[1] ?? 0) : 0;
  const left = (west.length ? AFFORD_GUTTER : 0) + badgeWidth(west) + prevLeft;
  const right = (east.length ? AFFORD_GUTTER : 0) + badgeWidth(east);
  // A south pin — a mux select, an FF async reset — has no vertical wall to sit
  // outboard of, so its control drops *below* the box instead (#286). Detected
  // from the ELK port side rather than `SchPort.side`, which only distinguishes
  // west from east and would put a select in the west band it is not drawn in.
  const bottom = child.ports.some((p) => p.layoutOptions["elk.port.side"] === "SOUTH")
    ? AFFORD_SOUTH_DROP
    : 0;
  return {
    ...child,
    layoutOptions: {
      ...child.layoutOptions,
      "elk.margins": `[left=${left.toFixed(1)},top=0.0,right=${right.toFixed(1)},bottom=${bottom.toFixed(1)}]`,
    },
  };
}

/// Merge outboard margins for global-net pin stubs (`SchPort.stub`, #425) into a
/// child's `elk.margins`. A no-op when no port carries a stub, leaving existing
/// graphs byte-identical.
function withStubMargins(child: ElkChild, n: SchNode): ElkChild {
  let westMax = 0;
  let eastMax = 0;
  let southStub = false;
  const sideById = new Map(child.ports.map((p) => [p.id, p.layoutOptions["elk.port.side"]]));
  for (const p of n.ports) {
    if (!p.stub) continue;
    const elkSide = sideById.get(portId(p.id));
    if (elkSide === "SOUTH") {
      southStub = true;
    } else if (elkSide === "EAST" || (!elkSide && p.side === "east")) {
      eastMax = Math.max(eastMax, p.stub.length);
    } else {
      westMax = Math.max(westMax, p.stub.length);
    }
  }
  if (!westMax && !eastMax && !southStub) return child;
  const prev = child.layoutOptions["elk.margins"];
  const read = (k: string) => (prev ? Number(new RegExp(`${k}=([\\d.]+)`).exec(prev)?.[1] ?? 0) : 0);
  const left = Math.max(read("left"), westMax ? westMax * 5.6 + 12 : 0);
  const right = Math.max(read("right"), eastMax ? eastMax * 5.6 + 12 : 0);
  const top = read("top");
  const bottom = Math.max(read("bottom"), southStub ? 18 : 0);
  return {
    ...child,
    layoutOptions: {
      ...child.layoutOptions,
      "elk.margins": `[left=${left.toFixed(1)},top=${top.toFixed(1)},right=${right.toFixed(1)},bottom=${bottom.toFixed(1)}]`,
    },
  };
}

export function toElk(graph: SchematicGraph, opts: LayoutOpts = {}): ElkGraph {
  const portOwner = new Set<number>();
  for (const n of graph.nodes) for (const p of n.ports) portOwner.add(p.id);
  // Edge-connected port/node ids — a modport bundle pin only fans out its
  // wired members (an unconnected member has no in-scope semantics; the full
  // membership stays visible on the interface instance's hexagon).
  const wired = new Set<number>();
  for (const e of graph.edges) {
    wired.add(e.source);
    wired.add(e.target);
  }

  const flat: ElkChild[] = graph.nodes.map((n): ElkChild =>
    withStubMargins(withAffordanceMargins(sizeChild(n), n, opts.affordances === true), n),
  );
  const through = wiresThrough(graph);
  const crossed = new Set(through.values());
  const children = nest(flat, graph);
  const nested = children.length !== flat.length;

  function sizeChild(n: SchNode): ElkChild {
    // Inferred storage (register / level latch): an FF-style symbol with
    // labelled west input rows, clock wedge, south reset bubble, east Qs.
    if (n.kind === "FF" || n.kind === "Latch") return storageChild(n);
    // Continuous assign: a stadium capsule (inputs west, output east), unless
    // collapsed under gate-level LoD (#425) where it needs room for its `+N gates` badge.
    if (n.kind === "Assign" && n.gateCount == null) return assignChild(n, opts);
    // Memory array (#112): an array box, addr/din west, dout east.
    if (n.kind === "Memory") return memoryChild(n);
    // Gate-level primitives (#157): a mux trapezoid (select on the south wall) or
    // a boolean/datapath gate box (operands west, result east).
    if (n.kind === "Mux") return muxChild(n);
    if (isGateKind(n.kind)) return gateChild(n);
    // Boundary I/O pin: a small node sized to its label, with its single port
    // already sided toward the design.
    if (n.kind === "Port") {
      const lab = n.ports[0] ? pinLabelLen(n.ports[0]) : n.label.length;
      // Boundary I/O pins cluster at the frame (first/last column); a constant
      // tie-off instead sits in the layer just left of the box it drives.
      const input = n.ports[0]?.side === "east";
      const layoutOptions: Record<string, string> = { "elk.portConstraints": "FIXED_SIDE" };
      if (!n.constant) {
        layoutOptions["elk.layered.layering.layerConstraint"] = input
          ? "FIRST_SEPARATE"
          : "LAST_SEPARATE";
      }
      return {
        id: nodeId(n.id),
        width: Math.max(40, lab * PIN_CH + 24),
        height: 26,
        labels: [{ text: n.label }],
        layoutOptions,
        ports: n.ports.map((p) => ({
          id: portId(p.id),
          width: 0,
          height: 0,
          layoutOptions: { "elk.port.side": p.side === "east" ? "EAST" : "WEST" },
        })),
      };
    }
    // #125: a modport-qualified bundle is the scope's window to the outside —
    // an interface *port*, not an instance — so it draws as a square frame pin
    // rather than the hexagon box, sharing the _SEPARATE frame column with the
    // scope's own boundary pins so the squares and triangles line up. (ELK
    // reserves _SEPARATE layers for external-port dummies and calls
    // mixed-direction edges there unsupported; elkjs 0.9.3 routes them fine —
    // verified by the layout smoke test.) A mostly-in view feeds the design
    // from its east side, so it sits first; a mostly-out view last. Only wired
    // members carry ports, every one anchored at the square glyph's wall
    // centre so the member wires visually meet the pin; unconnected members
    // are omitted — they have no in-scope semantics.
    if (n.kind === "Interface" && n.modport) {
      const eastCount = n.ports.filter((p) => p.side === "east").length;
      const first = eastCount >= n.ports.length - eastCount;
      const members = n.ports.filter((p) => wired.has(p.id));
      const sub = `(${n.module ?? ""}.${n.modport})`;
      const w = Math.max(40, Math.max(n.label.length, sub.length) * PIN_CH + 24);
      const h = 26;
      return {
        id: nodeId(n.id),
        width: w,
        height: h,
        labels: [{ text: n.label }],
        layoutOptions: {
          "elk.portConstraints": "FIXED_POS",
          "elk.layered.layering.layerConstraint": first ? "FIRST_SEPARATE" : "LAST_SEPARATE",
        },
        ports: members.map((p) => ({
          id: portId(p.id),
          width: 0,
          height: 0,
          x: first ? w : 0,
          y: h / 2,
          layoutOptions: { "elk.port.side": first ? "EAST" : "WEST" },
        })),
      };
    }
    const west = n.ports.filter((p) => p.side !== "east");
    const east = n.ports.filter((p) => p.side === "east");
    const lodSubLen =
      n.gateCount != null
        ? `+${n.gateCount} gates`.length
        : n.arrayCount != null
          ? (n.module ? `(${n.module}) ×${n.arrayCount}` : `×${n.arrayCount}`).length
          : 0;
    const titleLen = Math.max(
      n.label.length + (n.expandable ? 2 : 0),
      n.module ? n.module.length + 2 : 0,
      lodSubLen,
    );
    // Comb/assign nodes draw bare pin stubs (no per-pin labels), so size them
    // compactly from the title alone. The generic box instead reserves room for the
    // west+east pin labels side by side — sizing a label-less logic node that way
    // would widen it to fit signal names that are never drawn.
    const isLogic = isLogicKind(n.kind);
    const wMax = west.reduce((m, p) => Math.max(m, pinLabelLen(p)), 0);
    const eMax = east.reduce((m, p) => Math.max(m, pinLabelLen(p)), 0);
    const w = isLogic
      ? Math.max(64, titleLen * TITLE_CH + 24)
      : Math.max(150, titleLen * TITLE_CH + 28, (wMax + eMax) * PIN_CH + 56);
    const rows = Math.max(west.length, east.length, 1);
    // Tall enough for the two-line title band plus one row per pin. An
    // interface bundle draws pointed hexagon caps top and bottom, so it grows
    // by the cap size to keep every wall pin on the straight side walls.
    const h = Math.max(58, 36 + rows * ROW_H) + (n.kind === "Interface" ? IFACE_CAP : 0);

    // Place pins explicitly (FIXED_POS) so we control their Y — ELK's BEGIN
    // alignment flushes the top pin to the box top edge. We shift the top pin
    // down into the second pin's slot (one row pitch) and move every pin with
    // it, clamping the shift so the bottom pin still fits inside the box.
    const pitch = ROW_H;
    const base = PIN_HALF; // top pin's py with its triangle top flush to the wall
    const bottomY = base + (rows - 1) * pitch; // py of the lowest pin before shift
    const shift = Math.max(0, Math.min(pitch, h - PIN_HALF - bottomY));
    const sidePort = (p: SchPort, i: number, x: number): ElkPort => ({
      id: portId(p.id),
      width: 0,
      height: 0,
      x,
      y: base + shift + i * pitch,
      layoutOptions: { "elk.port.side": p.side === "east" ? "EAST" : "WEST" },
    });
    return {
      id: nodeId(n.id),
      width: w,
      height: h,
      labels: [{ text: n.label }],
      layoutOptions: { "elk.portConstraints": "FIXED_POS" },
      ports: [
        ...west.map((p, i) => sidePort(p, i, 0)),
        ...east.map((p, i) => sidePort(p, i, w)),
      ],
    };
  }

  /**
   * Promote a box to a container: ELK sizes a compound node from its children,
   * so the width and height computed for the opaque form no longer hold.
   *
   * That is exactly why the ports must drop to `FIXED_SIDE`. They were placed
   * with `FIXED_POS` at explicit coordinates measured against the *old* size —
   * keep that and every pin lands somewhere in the container's interior once it
   * grows, instead of on the wall it belongs to. Side is all we actually need to
   * assert; where on the wall is ELK's business once there are children to
   * route around.
   *
   * The top padding is the label band. `H_LEFT V_TOP INSIDE` puts the instance
   * path at the top edge rather than centring it over the contents.
   *
   * With only a wire inside, there is no child to be sized from, and the closed
   * size is the smallest that has room for the pin labels.
   */
  function asContainer(child: ElkChild): ElkChild {
    return {
      ...child,
      open: true,
      layoutOptions: {
        ...child.layoutOptions,
        ...(crossed.has(child.id)
          ? {
              "elk.insideSelfLoops.activate": "true",
              "elk.nodeSize.constraints": "MINIMUM_SIZE",
              "elk.nodeSize.minimum": `(${child.width}, ${child.height})`,
            }
          : {}),
        "elk.portConstraints": "FIXED_SIDE",
        "elk.padding": `[top=${CONTAINER_LABEL_H + CONTAINER_PAD},left=${CONTAINER_PAD},bottom=${CONTAINER_PAD},right=${CONTAINER_PAD}]`,
        "elk.nodeLabels.placement": "H_LEFT V_TOP INSIDE",
      },
      ports: child.ports.map(({ x: _x, y: _y, ...p }) => p),
    };
  }

  /**
   * Fold the flat child list into the containment tree `SchNode.parent` names
   * (#293), returning the top-level children.
   *
   * A `parent` naming a node that is not on canvas is ignored rather than
   * trusted — the backend guarantees it cannot happen, but a dangling parent
   * here would silently drop the box out of the drawing entirely, which is a
   * much worse failure than drawing it at the top level.
   */
  function nest(all: ElkChild[], g: SchematicGraph): ElkChild[] {
    const byId = new Map(all.map((c) => [c.id, c]));
    const isContainer = new Set(crossed);
    for (const n of g.nodes) {
      if (n.parent !== undefined && byId.has(nodeId(n.parent))) {
        isContainer.add(nodeId(n.parent));
      }
    }
    if (!isContainer.size) return all;
    for (const id of isContainer) {
      const c = byId.get(id);
      if (c) byId.set(id, asContainer(c));
    }
    const top: ElkChild[] = [];
    for (const n of g.nodes) {
      const c = byId.get(nodeId(n.id));
      if (!c) continue;
      const p = n.parent !== undefined ? byId.get(nodeId(n.parent)) : undefined;
      if (p && p !== c) (p.children ??= []).push(c);
      else top.push(c);
    }
    return top;
  }

  // An edge endpoint is a port if some box exposes it, else the box itself.
  const endpoint = (id: number) => (portOwner.has(id) ? portId(id) : nodeId(id));
  // #117: collapse each bundle trunk group into one box->port edge so ELK
  // routes (and reserves space for) a single wire; the renderer re-fans the
  // members at the consumer wall via `gatherBar`, keeping per-member
  // cross-probing on the stubs. Only layout sees the collapse.
  const trunks = new Map<number, TrunkGroup>();
  const droppedMembers = new Set<number>();
  for (const g of opts.trunks ?? trunkGroups(graph)) {
    trunks.set(g.edges[0].id, g);
    for (const m of g.edges.slice(1)) droppedMembers.add(m.id);
  }
  // #428: `renderSchematic` collapses all edges of one `(netPath, text)` group
  // onto a single `<text>` label (#355). Giving ELK a sized label on *every*
  // fan-out edge creates hundreds of dummy label nodes for high-fanout nets like
  // `clk`, so attach the ELK label only to the first representative edge in each
  // group while keeping `edgeLabelText` shared with the renderer.
  const seenLabels = new Set<string>();
  const takeLabel = (netPath: string | undefined, text: string | undefined): ElkLabel[] | undefined => {
    if (!text) return undefined;
    const key = edgeLabelKey(netPath, text);
    if (seenLabels.has(key)) return undefined;
    seenLabels.add(key);
    return [{ text, width: text.length * 5.5, height: 11 }];
  };
  const edges: ElkEdge[] = graph.edges
    .filter((e) => !droppedMembers.has(e.id))
    .map((e) => {
      const g = trunks.get(e.id);
      if (g) {
        const text = edgeLabelText(e, g);
        const labelScope = g.path
          ? g.path
          : g.sourceBox !== undefined
            ? `trunk:${g.sourceBox}:${g.sourceSide}->${g.box}:${g.side}`
            : undefined;
        return {
          id: `e${e.id}`,
          // The representative is itself a member-pin <-> bundle-port edge, so
          // keeping its endpoints anchors the trunk at a real pin (ELK routes
          // it into the consumer wall at pin height, not off a box corner)
          // while preserving the model's signal direction for layering.
          sources: [endpoint(e.source)],
          targets: [endpoint(e.target)],
          // The trunk is the whole bundle, so it carries the bundle's name.
          labels: takeLabel(labelScope, text),
        };
      }
      // A tied net says so on its own wire (#298), and ELK must reserve space for
      // the value too — an estimate covering only the name lets wires cross the
      // text they belong to.
      const text = edgeLabelText(e);
      return {
        id: `e${e.id}`,
        sources: [endpoint(e.source)],
        targets: [endpoint(e.target)],
        // Give ELK the net label once per (netPath, text) group so it reserves space.
        labels: takeLabel(e.net_path, text),
        ...(through.has(e.id) ? { layoutOptions: { "elk.insideSelfLoops.yo": "true" } } : {}),
      };
    });

  return {
    id: "root",
    layoutOptions: {
      "elk.algorithm": "layered",
      "elk.direction": "RIGHT",
      // Compact spacing so blocks and pins stay close together (less hunting).
      "elk.layered.spacing.nodeNodeBetweenLayers": "55",
      "elk.spacing.nodeNode": "18",
      "elk.spacing.edgeNode": "12",
      "elk.spacing.edgeEdge": "8",
      "elk.layered.spacing.edgeNodeBetweenLayers": "12",
      // Only when something is actually nested (#293), so a graph with no
      // containment — every hierarchy-view graph — is handed to ELK with the
      // exact option set it had before and cannot shift by a pixel.
      //
      // `INCLUDE_CHILDREN` is what lets a wire cross a container wall at all:
      // the default resolves to `SEPARATE_CHILDREN`, which lays each compound
      // out on its own and refuses to route between levels.
      //
      // There is deliberately no `elk.json.edgeCoords: ROOT` here. It would say
      // "report routed points in root space" declaratively, but elkjs 0.9.3
      // ignores it under both `elk.json.*` and `org.eclipse.elk.json.*` — and an
      // ignored option is silent, so the wires simply drew offset by their
      // container's origin with nothing to indicate why. The renderer rebases
      // using the `container` each edge reports instead: that is data ELK
      // returns, so it cannot quietly stop arriving.
      ...(nested ? { "elk.hierarchyHandling": "INCLUDE_CHILDREN" } : {}),
    },
    children,
    edges,
  };
}

/**
 * The wires that run through one instance, from pin to pin of its wall, with the
 * ELK id of that instance (#403).
 *
 * ELK routes a wire between two pins of one box around the outside. That is right
 * for an output fed back to an input, and only that runs from east to west: for any
 * other pair the logic between the pins is inside, so the wire is too.
 */
function wiresThrough(graph: SchematicGraph): Map<number, string> {
  const pins = new Map<number, { box: number; east: boolean }>();
  for (const n of graph.nodes) {
    if (n.kind !== "Instance") continue;
    for (const p of n.ports) pins.set(p.id, { box: n.id, east: p.side === "east" });
  }
  const through = new Map<number, string>();
  for (const e of graph.edges) {
    const from = pins.get(e.source);
    const to = pins.get(e.target);
    if (from && from.box === to?.box && (!from.east || to.east)) {
      through.set(e.id, nodeId(from.box));
    }
  }
  return through;
}

// --- #117 & #425: bundle & parallel-wire trunk wires -------------------------
/// Minimum parallel point-to-point wires between two walls to bundle into a
/// dual-sided trunk (#425).
export const PARALLEL_TRUNK_MIN = 4;

/// A collapsed trunk: either a bundle (raw access) port's member-tap edges into
/// one consumer box (#117), or >= 4 parallel point-to-point wires between two
/// box walls (#425, when `sourceBox` is set). The per-member edges stay the
/// model truth for cross-probing; layout and rendering collapse them into a
/// single trunk that fans out via gather bars at the box wall(s).
export interface TrunkGroup {
  port: number; // the bundle port id (or representative source pin for a parallel trunk)
  box: number; // the consumer (target) box node id
  side: SchPort["side"]; // the consumer wall the member pins sit on
  /** Present for dual-sided parallel-wire trunks (#425): the driving box & wall. */
  sourceBox?: number;
  sourceSide?: SchPort["side"];
  /// Trunk label: the bundle *instance's* label (e.g. `bus`), or `<prefix>* (N)`
  /// / `<N> wires` for a parallel point-to-point trunk.
  name: string;
  path: string; // bundle port model path (empty for multi-net parallel trunks)
  edges: SchEdge[]; // >= 2 member taps (or >= 4 parallel wires), in graph order
}

/// Derive a concise label for a group of parallel point-to-point wires (#425):
/// if every net shares a non-empty prefix ending at `_` or `.`, show `<prefix>* (N)`,
/// otherwise `<N> wires`.
function parallelTrunkLabel(edges: SchEdge[]): string {
  const names = edges.map((e) => e.net ?? "").filter(Boolean);
  if (names.length === edges.length) {
    let prefix = names[0];
    for (let i = 1; i < names.length && prefix.length > 0; i++) {
      let j = 0;
      const limit = Math.min(prefix.length, names[i].length);
      while (j < limit && prefix[j] === names[i][j]) j++;
      prefix = prefix.slice(0, j);
    }
    const cut = Math.max(prefix.lastIndexOf("_"), prefix.lastIndexOf("."));
    if (cut > 0) return `${prefix.slice(0, cut + 1)}* (${edges.length})`;
  }
  return `${edges.length} wires`;
}

/// Group a graph's edges into trunks:
/// 1. Interface bundle trunks (#117): >= 2 member taps between a bundle pin and
///    one wall of another box.
/// 2. Parallel point-to-point wire trunks (#425): >= 4 plain pin-to-pin wires
///    running between the same two walls of two distinct non-boundary boxes
///    (excluding constant ties and already-bundled edges).
export function trunkGroups(graph: SchematicGraph): TrunkGroup[] {
  const bundle = new Map<number, SchPort>();
  const owner = new Map<number, number>(); // port id -> owning box id
  const side = new Map<number, SchPort["side"]>(); // port id -> its wall
  const label = new Map<number, string>(); // box id -> its label
  const framePin = new Set<number>(); // boundary Port or modport-qualified Interface frame pin
  for (const n of graph.nodes) {
    label.set(n.id, n.label);
    if (n.kind === "Port" || (n.kind === "Interface" && !!n.modport)) framePin.add(n.id);
    for (const p of n.ports) {
      owner.set(p.id, n.id);
      side.set(p.id, p.side);
      if (p.bundle) bundle.set(p.id, p);
    }
  }
  const groups = new Map<string, TrunkGroup>();
  const claimed = new Set<number>();
  for (const e of graph.edges) {
    const bp = bundle.has(e.source) ? e.source : bundle.has(e.target) ? e.target : undefined;
    if (bp === undefined) continue;
    const other = bp === e.source ? e.target : e.source;
    // A bundle-to-bundle link (#106 modport view -> consumer pin) is already a
    // single wire — never trunk material.
    if (bundle.has(other)) continue;
    const box = owner.get(other);
    if (box === undefined || box === owner.get(bp)) continue;
    const wall = side.get(other)!;
    const key = `${bp}:${box}:${wall}`;
    let g = groups.get(key);
    if (!g) {
      const p = bundle.get(bp)!;
      const bx = owner.get(bp)!;
      g = { port: bp, box, side: wall, name: label.get(bx) ?? p.name, path: p.path ?? "", edges: [] };
      groups.set(key, g);
    }
    g.edges.push(e);
  }
  const result: TrunkGroup[] = [];
  for (const g of groups.values()) {
    if (g.edges.length > 1) {
      result.push(g);
      for (const e of g.edges) claimed.add(e.id);
    }
  }

  // Pass 2 (#425): collapse >= PARALLEL_TRUNK_MIN parallel point-to-point wires
  // between the same pair of box walls into a dual-sided trunk.
  const parallel = new Map<
    string,
    { srcBox: number; srcSide: SchPort["side"]; dstBox: number; dstSide: SchPort["side"]; edges: SchEdge[] }
  >();
  for (const e of graph.edges) {
    if (claimed.has(e.id) || e.constant !== undefined) continue;
    if (bundle.has(e.source) || bundle.has(e.target)) continue;
    const srcBox = owner.get(e.source);
    const dstBox = owner.get(e.target);
    if (srcBox === undefined || dstBox === undefined || srcBox === dstBox) continue;
    if (framePin.has(srcBox) || framePin.has(dstBox)) continue;
    const srcSide = side.get(e.source)!;
    const dstSide = side.get(e.target)!;
    const key = `${srcBox}:${srcSide}->${dstBox}:${dstSide}`;
    let p = parallel.get(key);
    if (!p) {
      p = { srcBox, srcSide, dstBox, dstSide, edges: [] };
      parallel.set(key, p);
    }
    p.edges.push(e);
  }
  for (const p of parallel.values()) {
    if (p.edges.length < PARALLEL_TRUNK_MIN) continue;
    result.push({
      port: p.edges[0].source,
      box: p.dstBox,
      side: p.dstSide,
      sourceBox: p.srcBox,
      sourceSide: p.srcSide,
      name: parallelTrunkLabel(p.edges),
      path: "",
      edges: p.edges,
    });
  }
  return result;
}

/// One trunk stub's length: how far the gather bar sits off the consumer wall.
/// Deliberately *inside* ELK's `elk.spacing.edgeNode` channel (12px) so the bar
/// never lies along other edges' vertical runs next to the box.
const TRUNK_STUB = 8;

/// Consumer-side fan-out geometry for a trunk (#117): a vertical gather bar one
/// stub-length off the pins' wall (`dir` = +1 off an east wall, -1 west) and a
/// horizontal stub per member pin. No separate joint: the trunk edge is
/// anchored at one of these pins, so its final approach crosses the bar inside
/// the bar's y-span.
export function gatherBar(pins: Pt[], dir: 1 | -1): { bar: [Pt, Pt]; stubs: [Pt, Pt][] } {
  const x = pins[0].x + TRUNK_STUB * dir;
  const ys = pins.map((p) => p.y);
  return {
    bar: [
      { x, y: Math.min(...ys) },
      { x, y: Math.max(...ys) },
    ],
    stubs: pins.map((p) => [p, { x, y: p.y }]),
  };
}

/// The elkjs instance, built on first use and reused after (#264).
///
/// Everything here is imported *lazily* and for a reason: Vite's `?worker`
/// module is a `class extends Worker`, which needs `Worker` to exist when the
/// class is defined, and elk-api spawns its worker inside the constructor. A
/// static import of either therefore throws at module load anywhere without
/// `Worker` — which took out all of `elk.test.ts` at collection time, not just
/// the one test that lays a graph out.
export interface ElkRunner {
  layout(g: unknown): Promise<unknown>;
  terminateWorker?(): void;
}

type ElkFactory = () => Promise<ElkRunner>;

async function defaultElkFactory(): Promise<ElkRunner> {
  // Vitest's `node` environment has no `Worker`, so fall back to the
  // self-contained build, which runs the same GWT-compiled algorithm inline.
  // Gated on `!PROD` as well so Rollup drops this branch — and the 1.4 MB
  // bundled chunk with it — from the app build, where `Worker` always exists.
  if (!import.meta.env.PROD && typeof Worker === "undefined") {
    const { default: BundledELK } = await import("elkjs/lib/elk.bundled.js");
    const bundled = new BundledELK();
    // BundledELK inherits `terminateWorker()` from `ELK`, which throws because
    // its in-process `FakeWorker` has no `terminate()`. Omit it here so only
    // real Worker-backed instances terminate and respawn on cancel (#428).
    return { layout: (g) => bundled.layout(g as any) };
  }
  const [{ default: ELK }, { default: ElkWorker }] = await Promise.all([
    import("elkjs/lib/elk-api.js"),
    import("elkjs/lib/elk-worker.min.js?worker"),
  ]);
  return new ELK({ workerFactory: () => new ElkWorker() });
}

let elkFactory: ElkFactory = defaultElkFactory;
let elkInstance: Promise<ElkRunner> | null = null;
let activeLayout: { cancel: () => void } | null = null;

function getElk(): Promise<ElkRunner> {
  if (!elkInstance) {
    const p = elkFactory().catch((err) => {
      if (elkInstance === p) elkInstance = null;
      throw err;
    });
    elkInstance = p;
  }
  return elkInstance;
}

/**
 * Cancel any in-flight ELK layout (#428).
 *
 * When a layout is running in a Web Worker, terminating the worker immediately
 * stops the abandoned job instead of letting it head-of-line block subsequent
 * navigations; the next `layout()` call spawns a fresh worker. The superseded
 * `layout()` promise resolves to `null`.
 */
export function cancelLayout(): void {
  activeLayout?.cancel();
}

/** Test-only hook for injecting a fake worker-backed ELK runner. */
export function _setElkFactoryForTest(factory: ElkFactory | null): void {
  cancelLayout();
  elkInstance = null;
  elkFactory = factory ?? defaultElkFactory;
}

/// Lay out a SchematicGraph; returns the ELK graph with x/y/edge sections, or
/// `null` if cancelled / superseded by a newer `layout()` or `cancelLayout()`
/// call (#428).
///
/// The work happens off the UI thread, so callers must expect a real await here
/// — a scope changed mid-layout cancels the old worker and still guards with a
/// generation token so stale work can never draw over newer state.
export async function layout(graph: SchematicGraph, opts: LayoutOpts = {}): Promise<any> {
  cancelLayout();
  let cancelled = false;
  let settleCancel: (() => void) | null = null;
  let inFlightRunner: ElkRunner | null = null;
  let inFlightPromise: Promise<ElkRunner> | null = null;
  const token = {
    cancel() {
      if (cancelled) return;
      cancelled = true;
      if (activeLayout === token) activeLayout = null;
      if (inFlightRunner?.terminateWorker) {
        inFlightRunner.terminateWorker();
        if (elkInstance === inFlightPromise) elkInstance = null;
      }
      settleCancel?.();
    },
  };
  activeLayout = token;
  const elkGraph = toElk(graph, opts);
  const p = getElk();
  const elk = await p;
  if (cancelled) return null;
  inFlightRunner = elk;
  inFlightPromise = p;
  try {
    return await new Promise<any>((resolve, reject) => {
      settleCancel = () => resolve(null);
      elk.layout(elkGraph as any).then(
        (laid) => resolve(cancelled ? null : laid),
        (err) => {
          if (cancelled) resolve(null);
          else reject(err);
        },
      );
    });
  } finally {
    if (activeLayout === token) activeLayout = null;
  }
}

/// Zoom factor that fits a laid-out graph (`baseW`x`baseH`) inside a pane
/// (`paneW`x`paneH`), clamped to <= `maxZoom`. The default cap of 1 keeps small
/// scopes at natural size on drill-in; an explicit fit (#114) passes a higher
/// cap so the schematic fills a pane larger than the graph. Returns 1 when the
/// pane is unmeasurable (e.g. a hidden or not-yet-laid-out host reports 0) to
/// avoid div-by-zero.
export function fitZoom(
  baseW: number,
  baseH: number,
  paneW: number,
  paneH: number,
  maxZoom = 1,
): number {
  if (baseW <= 0 || baseH <= 0 || paneW <= 0 || paneH <= 0) return 1;
  return Math.min(maxZoom, paneW / baseW, paneH / baseH);
}

// --- keeping a traced pin in place (#347) ----------------------------------

/// A pin of a laid-out graph, in drawing coordinates, with the signal it carries.
export interface PinPoint extends Pt {
  path: string;
}

/// Every pin that carries a signal, keyed by its box, wall and signal path. The
/// pin id is no key: a trace mints those anew on each call, so the same id is
/// another pin in the next drawing.
export function pinPoints(laid: any, graph: SchematicGraph): Map<string, PinPoint> {
  const portById = new Map(graph.nodes.flatMap((n) => n.ports).map((p) => [portId(p.id), p]));
  const pins = new Map<string, PinPoint>();
  const walk = (box: any, dx: number, dy: number) => {
    for (const c of box.children ?? []) {
      const x = dx + (c.x ?? 0);
      const y = dy + (c.y ?? 0);
      for (const q of c.ports ?? []) {
        const p = portById.get(q.id);
        if (!p?.path) continue;
        pins.set(`${c.id} ${p.side} ${p.path}`, {
          x: x + (q.x ?? 0),
          y: y + (q.y ?? 0),
          path: p.path,
        });
      }
      walk(c, x, y);
    }
  };
  walk(laid, 0, 0);
  return pins;
}

/// Key of the pin closest to `at`, of those `among` accepts.
export function nearestPin(
  pins: Map<string, PinPoint>,
  at: Pt,
  among: (key: string, pin: PinPoint) => boolean = () => true,
): string | undefined {
  let best: string | undefined;
  let bestDist = Infinity;
  for (const [key, p] of pins) {
    const dist = Math.hypot(p.x - at.x, p.y - at.y);
    if (dist < bestDist && among(key, p)) [bestDist, best] = [dist, key];
  }
  return best;
}

/// How to show a drawing `size` long with its point `offset` at the start of a
/// pane `pane` long; all in pixels, along one axis. Scrolling alone can't do that
/// past the drawing's ends, so `lead` and `trail` are the empty room to add there.
/// `lead` also takes up the fraction, because a scroll position is a whole pixel.
/// A pane that would show nothing but room is brought back to the drawing.
export function paneAxis(
  offset: number,
  size: number,
  pane: number,
): { scroll: number; lead: number; trail: number } {
  if (offset <= -pane || offset >= size) {
    offset = Math.min(Math.max(offset, 0), Math.max(size - pane, 0));
  }
  const scroll = Math.max(Math.ceil(offset), 0);
  const lead = scroll - offset;
  const trail = scroll > 0 ? Math.max(scroll + pane - lead - size, 0) : 0;
  return { scroll, lead, trail };
}

// --- wire-label placement --------------------------------------------------

/**
 * What a tie value adds to a wire's label (#298): `" = 1'b0"`, or `""` when the
 * net is computed.
 *
 * The single place a net name and its value are joined. `toElk` appends it so ELK
 * reserves the full width, and the renderer splits it back off the same way to
 * style the value — so the two can never disagree about where the name ends.
 */
export function tieSuffix(constant?: string): string {
  return constant ? ` = ${constant}` : "";
}

/**
 * Display text for a schematic wire (or collapsed bundle trunk), shared between
 * `toElk` and the renderer (#428) so non-representative fan-out edges still
 * contribute their routed segments to the single `<text>` wire label.
 */
export function edgeLabelText(e: SchEdge, trunk?: TrunkGroup): string | undefined {
  if (trunk) return trunk.name || undefined;
  return e.net === undefined ? undefined : e.net + tieSuffix(e.constant);
}

/** Label-deduplication key shared by `toElk` (#428) and `renderSchematic` (#355). */
export function edgeLabelKey(netPath: string | undefined, text: string): string {
  return `${netPath} ${text}`;
}

export interface Pt {
  x: number;
  y: number;
}
/// A viewport rectangle in base (pre-zoom) coordinates.
export interface VRect {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
}
export interface LabelPlacement {
  x: number;
  y: number;
  /// Degrees to rotate the label about (x, y); 0 for a horizontal segment.
  rotate: number;
  anchor: string;
  baseline: string;
}

/// Where a net label sits on a wire segment `a`–`b`: centred on the segment,
/// nudged just above a horizontal wire, and rotated 90° to read *along* a
/// vertical wire instead of across it (#27).
export function wireLabelPlacement(a: Pt, b: Pt): LabelPlacement {
  const horizontal = Math.abs(a.x - b.x) >= Math.abs(a.y - b.y);
  const x = (a.x + b.x) / 2;
  const y = (a.y + b.y) / 2;
  return horizontal
    ? { x, y: y - 3, rotate: 0, anchor: "middle", baseline: "auto" }
    : { x, y, rotate: 90, anchor: "middle", baseline: "middle" };
}

/// Clip segment `a`–`b` to rectangle `r` (Liang–Barsky); returns the visible
/// sub-segment, or `null` if the segment lies wholly outside. Used to keep a
/// wire's label anchored to the part of the wire currently on screen (#28).
export function clampSegmentToRect(a: Pt, b: Pt, r: VRect): [Pt, Pt] | null {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const p = [-dx, dx, -dy, dy];
  const q = [a.x - r.x0, r.x1 - a.x, a.y - r.y0, r.y1 - a.y];
  let t0 = 0;
  let t1 = 1;
  for (let i = 0; i < 4; i++) {
    if (p[i] === 0) {
      if (q[i] < 0) return null; // parallel to this edge and outside it
    } else {
      const t = q[i] / p[i];
      if (p[i] < 0) {
        if (t > t1) return null;
        if (t > t0) t0 = t;
      } else {
        if (t < t0) return null;
        if (t < t1) t1 = t;
      }
    }
  }
  return [
    { x: a.x + t0 * dx, y: a.y + t0 * dy },
    { x: a.x + t1 * dx, y: a.y + t1 * dy },
  ];
}

/// Manhattan length of a segment. The metric `placeWireLabels` has always used
/// to pick "longest"; kept in one place so the live pick and the precomputed
/// off-screen fallback cannot disagree about which segment wins (#263).
function manhattan(a: Pt, b: Pt): number {
  return Math.abs(a.x - b.x) + Math.abs(a.y - b.y);
}

/// Bounding box of every segment of a net; `null` for an empty set.
export function segmentsAabb(segs: [Pt, Pt][]): VRect | null {
  if (!segs.length) return null;
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (const [a, b] of segs) {
    x0 = Math.min(x0, a.x, b.x);
    y0 = Math.min(y0, a.y, b.y);
    x1 = Math.max(x1, a.x, b.x);
    y1 = Math.max(y1, a.y, b.y);
  }
  return { x0, y0, x1, y1 };
}

/// The longest segment overall by Manhattan length — where a label parks when
/// its whole net is off-screen. Ties keep the first, matching the original loop.
export function longestSegment(segs: [Pt, Pt][]): [Pt, Pt] | null {
  let best: [Pt, Pt] | null = null;
  let bestLen = -1;
  for (const seg of segs) {
    const len = manhattan(seg[0], seg[1]);
    if (len > bestLen) [bestLen, best] = [len, seg];
  }
  return best;
}

/// Do two rectangles overlap? **Inclusive** on the boundary, because
/// `clampSegmentToRect` keeps a segment lying exactly on the viewport edge —
/// an exclusive test here would reject a label the full clip would have placed.
export function rectsIntersect(a: VRect, b: VRect): boolean {
  return a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1;
}

/// A label's pan-invariant geometry, computed once per render (#263). Both
/// fields depend only on the laid-out wire, so recomputing them per scroll
/// event — as `placeWireLabels` used to — is pure waste.
export interface LabelGeom {
  /// Bounding box of every segment, for the cheap off-screen reject.
  aabb: VRect | null;
  /// The segment an off-screen label parks on.
  fallback: [Pt, Pt] | null;
}

export function labelGeometry(segs: [Pt, Pt][]): LabelGeom {
  return { aabb: segmentsAabb(segs), fallback: longestSegment(segs) };
}

/// Where a net's label belongs for the current viewport: centred on the longest
/// *visible* part of the wire, or parked on `geom.fallback` when the net is
/// wholly off-screen. Equivalent to the two-pass loop this replaced (#263) —
/// the AABB test only skips a per-segment clip that could not have matched.
export function chooseLabelSegment(
  segs: [Pt, Pt][],
  view: VRect,
  geom: LabelGeom,
): LabelPlacement | null {
  let best: [Pt, Pt] | null = null;
  if (geom.aabb && rectsIntersect(geom.aabb, view)) {
    let bestLen = -1;
    for (const [a, b] of segs) {
      const vis = clampSegmentToRect(a, b, view);
      if (!vis) continue;
      const len = manhattan(vis[0], vis[1]);
      if (len > bestLen) [bestLen, best] = [len, vis];
    }
  }
  best ??= geom.fallback;
  return best ? wireLabelPlacement(best[0], best[1]) : null;
}

/// Has a label's placement actually moved? Guards the 4–6 `setAttribute` calls
/// per label: writing an unchanged value still dirties layout, which is what
/// made the next pan's viewport read force a re-layout (#263).
export function placementsEqual(a: LabelPlacement | null, b: LabelPlacement): boolean {
  return (
    a !== null &&
    a.x === b.x &&
    a.y === b.y &&
    a.rotate === b.rotate &&
    a.anchor === b.anchor &&
    a.baseline === b.baseline
  );
}
