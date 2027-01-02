// @vitest-environment happy-dom
//
// Per-design state across a load (#325). The bug lived in the wiring — a cache nothing
// cleared, and fetches that outlive the design they were made for — so this boots the
// real main.ts against the real index.html, with only the Tauri transport faked.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import html from "../index.html?raw";
import type {
  BitSlice,
  Loaded,
  MarkerValue,
  NodeRef,
  ProbeResponse,
  SignalQuery,
  SignalValues,
  SourceFile,
} from "./types";
import { buildSegments, encodeSignalWindow, isDigital, nearestEdge, sliceValues } from "./wave";

const api = vi.hoisted(() => ({
  loadDesign: vi.fn(),
  elaborateAndLoad: vi.fn(),
  forkSession: vi.fn(),
  loadTrace: vi.fn(),
  unloadDesign: vi.fn(),
  hierarchyTree: vi.fn(),
  scopeSignals: vi.fn(),
  scopeGraph: vi.fn(),
  traceGraph: vi.fn(),
  traceTimescale: vi.fn(),
  traceMaxTime: vi.fn(),
  sourceFiles: vi.fn(),
  sourceText: vi.fn(),
  nameRefs: vi.fn(),
  probeNode: vi.fn(),
  probeSource: vi.fn(),
  signalValues: vi.fn(),
  signalWindow: vi.fn(),
  valuesAt: vi.fn(),
  nearestEdge: vi.fn(),
  unloadSignals: vi.fn(),
  startupArgs: vi.fn(),
}));
vi.mock("./api", () => ({ api }));

// The windows a pop-out creates, and the file picker "Load trace…" opens.
const windows = vi.hoisted(() => ({
  opened: vi.fn(),
  listeners: new Map<string, () => void>(),
}));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    static getAll = async () => [];
    label: string;
    constructor(label: string, opts: { url: string }) {
      this.label = label;
      windows.opened(label, opts.url);
    }
    once = async (event: string, cb: () => void) => {
      windows.listeners.set(`${this.label}:${event}`, cb);
      return () => {};
    };
  },
}));
const dialog = vi.hoisted(() => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => dialog);

// happy-dom has no layout, so main.ts's resize watcher has nothing to observe.
vi.stubGlobal(
  "ResizeObserver",
  class {
    observe() {}
    unobserve() {}
    disconnect() {}
  },
);

const raf = globalThis.requestAnimationFrame;
const $ = (id: string) => document.getElementById(id)!;
const flush = () => new Promise((r) => setTimeout(r, 0));
const frame = () => new Promise((r) => requestAnimationFrame(r));
const shown = (pane: string) =>
  [...$(pane).querySelectorAll(".line")].map((l) =>
    l.textContent!.slice(l.querySelector(".ln")!.textContent!.length),
  );

const storage = localStorage;
/** A storage that is full: happy-dom's own can't be spied on. */
const failWrites = () => {
  const full = {
    getItem: () => null,
    removeItem: () => {},
    setItem: () => {
      throw new Error("quota exceeded");
    },
  };
  vi.stubGlobal("localStorage", full);
};

/** A promise settled by hand, for holding a backend call open across a load. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => ([resolve, reject] = [res, rej]));
  return { promise, resolve, reject };
}

const node = (path: string): NodeRef => ({ id: 1, path, kind: "Net" });
const probe = (file: number, path = "top.s", alternatives: NodeRef[] = []) =>
  ({
    anchor: node(path),
    source: { file, line: 1 },
    wave: { in_trace: false },
    alternatives,
  }) as unknown as ProbeResponse;

let bus: typeof import("./bus");
const showInSource = async (resp: ProbeResponse) => {
  await bus.publish(bus.crossProbeSelection(resp, ["source"]));
  await flush();
};
const showInSchematic = async (resp: ProbeResponse) => {
  await bus.publish(bus.crossProbeSelection(resp, ["schematic"]));
  await flush();
};

async function load() {
  $("load").click();
  await vi.waitFor(() => expect(($("load") as HTMLButtonElement).disabled).toBe(false));
}

/** Have the browser find the caret at `offset` in `node`, wherever the mouse is. */
function caretAt(node: Node, offset: number) {
  (document as unknown as { caretRangeFromPoint: unknown }).caretRangeFromPoint = () => {
    const range = document.createRange();
    range.setStart(node, offset);
    return range;
  };
}

/** Right-click the first character of a pane's first line (or the bare pane, if empty). */
async function rightClick(pane: string) {
  const line = $(pane).querySelector(".line");
  caretAt(line?.childNodes[1] ?? $(pane), 0);
  (line ?? $(pane)).dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
  await flush();
}

const loaded = (errors = 0, messages = ""): Loaded => ({ top: "top", errors, messages });

const menuOpen = () => expect($("ctxmenu").style.display).toBe("block");

let files: SourceFile[];
let texts: Record<number, string>;

beforeEach(async () => {
  vi.resetAllMocks();
  windows.listeners.clear();
  files = [{ id: 0, path: "top.sv", language: "systemverilog" }];
  texts = { 0: "module old;" };
  api.loadDesign.mockResolvedValue(loaded());
  api.elaborateAndLoad.mockResolvedValue(loaded());
  api.forkSession.mockResolvedValue(loaded());
  api.unloadDesign.mockResolvedValue(undefined);
  api.hierarchyTree.mockImplementation(async (path: string) => ({
    label: path,
    path,
    expandable: false,
    children: [],
  }));
  api.scopeSignals.mockResolvedValue([]);
  api.scopeGraph.mockImplementation(async (root: string) => ({ root, nodes: [], edges: [] }));
  api.traceGraph.mockResolvedValue({ root: "top", nodes: [], edges: [] });
  api.traceTimescale.mockResolvedValue(null);
  api.traceMaxTime.mockResolvedValue("0");
  api.signalWindow.mockImplementation(async () => encodeMockWindow({ kind: "bits", times: [], values: [] }, 0, 1, 800));
  api.valuesAt.mockImplementation(async (queries: SignalQuery[]) =>
    queries.map(() => ({ kind: "bits", value: "" }) as MarkerValue),
  );
  api.nearestEdge.mockResolvedValue(null);
  api.sourceFiles.mockImplementation(async () => files);
  api.sourceText.mockImplementation(async (file: number) => texts[file]);
  api.nameRefs.mockResolvedValue([]);
  api.startupArgs.mockResolvedValue(null);

  vi.stubGlobal("localStorage", storage);
  storage.clear();
  await bootPage();
  ($("load-mode") as HTMLSelectElement).value = "model";
  await load();
  expect($("status-log").querySelector(".log-error")).toBeNull();
});

// What the current window listens to on the document, which all of them share here.
let listeners: Parameters<Document["addEventListener"]>[] = [];
const listen = document.addEventListener.bind(document);
document.addEventListener = (...args: Parameters<Document["addEventListener"]>) => {
  listeners.push(args);
  listen(...args);
};

/** Open index.html as a window of its own; `url` is how a pop-out is told its pane. */
async function bootPage(url = "index.html") {
  history.replaceState(null, "", url);
  document.body.className = "";
  document.body.innerHTML = html.replace(/^[\s\S]*<body[^>]*>|<script[\s\S]*$/g, "");
  // Each window gets its own main.ts, and must not be helped by the last one's listeners.
  for (const args of listeners) document.removeEventListener(...args);
  listeners = [];
  vi.resetModules();
  await import("./main");
  bus = await import("./bus");
  document.dispatchEvent(new Event("DOMContentLoaded"));
  await flush();
}

describe("jumping within a source file (#359)", () => {
  const at = (line: number, end_line?: number, file = 0) =>
    ({ ...probe(file), source: { file, line, end_line } }) as unknown as ProbeResponse;
  const lines = () => [...$("source").querySelectorAll<HTMLElement>(".line")];
  const lit = () => lines().flatMap((l, i) => (l.classList.contains("hl") ? [i + 1] : []));

  beforeEach(() => {
    texts = { 0: "module a;\nwire x;\nwire y;\nendmodule", 1: "module b;" };
  });

  it("moves the highlight and keeps the lines", async () => {
    await showInSource(at(1, 4));
    expect(lit()).toEqual([1, 2, 3, 4]);
    const first = lines();
    await showInSource(at(2));
    expect(lit()).toEqual([2]);
    lines()[3].click();
    expect(lit()).toEqual([4]);
    await showInSource(at(3));
    expect(lit()).toEqual([3]);
    lines().forEach((l, i) => expect(l).toBe(first[i]));
  });

  it("shows another file, and the first one again", async () => {
    await showInSource(at(2));
    await showInSource(at(1, undefined, 1));
    expect(shown("source")).toEqual(["module b;"]);
    await showInSource(at(3));
    expect(shown("source")).toHaveLength(4);
    expect(lit()).toEqual([3]);
  });

  it("redraws when the name colours are switched", async () => {
    api.nameRefs.mockResolvedValue([{ line: 2, col: 6, len: 1, cls: "signal" }]);
    await showInSource(at(2));
    const coloured = () => $("source").querySelectorAll(".tok-name-signal").length;
    const box = $("set-semantic-names") as HTMLInputElement;
    const before = coloured();
    box.click();
    expect(coloured()).toBe(1 - before);
    expect(lit()).toEqual([2]);
    box.click();
    expect(coloured()).toBe(before);
  });
});

describe("loading a design over another (#325)", () => {
  it("shows the file's new text on the next source jump", async () => {
    await showInSource(probe(0));
    expect(shown("source")).toEqual(["module old;"]);

    texts[0] = "// a comment\nmodule new;";
    await load();
    await showInSource(probe(0));
    expect(shown("source")).toEqual(["// a comment", "module new;"]);
  });

  it("leaves no old text to read or right-click", async () => {
    await showInSource(probe(0, "top.s", [node("top.other")]));
    expect($("picker").style.display).toBe("block");

    await load();
    expect(shown("source")).toEqual([]);
    expect($("picker").style.display).toBe("none");
    await rightClick("source");
    expect(api.probeSource).not.toHaveBeenCalled();
  });

  it.each([
    ["sourceText", "module old;"],
    ["nameRefs", []],
  ] as const)("drops a source jump whose %s the load overtook", async (call, reply) => {
    const slow = deferred<unknown>();
    api[call].mockReturnValueOnce(slow.promise);
    await showInSource(probe(0, "top.s", [node("top.other")]));

    texts[0] = "module new;";
    await load();
    slow.resolve(reply);
    await flush();
    expect(shown("source")).toEqual([]);
    expect($("picker").style.display).not.toBe("block");

    await showInSource(probe(0));
    expect(shown("source")).toEqual(["module new;"]);
  });

  it.each(["source", "csrc"])("drops a right-click in #%s the load overtook", async (pane) => {
    files = [...files, { id: 1, path: "foo.cpp", language: "cpp" }];
    texts[1] = "int old;";
    await load(); // fills the C pane
    await showInSource(probe(0));
    // One that opens, so building a menu (it looks up the pop-out windows) is known to
    // fit in the wait below.
    api.probeSource.mockResolvedValueOnce(probe(0));
    await rightClick(pane);
    await vi.waitFor(menuOpen);

    const slow = deferred<ProbeResponse>();
    api.probeSource.mockReturnValueOnce(slow.promise);
    await rightClick(pane);
    await load(); // the click on Load dismisses the first menu
    slow.resolve(probe(0));
    await new Promise((r) => setTimeout(r, 50));
    expect($("ctxmenu").style.display).toBe("none");
  });

  it("drops a C-to-RTL click the load overtook", async () => {
    files = [...files, { id: 1, path: "foo.cpp", language: "cpp" }];
    texts[1] = "int old;";
    await load();
    const slow = deferred<ProbeResponse>();
    api.probeSource.mockReturnValueOnce(slow.promise);
    await rightClick("csrc"); // stubs the caret; its own probe is not under test
    api.probeSource.mockReturnValueOnce(slow.promise);
    $("csrc").querySelector<HTMLElement>(".line")!.click();
    expect(api.probeSource).toHaveBeenCalledTimes(2);

    await load();
    slow.resolve(probe(0));
    await flush();
    expect(shown("source")).toEqual([]);
  });

  it("closes a menu opened on the old text", async () => {
    await showInSource(probe(0));
    api.probeSource.mockResolvedValue(probe(0));
    // Opened while the load is running: the click on Load has already dismissed menus.
    const slow = deferred<Loaded>();
    api.loadDesign.mockReturnValueOnce(slow.promise);
    $("load").click();
    await rightClick("source");
    await vi.waitFor(menuOpen);

    slow.resolve(loaded());
    await flush();
    expect($("ctxmenu").style.display).toBe("none");
  });

  it("keeps the old design usable when the load fails", async () => {
    await showInSource(probe(0));
    api.loadDesign.mockRejectedValueOnce("no such model");
    await load();
    // The backend replaces its session only on success, so the old one still answers.
    expect(shown("source")).toEqual(["module old;"]);
    await rightClick("source");
    expect(api.probeSource).toHaveBeenCalledWith(0, 1, 1, "top");
  });

  it("re-reads the C/C++ pane, and closes it for a design without C sources", async () => {
    files = [...files, { id: 1, path: "foo.cpp", language: "cpp" }];
    texts[1] = "int old;";
    await load();
    expect(shown("csrc")).toEqual(["int old;"]);

    texts[1] = "int new_;";
    await load();
    expect(shown("csrc")).toEqual(["int new_;"]);

    document.querySelector<HTMLElement>('.tab[data-panel="csrc-pane"]')!.click();
    files = files.slice(0, 1);
    await load();
    expect(shown("csrc")).toEqual([]);
    expect($("csrc-pane").classList.contains("active")).toBe(false);
    await rightClick("csrc");
    expect(api.probeSource).not.toHaveBeenCalled();
  });

  it("does not carry the selection over to a node that reuses its id", async () => {
    const nodes = [
      { id: 7, kind: "Instance", label: "u", path: "top.u", expandable: true, ports: [] },
    ];
    api.scopeGraph.mockImplementation(async (root: string) => ({ root, nodes, edges: [] }));
    await load();
    const box = () => $("schematic").querySelector<SVGElement>('[data-node-id="7"]');
    await vi.waitFor(() => expect(box()).not.toBeNull());
    box()!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect($("schematic").querySelector(".sel")).not.toBeNull();

    await load();
    await vi.waitFor(() => expect(box()).not.toBeNull());
    expect($("schematic").querySelector(".sel")).toBeNull();
  });

  it("labels a memory with its depth and word width (#346)", async () => {
    const ports = [
      { id: 71, name: "rs1", side: "west", role: "addr", width: "[4:0]" },
      { id: 72, name: "rd", side: "west", role: "din", width: "[7:0]" },
    ];
    const ram = { id: 7, kind: "Memory", label: "regs", path: "top.regs", expandable: false, ports };
    const nodes = [{ ...ram, memDepth: 32, memWidth: 64 }];
    api.scopeGraph.mockImplementation(async (root: string) => ({ root, nodes, edges: [] }));
    await load();
    const size = () => $("schematic").querySelector(".box-sublabel")?.textContent;
    await vi.waitFor(() => expect(size()).toBe("32×64"));
  });

  it("does not replay the previous design's trace steps", async () => {
    $("mode-trace").click();
    await showInSchematic(probe(0, "top.s"));
    expect(api.traceGraph).toHaveBeenCalledOnce();

    await load();
    $("mode-trace").click();
    await flush();
    expect(api.traceGraph).toHaveBeenCalledOnce();
    expect($("schematic").textContent).toMatch(/^Trace mode/);
  });

  it("drops a trace the load overtook", async () => {
    $("mode-trace").click();
    const slow = deferred<unknown>();
    api.traceGraph.mockReturnValueOnce(slow.promise);
    await showInSchematic(probe(0, "top.s"));

    await load();
    $("schematic").textContent = "new design";
    slow.resolve({ root: "top", nodes: [], edges: [] });
    await flush();
    expect($("schematic").textContent).toBe("new design");
  });
});

/** A box with the signals it reads and the one it drives. Pin ids are new on every call. */
let pinId = 0;
const logicBox = (id: number, reads: string[], drives?: string) => ({
  id,
  kind: "Comb",
  label: `b${id}`,
  path: `top.b${id}`,
  expandable: false,
  ports: [...reads.map((p) => [p, "west"]), ...(drives ? [[drives, "east"]] : [])].map(
    ([path, side]) => ({ id: ++pinId, name: path.split(".").pop(), side, path }),
  ),
});
/** The boxes with every signal wired from the box that drives it to those that read it. */
const wired = (boxes: ReturnType<typeof logicBox>[], more = {}) => {
  const pins = boxes.flatMap((b) => b.ports);
  const edges = pins
    .filter((p) => p.side === "east")
    .flatMap((from) =>
      pins
        .filter((p) => p.side === "west" && p.path === from.path)
        .map((to) => ({ source: from.id, target: to.id, net: from.name, net_path: from.path })),
    )
    .map((e, id) => ({ id, ...e }));
  return { root: "top", nodes: boxes, edges, ...more };
};
const drawn = () => vi.waitFor(() => expect($("schematic").querySelector("svg")).not.toBeNull());
const labels = () => [...$("schematic").querySelectorAll<SVGElement>(".wire-label")];

describe("moving between scopes (#354)", () => {
  // `top` holds u and v, and each of these an x. The more boxes, the smaller the fit.
  const box = (path: string, i: number) => ({
    id: i + 10,
    kind: "Instance",
    label: path.split(".").pop(),
    path,
    expandable: true,
    ports: [],
  });
  const scopes: Record<string, string[]> = {
    top: ["top.u", "top.v", "top.a", "top.b", "top.c", "top.d", "top.e"],
    "top.u": ["top.u.x", "top.u.y", "top.u.z"],
    "top.v": ["top.v.x"],
  };
  const graph = (root: string) => ({ root, nodes: scopes[root].map(box), edges: [] });
  const notFound = (path: string) => `scope not found: ${path}`;

  beforeEach(async () => {
    sizeCanvas();
    api.hierarchyTree.mockImplementation(async (path: string) => ({
      label: path,
      path,
      expandable: true,
      children: scopes[path].map((c) => ({ label: c, path: c, expandable: false, children: [] })),
    }));
    api.scopeGraph.mockImplementation(async (path: string) => {
      if (!(path in scopes)) throw notFound(path);
      return graph(path);
    });
    api.traceGraph.mockImplementation(async () => graph("top.v"));
    await load();
    $("show-schematic").click();
    await settled("top");
  });

  /** Give the canvas a size, but none while its tab is hidden. */
  const sizeCanvas = () => {
    const active = () => $("schematic-pane").classList.contains("active");
    for (const [side, px] of [["Width", 300], ["Height", 100]] as const)
      for (const name of [`client${side}`, `offset${side}`])
        Object.defineProperty($("schematic"), name, { get: () => (active() ? px : 0) });
  };
  const boxes = () =>
    [...$("schematic").querySelectorAll(".box-label")].map((l) => l.textContent!.replace(" ▸", ""));
  const crumbs = () => $("breadcrumb").textContent;
  const marked = () => $("hierarchy").querySelector(".tnode.sel .tlabel")?.textContent;
  const zoomed = () => $("zoom-reset").textContent;
  const errors = () =>
    [...$("status-log").querySelectorAll(".log-error .log-msg")].map((m) => m.textContent);
  /** Wait until the scope `path` is drawn, and nothing but it. */
  const settled = (path: string) =>
    vi.waitFor(() => expect(boxes()).toEqual(scopes[path].map((c) => c.split(".").pop())));

  // The ways to go somewhere else.
  const tree = (path: string) => void bus.publish(bus.scopeSelection(path));
  const drill = (label: string) =>
    [...$("schematic").querySelectorAll(".box-label")]
      .find((l) => l.textContent === `${label} ▸`)!
      .dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
  const crumb = (i: number) => $("breadcrumb").querySelectorAll<HTMLElement>("span")[i].click();
  const show = (path: string) =>
    void bus.publish(bus.crossProbeSelection(probe(0, path), ["schematic"]));
  const trace = async () => {
    $("mode-trace").click();
    show("top.s");
    await settled("top.v");
    expect(crumbs()).toMatch(/^Trace:/);
  };

  describe("a move that fails", () => {
    it.each([
      ["a tree click", () => tree("top.gone"), "could not show gone: scope not found: top.gone"],
      ["a box drill", () => drill("x"), "could not show x: scope not found: top.u.x"],
      ["a breadcrumb click", () => crumb(0), "could not show top: no answer"],
      ["Show in schematic", () => show("top.s"), "could not show top.s: no answer"],
      ["the gate-level setting", () => $("set-gate-level").click(), "could not show u: no answer"],
    ])("is logged and changes nothing: %s", async (_, move, message) => {
      tree("top.u");
      await settled("top.u");
      if (message.endsWith("no answer")) api.scopeGraph.mockRejectedValue("no answer");
      move();
      await vi.waitFor(() => expect(errors()).toEqual([message]));
      expect(crumbs()).toBe("top / u");
      expect(marked()).toBe("top.u");
      await settled("top.u");
      expect(errors()).toEqual([message]);

      // The next move starts from there, too.
      api.scopeGraph.mockResolvedValue(graph("top.v"));
      drill("y");
      await settled("top.v");
      expect(crumbs()).toBe("top / u / y");
    });

    it.each([
      ["a tree click", () => tree("top.gone")],
      [
        "the Hierarchy button",
        () => {
          api.scopeGraph.mockRejectedValue("no answer");
          $("mode-hier").click();
        },
      ],
    ])("leaves a trace as it was: %s", async (_, move) => {
      await trace();
      const before = crumbs();
      move();
      await vi.waitFor(() => expect(errors()).toHaveLength(1));
      expect(crumbs()).toBe(before);
      expect($("mode-trace").classList.contains("active")).toBe(true);
      await settled("top.v");
    });

    it("says so when the layout fails", async () => {
      api.scopeGraph.mockResolvedValueOnce({ ...graph("top.u"), nodes: [{ id: 1 }] });
      tree("top.u");
      await vi.waitFor(() => expect(errors()).toHaveLength(1));
      expect(errors()[0]).toMatch(/^could not show u: /);
    });
  });

  it("marks the scope opened by Show in schematic in the tree", async () => {
    show("top.v.x"); // not a scope: opens the one around it
    await settled("top.v");
    expect(marked()).toBe("top.v");
    expect(crumbs()).toBe("top / v");
  });

  it.each([
    ["a tree click", () => tree("top.v")],
    ["Show in schematic", () => show("top.v")],
  ])("lists the new scope's signals in an open search after %s", async (_, move) => {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "a" }));
    await vi.waitFor(() => expect(api.scopeSignals.mock.lastCall![0]).toBe("top"));
    move();
    await vi.waitFor(() => expect(api.scopeSignals.mock.lastCall![0]).toBe("top.v"));
  });

  describe("coming back to a scope", () => {
    const hideSchematic = () =>
      document.querySelector<HTMLElement>('.tab[data-panel="source-pane"]')!.click();
    const zoomIn = () => {
      const before = zoomed();
      $("zoom-in").click();
      expect(zoomed()).not.toBe(before);
      return zoomed();
    };

    it("restores its zoom after a trace", async () => {
      const zoom = zoomIn();
      await trace();
      zoomIn();
      $("mode-hier").click();
      await settled("top");
      expect(zoomed()).toBe(zoom);
    });

    it("fits it if it was never seen, as after a load with the tab hidden", async () => {
      const fitted = zoomed();
      expect(fitted).not.toBe("100%");
      hideSchematic();
      await load();
      await settled("top");
      tree("top.u");
      await settled("top.u");
      expect(zoomed()).not.toBe(fitted);
      crumb(0);
      await settled("top");
      expect(zoomed()).toBe(fitted);
    });

    it("restores the zoom it was left with before its tab was hidden", async () => {
      const zoom = zoomIn();
      hideSchematic();
      tree("top.u");
      await settled("top.u");
      crumb(0);
      await settled("top");
      expect(zoomed()).toBe(zoom);
    });

    it("does not give it the zoom of the scope before it", async () => {
      tree("top.v");
      await settled("top.v");
      const zoom = zoomIn();
      // Leave an uncached scope before it is drawn: the canvas is empty and the zoom still v's.
      tree("top.u");
      await vi.waitFor(() => expect($("schematic").childElementCount).toBe(0), { interval: 0 });
      tree("top.v");
      await settled("top.v");
      expect(zoomed()).toBe(zoom);
      tree("top.u");
      await settled("top.u");
      expect(zoomed()).not.toBe(zoom);
    });

    it("restores its zoom if the tab is hidden before the next scope is there", async () => {
      const zoom = zoomIn();
      $("schematic").scrollLeft = 60;
      const slow = deferred<unknown>();
      api.scopeGraph.mockReturnValueOnce(slow.promise);
      tree("top.u");
      hideSchematic();
      $("schematic").scrollLeft = 0; // as a browser says of a hidden pane
      slow.resolve(graph("top.u"));
      await settled("top.u");
      $("show-schematic").click();
      crumb(0);
      await settled("top");
      expect(zoomed()).toBe(zoom);
      expect($("schematic").scrollLeft).toBe(60);
    });

    it("restores its zoom if it was drawn again while its tab was hidden", async () => {
      const zoom = zoomIn();
      $("schematic").scrollLeft = 60;
      hideSchematic();
      $("schematic").scrollLeft = 0;
      $("set-gate-level").click();
      await vi.waitFor(() => expect($("schematic").childElementCount).toBe(0), { interval: 0 });
      await settled("top");
      $("schematic").scrollLeft = 0; // it could not be scrolled
      $("show-schematic").click();
      expect(zoomed()).toBe(zoom);
      expect($("schematic").scrollLeft).toBe(60);
    });

    it("fits it when its tab is shown while it is drawn again", async () => {
      const fitted = zoomed();
      hideSchematic();
      await load();
      await settled("top");
      expect(zoomed()).toBe("100%"); // nothing to fit it to
      $("set-gate-level").click();
      await vi.waitFor(() => expect($("schematic").childElementCount).toBe(0), { interval: 0 });
      $("show-schematic").click();
      await settled("top");
      expect(zoomed()).toBe(fitted);
    });
  });

  describe("two moves at once", () => {
    // Each starts at `top`; the first is answered only after the second.
    const second = [
      { then: "a tree click", next: () => tree("top.v"), to: "top.v", bar: "top / v" },
      { then: "a box drill", next: () => drill("v"), to: "top.v", bar: "top / v" },
      { then: "a breadcrumb click", next: () => crumb(0), to: "top", bar: "top" },
      { then: "Show in schematic", next: () => show("top.v.x"), to: "top.v", bar: "top / v" },
    ];
    const pairs = [
      { one: "a tree click", first: () => tree("top.u") },
      { one: "a box drill", first: () => drill("u") },
      { one: "Show in schematic", first: () => show("top.u") },
    ].flatMap((a) => second.map((b) => ({ ...a, ...b })));
    it.each(pairs)("shows the last one: $one, then $then", async ({ first, next, to, bar }) => {
      const slow = deferred<unknown>();
      api.scopeGraph.mockReturnValueOnce(slow.promise);
      first();
      next();
      await settled(to);
      slow.resolve(graph("top.u"));
      await flush();
      await settled(to);
      expect(crumbs()).toBe(bar);
      expect(marked()).toBe(to);
    });

    it("shows the last one when the first is answered first", async () => {
      const slow = [deferred<unknown>(), deferred<unknown>()];
      for (const s of slow) api.scopeGraph.mockReturnValueOnce(s.promise);
      drill("u");
      drill("v");
      slow[0].resolve(graph("top.u"));
      slow[1].resolve(graph("top.v"));
      await settled("top.v");
      expect(crumbs()).toBe("top / v");
    });

    it("shows a scope picked from the new tree while the rest of a load runs", async () => {
      const slow = deferred<unknown>();
      api.sourceFiles.mockReturnValueOnce(slow.promise);
      const calls = api.sourceFiles.mock.calls.length;
      $("load").click();
      await vi.waitFor(() => expect(api.sourceFiles.mock.calls.length).toBe(calls + 1));
      await settled("top");
      tree("top.u");
      await settled("top.u");
      slow.resolve([]);
      await vi.waitFor(() => expect(($("load") as HTMLButtonElement).disabled).toBe(false));
      await settled("top.u");
      expect(crumbs()).toBe("top / u");
    });

    it("does not complain about a first one that fails late", async () => {
      const slow = deferred<unknown>();
      api.scopeGraph.mockReturnValueOnce(slow.promise);
      show("top.gone.s");
      tree("top.v");
      await settled("top.v");
      const calls = api.scopeGraph.mock.calls.length;
      slow.reject(notFound("top.gone.s"));
      await flush();
      expect(errors()).toEqual([]);
      expect(crumbs()).toBe("top / v");
      expect(api.scopeGraph.mock.calls.length).toBe(calls); // it stops looking, too
    });

    it("shows a scope asked for while a trace was on its way", async () => {
      $("mode-trace").click();
      const slow = deferred<unknown>();
      api.traceGraph.mockReturnValueOnce(slow.promise);
      show("top.s");
      tree("top.u");
      await settled("top.u");
      slow.resolve(graph("top.v"));
      await flush();
      await settled("top.u");
      expect(crumbs()).toBe("top / u");
      expect($("mode-hier").classList.contains("active")).toBe(true);
    });

    it("shows the trace asked for while a scope was on its way", async () => {
      await trace();
      const slow = deferred<unknown>();
      api.scopeGraph.mockReturnValueOnce(slow.promise);
      $("mode-hier").click();
      $("mode-trace").click();
      slow.resolve(graph("top"));
      await flush();
      await settled("top.v");
      expect(crumbs()).toMatch(/^Trace:/);
    });

    it("does not draw a trace again that is already shown", async () => {
      await trace();
      const calls = api.traceGraph.mock.calls.length;
      $("mode-trace").click();
      await flush();
      expect(api.traceGraph.mock.calls).toHaveLength(calls);
      await settled("top.v");
    });

    it("shows no scope below the text of an empty trace", async () => {
      tree("top.u");
      await vi.waitFor(() => expect($("schematic").childElementCount).toBe(0), { interval: 0 });
      $("mode-trace").click();
      await new Promise((r) => setTimeout(r, 50)); // the layout ends
      expect($("schematic").textContent).toMatch(/^Trace mode/);
      expect($("schematic").childElementCount).toBe(0);
    });
  });

  describe("a new design", () => {
    const newDesign = { ...scopes };
    beforeEach(() => {
      for (const k of Object.keys(scopes)) delete scopes[k];
      Object.assign(scopes, { new_top: ["new_top.w"] });
      return () => {
        delete scopes.new_top;
        Object.assign(scopes, newDesign);
      };
    });

    it("is announced once it is loaded, and not when it fails to load", async () => {
      const heard: string[] = [];
      await bus.designLoaded.subscribe((top) => heard.push(top));
      api.loadDesign.mockRejectedValueOnce("no such model");
      await load();
      expect(heard).toEqual([]);
      api.loadDesign.mockResolvedValueOnce({ ...loaded(), top: "new_top" });
      await load();
      expect(heard).toEqual(["new_top"]);
    });

    it("is where a pop-out starts that was not listening yet, or is reloaded", async () => {
      Object.assign(scopes, newDesign);
      await trace();
      $("pop-schematic").click();
      await vi.waitFor(() => expect(windows.opened).toHaveBeenCalled());
      expect(localStorage.getItem("detach:schematic-1:scope")).toBe("top");
      api.loadDesign.mockResolvedValueOnce({ ...loaded(), top: "new_top" });
      await load();
      expect(localStorage.getItem("detach:schematic-1:scope")).toBe("new_top");
      expect(localStorage.getItem("detach:schematic-1:trace")).toBeNull();
    });

    it("takes the old drawing off the canvas, also when its top cannot be shown", async () => {
      Object.assign(scopes, newDesign);
      await trace();
      api.scopeGraph.mockRejectedValue("no answer");
      api.loadDesign.mockResolvedValueOnce({ ...loaded(), top: "new_top" });
      await load();
      expect(errors()).toEqual(["could not show new_top: no answer"]);
      expect($("schematic").childElementCount).toBe(0);
      expect(crumbs()).toBe("");
      $("pop-schematic").click(); // there is nothing to pop out
      await flush();
      expect(windows.opened).not.toHaveBeenCalled();
    });

    it("does not show a scope of the old one while its tree is fetched", async () => {
      const [scope, hierarchy] = [deferred<unknown>(), deferred<unknown>()];
      api.scopeGraph.mockReturnValueOnce(scope.promise);
      tree("top.u");
      api.hierarchyTree.mockReturnValueOnce(hierarchy.promise);
      api.loadDesign.mockResolvedValueOnce({ ...loaded(), top: "new_top" });
      $("load").click();
      await vi.waitFor(() => expect(api.hierarchyTree.mock.lastCall![0]).toBe("new_top"));
      scope.resolve({ root: "top.u", nodes: [box("top.u.old", 1)], edges: [] });
      await flush();
      expect(crumbs()).toBe("");
      hierarchy.resolve({ label: "new_top", path: "new_top", expandable: false, children: [] });
      await settled("new_top");
    });

    it("is fitted, whatever the zoom of a scope with the same path was", async () => {
      Object.assign(scopes, newDesign);
      const fitted = zoomed();
      $("zoom-in").click();
      tree("top.v");
      await settled("top.v");
      await load();
      await settled("top");
      expect(zoomed()).toBe(fitted);
    });

    describe("in a schematic pop-out", () => {
      const heardOf = (top: string) => void bus.designLoaded.publish(top);
      /** Boot a pop-out that shows `top.u` of the old design, or a trace from there. */
      async function enter(steps?: object[]) {
        Object.assign(scopes, newDesign);
        localStorage.setItem("detach:schematic-1:scope", "top.u");
        if (steps) localStorage.setItem("detach:schematic-1:trace", JSON.stringify({ steps }));
        await bootPage("index.html?pane=schematic&win=schematic-1");
        await settled(steps ? "top.v" : "top.u");
        sizeCanvas();
        for (const k of Object.keys(newDesign)) delete scopes[k];
      }

      it("replaces the old one", async () => {
        await enter();
        $("notice-list").append(document.createElement("div")); // about the old design
        heardOf("new_top");
        await settled("new_top");
        expect(crumbs()).toBe("new_top");
        expect($("notice-list").childElementCount).toBe(0);
        api.probeNode.mockResolvedValue(null);
        $("schematic")
          .querySelector(".box")!
          .dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
        await vi.waitFor(() => expect(api.probeNode).toHaveBeenCalled());
        expect(api.probeNode.mock.lastCall!.slice(0, 2)).toEqual(["new_top.w", "new_top"]);
      });

      it("ends a trace of the old one, which cannot be drawn again", async () => {
        await enter([{ path: "top.s", dir: "in" }]);
        heardOf("new_top");
        await settled("new_top");
        expect(crumbs()).toBe("new_top");
        api.traceGraph.mockClear();
        $("mode-trace").click();
        await flush();
        expect(api.traceGraph).not.toHaveBeenCalled();
        $("mode-hier").click();
        await settled("new_top");
      });

      it("wins over a move in the old one", async () => {
        await enter();
        const slow = deferred<unknown>();
        api.scopeGraph.mockReturnValueOnce(slow.promise);
        crumb(0);
        heardOf("new_top");
        await settled("new_top");
        slow.resolve({ root: "top", nodes: [box("top.old", 1)], edges: [] });
        await flush();
        await settled("new_top");
        expect(crumbs()).toBe("new_top");
      });

      it("goes from a trace to the scope it was popped out with", async () => {
        await enter([{ path: "top.s", dir: "in" }]);
        Object.assign(scopes, newDesign);
        $("mode-hier").click();
        await settled("top.u");
        expect(crumbs()).toBe("top / u");
      });
    });

    it("leaves a waveform pop-out alone, whose session is its own", async () => {
      localStorage.setItem(
        "detach:waveform-1:wave",
        JSON.stringify({ load: { mode: "model", model: "m", trace: "t", excluded: [], srcRoot: "" } }),
      );
      api.forkSession.mockResolvedValueOnce({ ...loaded(), top: "new_top" });
      await bootPage("?pane=waveform&win=waveform-1");
      api.loadDesign.mockClear();
      api.forkSession.mockClear();
      api.scopeGraph.mockClear();
      await bus.designLoaded.publish("other");
      await flush();
      expect(api.loadDesign).not.toHaveBeenCalled();
      expect(api.forkSession).not.toHaveBeenCalled();
      expect(api.scopeGraph).not.toHaveBeenCalled();
      expect($("wave-picker-tree").textContent).toContain("new_top");
    });
  });
});

describe("wire labels (#355)", () => {
  async function draw(graph: object) {
    api.scopeGraph.mockResolvedValue(graph);
    await load();
    await drawn();
  }

  it("gives two nets of one name a label each, which selects its own", async () => {
    await draw(
      wired([
        logicBox(1, [], "top.g[0].trap"),
        logicBox(2, ["top.g[0].trap"]),
        logicBox(3, [], "top.g[1].trap"),
        logicBox(4, ["top.g[1].trap"]),
      ]),
    );
    expect(labels().map((l) => l.textContent)).toEqual(["trap", "trap"]);
    for (const l of labels()) {
      l.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      const lit = [...$("schematic").querySelectorAll<SVGElement>(".wire.sel")];
      expect(lit.map((w) => w.dataset.netPath)).toEqual([l.dataset.netPath]);
    }
    expect(new Set(labels().map((l) => l.dataset.netPath)).size).toBe(2);
  });

  it("labels the wires of one net once, but its bits apart", async () => {
    const graph = wired([logicBox(1, [], "top.t"), logicBox(2, ["top.t"]), logicBox(3, ["top.t"])]);
    await draw(graph);
    expect(labels().map((l) => l.textContent)).toEqual(["t"]);

    graph.edges.forEach((e, i) => (e.net = `t[${i}]`));
    await draw(graph);
    expect(labels().map((l) => l.textContent)).toEqual(["t[0]", "t[1]"]);
  });
});

describe("expanding a trace (#347)", () => {
  // The seed's box, and what its fan-in and fan-out add before and after it.
  const seed = () => logicBox(1, ["top.a"], "top.b");
  const driver = () => logicBox(2, ["top.c"], "top.a");
  const reader = () => logicBox(3, ["top.b"], "top.d");
  // A chain of three, and the same with a box between the first two: the first stays, and
  // the others, which are in the middle of the pane, move away from it.
  const chain = () => wired([seed(), reader(), logicBox(4, ["top.d"])]);
  const longer = () =>
    wired([
      seed(),
      logicBox(5, ["top.b"], "top.e"),
      logicBox(3, ["top.b", "top.e"], "top.d"),
      logicBox(4, ["top.d"]),
    ]);
  const pane = { w: 300, h: 100 };

  // happy-dom has no layout: give the canvas a size, and a bar that pushes it down.
  beforeEach(() => {
    const host = $("schematic");
    for (const [name, get] of [
      ["clientWidth", () => pane.w],
      ["offsetWidth", () => pane.w],
      ["clientHeight", () => pane.h],
      ["offsetHeight", () => pane.h],
    ] as const) {
      Object.defineProperty(host, name, { get });
    }
    host.getBoundingClientRect = () => new DOMRect(0, $("trace-banner").hidden ? 0 : 24);
  });

  const transform = (el: Element, fn: string) =>
    (new RegExp(`${fn}\\(([^)]*)\\)`).exec(el.getAttribute("transform")!)?.[1] ?? "0,0")
      .split(",")
      .map(Number);
  /** Where a point of the drawing is on the screen. */
  function onScreen(x: number, y: number) {
    const host = $("schematic");
    const root = host.querySelector("svg > g")!;
    const [[k], [left, top]] = [transform(root, "scale"), transform(root, "translate")];
    return {
      x: x * k + left - host.scrollLeft,
      y: y * k + top - host.scrollTop + host.getBoundingClientRect().top,
    };
  }
  /** Where box `id` is on the screen. */
  function at(id: number) {
    const box = $("schematic").querySelector(`.box[data-node-id="${id}"]`)!.parentElement!;
    const [x, y] = transform(box, "translate");
    return onScreen(x, y);
  }
  const zoomed = () => $("zoom-reset").textContent;
  const expand = (what: string) =>
    [...$("schematic").querySelectorAll(".afford")]
      .find((a) => a.querySelector("title")!.textContent === `Expand ${what}`)!
      .dispatchEvent(new MouseEvent("click", { bubbles: true }));
  const banner = () => ($("trace-banner").hidden ? null : $("trace-banner").textContent);
  /** Answer the next trace request, and wait until the answer is drawn. */
  async function answer(graph: object, ask: () => void) {
    api.traceGraph.mockResolvedValueOnce(graph);
    const old = $("schematic").querySelector("svg");
    ask();
    await vi.waitFor(() => {
      const svg = $("schematic").querySelector("svg");
      expect(svg).not.toBeNull();
      expect(svg).not.toBe(old);
    });
    await flush();
  }
  async function start(graph: object) {
    $("mode-trace").click();
    await flush();
    await answer(graph, () => void showInSchematic(probe(0, "top.b")));
  }
  const near = (p: { x: number; y: number }) => ({
    x: expect.closeTo(p.x, 5),
    y: expect.closeTo(p.y, 5),
  });

  it.each([
    ["fan-in of top.a", driver],
    ["fan-out of top.b", reader],
  ])("keeps the clicked box in place on %s", async (what, added) => {
    await start(wired([seed()]));
    $("zoom-in").click();
    $("schematic").scrollLeft = 20;
    $("schematic").scrollTop = 10;
    const before = at(1);
    const zoom = zoomed();
    await answer(wired([added(), seed()]), () => expand(what));
    expect(at(1)).toEqual(near(before));
    expect(zoomed()).toBe(zoom);
  });

  it("zooms, labels and fits the drawing without the room around it", async () => {
    // A drawing that shrinks from the left leaves room there.
    await start(wired([driver(), seed(), reader()]));
    const before = at(1);
    await answer(wired([seed(), reader()]), () => expand("fan-out of top.b"));
    expect(before.x).toBeGreaterThan(50);
    expect(at(1)).toEqual(near(before));

    $("zoom-in").click(); // about the centre of the pane
    const mid = { x: pane.w / 2, y: pane.h / 2 };
    expect(at(1)).toEqual(
      near({ x: mid.x + (before.x - mid.x) * 1.25, y: mid.y + (before.y - mid.y) * 1.25 }),
    );

    // Pan until only the last pixels of the wire show: the label rides those.
    const host = $("schematic");
    host.scrollLeft += at(3).x - 20;
    host.dispatchEvent(new Event("scroll"));
    await frame();
    const [label] = labels();
    const { x } = onScreen(Number(label.getAttribute("x")), Number(label.getAttribute("y")));
    expect(x).toEqual(expect.closeTo(10, 5));

    $("zoom-reset").click();
    expect(at(1).x).toBeLessThan(before.x);
    expect(Number(host.querySelector("svg")!.getAttribute("width"))).toBeLessThanOrEqual(pane.w);
  });

  it("drops the room when a zoom button is pressed", async () => {
    // A drawing that shrinks from the left leaves room there.
    await start(wired([driver(), seed(), reader()]));
    await answer(wired([seed(), reader()]), () => expand("fan-out of top.b"));
    const spare = () => {
      const svg = $("schematic").querySelector("svg")!;
      return Number(svg.getAttribute("width")) - Number(svg.dataset.baseW) * (parseInt(zoomed()!) / 100);
    };
    expect(spare()).toBeGreaterThan(20);
    $("zoom-in").click();
    expect(Math.abs(spare())).toBeLessThan(5);
  });

  it("does not move the canvas for an expansion that adds nothing", async () => {
    await start(wired([seed()]));
    $("schematic").scrollLeft = 20;
    const before = at(1);
    await answer(wired([seed()]), () => expand("fan-in of top.a"));
    // The note takes room above the canvas.
    expect(banner()).toMatch(/already on the canvas/);
    expect(at(1)).toEqual(near(before));
  });

  it("holds the pin of the last of two quick clicks", async () => {
    await start(chain());
    const before = at(1);
    const slow = deferred<unknown>();
    api.traceGraph.mockReturnValueOnce(slow.promise);
    expand("fan-out of top.d");
    await answer(longer(), () => expand("fan-in of top.a"));
    slow.resolve(chain());
    await flush();
    expect(at(1)).toEqual(near(before));
  });

  it("goes on from the last view when the next answer comes during a layout", async () => {
    await start(wired([seed()]));
    $("schematic").scrollLeft = 20;
    const before = at(1);
    api.traceGraph.mockResolvedValueOnce(wired([seed(), reader()]));
    expand("fan-out of top.b");
    await vi.waitFor(() => expect($("schematic").childElementCount).toBe(0), { interval: 0 });
    $("schematic").scrollLeft = 0; // an empty canvas can't be scrolled
    await answer(wired([driver(), seed()]), () => void showInSchematic(probe(0, "top.a")));
    expect(at(1)).toEqual(near(before));
  });

  it("holds the pin of a right-click, also on the far end of its label", async () => {
    await start(chain());
    const before = at(1);
    api.probeNode.mockResolvedValue(null);
    $("schematic")
      .querySelector('[data-probe-path="top.a"]')!
      .dispatchEvent(
        new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: pane.w - 10 }),
      );
    await flush();
    document.querySelector("#ctxmenu .ctx-item")!.dispatchEvent(new MouseEvent("mouseenter"));
    await answer(longer(), () =>
      document.querySelector<HTMLElement>("#ctxsubmenu .ctx-item")!.click(),
    );
    expect(at(1)).toEqual(near(before));
  });

  it("holds the pin whose dropped connections are asked for", async () => {
    const capped = chain();
    Object.assign(capped.nodes[0].ports[0], { more: 3 });
    await start(capped);
    const before = at(1);
    await answer(longer(), () =>
      $("schematic")
        .querySelector(".more-badge")!
        .parentElement!.dispatchEvent(new MouseEvent("click", { bubbles: true })),
    );
    expect(at(1)).toEqual(near(before));
    const [steps] = api.traceGraph.mock.lastCall!;
    expect(steps.at(-1)).toEqual({ path: "top.a", dir: "in", fanout: 35 });
  });

  it("does not keep the trace's view as that of the scope below it", async () => {
    api.scopeGraph.mockResolvedValue(wired([seed()]));
    await load();
    await drawn();
    const fitted = zoomed();
    await start(wired([seed()]));
    for (let i = 0; i < 3; i++) $("zoom-in").click();
    expect(zoomed()).not.toBe(fitted);
    $("set-gate-level").click();
    await vi.waitFor(() => expect($("mode-hier").classList.contains("active")).toBe(true));
    await vi.waitFor(() => expect(zoomed()).toBe(fitted));
  });

  it("expands a signal that is not in the waveform from the keyboard", async () => {
    api.scopeSignals.mockResolvedValue([
      { path: "top.b", name: "b", kind: "Net", in_trace: false },
    ]);
    await start(wired([seed()]));
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "a" }));
    await vi.waitFor(() => expect($("schem-palette-list").querySelector(".snode")).not.toBeNull());
    const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true });
    await answer(wired([seed(), reader()]), () => $("schem-palette-input").dispatchEvent(enter));
    expect(api.traceGraph.mock.lastCall![0].at(-1)).toMatchObject({ path: "top.b" });
  });

  it("holds what is left when a step is taken back", async () => {
    await start(wired([seed()]));
    await answer(wired([driver(), seed()]), () => expand("fan-in of top.a"));
    const before = at(1);
    await answer(wired([seed()]), () => $("breadcrumb").querySelectorAll("span")[1].click());
    expect(at(1)).toEqual(near(before));
  });

  it("fits the first trace of a signal, whatever the zoom was", async () => {
    api.scopeGraph.mockResolvedValue(wired([seed()]));
    await load();
    await drawn();
    for (let i = 0; i < 5; i++) $("zoom-in").click();
    const scope = onScreen(0, 0);
    await start(wired([driver(), seed(), reader()]));
    const svg = $("schematic").querySelector("svg")!;
    expect(Number(svg.getAttribute("width"))).toBeLessThanOrEqual(pane.w);
    expect(Number(svg.getAttribute("height"))).toBeLessThanOrEqual(pane.h);
    expect($("schematic").scrollLeft).toBe(0);

    // The room a trace needed is not the scope's.
    await answer(wired([seed()]), () => expand("fan-in of top.a"));
    expect(onScreen(0, 0).x).toBeGreaterThan(0);

    // Back from the hierarchy view there is no trace on the canvas to go on from.
    $("mode-hier").click();
    await vi.waitFor(() => expect(labels()).toEqual([]));
    await drawn();
    expect(onScreen(0, 0)).toEqual(near(scope));
    $("zoom-in").click();
    await answer(wired([driver(), seed(), reader()]), () => $("mode-trace").click());
    expect(Number($("schematic").querySelector("svg")!.getAttribute("width"))).toBeLessThanOrEqual(
      pane.w,
    );
  });

  it.each([true, false])("follows the note with what the graph says (capped: %s)", async (cap) => {
    await start(wired([seed()], { truncated: cap }));
    const before = at(1);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      api.traceGraph.mockResolvedValueOnce(wired([seed()], { truncated: cap }));
      expand("fan-in of top.a");
      await vi.waitFor(() => expect(banner()).toMatch(/already on the canvas/));
      vi.advanceTimersByTime(4000);
    } finally {
      vi.useRealTimers();
    }
    if (cap) expect(banner()).toMatch(/^Trace capped/);
    else expect(banner()).toBeNull();
    expect(at(1)).toEqual(near(before));
  });
});

// A design of a few signals for the waveform tests, by model path. The trace of a session
// is what `signalValues` answers from; `refs` maps each path to its entry there.
const changes = (...values: string[]): SignalValues => ({
  kind: "bits",
  times: values.map((_, i) => i * 10),
  values,
});
let refs: Record<string, number>;
let trace: Record<number, SignalValues>;

const signal = (path: string): ProbeResponse =>
  ({
    anchor: node(path),
    source: null,
    wave: {
      in_trace: path in refs,
      var_ref: 0,
      signal_ref: refs[path] ?? 0,
      full_name: path,
      ...(path === "top.state" ? { enum_map: [{ name: "BUSY", value: 1 }] } : {}),
    },
    alternatives: [],
  }) as unknown as ProbeResponse;

function encodeMockWindow(
  raw: SignalValues | undefined,
  t0: number,
  t1: number,
  widthPx: number,
  slice?: BitSlice,
  traceMax = 0,
): ArrayBuffer {
  const base: SignalValues = raw ?? { kind: "bits", times: [], values: [] };
  const sig = slice ? sliceValues(base, slice.hi, slice.lo) : base;
  if (!sig) {
    return encodeSignalWindow({
      kind: base.kind,
      digital: false,
      width: 0,
      hasSamples: false,
      maxTime: BigInt(Math.max(0, Math.trunc(traceMax))),
      segments: [],
    });
  }
  const sigMax = sig.times.length ? sig.times[sig.times.length - 1] : 0;
  const maxTime = BigInt(Math.max(0, Math.trunc(Math.max(traceMax, sigMax))));
  const width =
    sig.kind === "bits" && sig.values.length
      ? sig.values[0].length
      : slice
        ? slice.hi - slice.lo + 1
        : 0;
  const segs = buildSegments(sig, { t0, t1: Math.max(t1, t0) }, Math.max(1, widthPx)).map((s) => ({
    ...s,
    t0: BigInt(Math.max(0, Math.trunc(s.t0))),
    t1: BigInt(Math.max(0, Math.trunc(s.t1))),
  }));
  return encodeSignalWindow({
    kind: sig.kind,
    digital: sig.kind === "bits" && (sig.values.length ? isDigital(sig) : width <= 1),
    width,
    hasSamples: sig.times.length > 0,
    maxTime,
    segments: segs,
  });
}

function mockMarkerAt(raw: SignalValues | undefined, tStr?: string, slice?: BitSlice): MarkerValue {
  const base: SignalValues = raw ?? { kind: "bits", times: [], values: [] };
  const sig = slice ? sliceValues(base, slice.hi, slice.lo) : base;
  if (!sig || !sig.times.length) return { kind: base.kind, value: "" };
  if (tStr === undefined) {
    return { kind: sig.kind, value: sig.values[sig.values.length - 1] };
  }
  const t = Number(tStr);
  let i = 0;
  while (i < sig.times.length && sig.times[i] < t) i++;
  if (i < sig.times.length && sig.times[i] === t) {
    return i > 0
      ? { kind: sig.kind, value: sig.values[i], prev: sig.values[i - 1] }
      : { kind: sig.kind, value: sig.values[0] };
  }
  return i > 0 ? { kind: sig.kind, value: sig.values[i - 1] } : { kind: sig.kind, value: "" };
}

function bindTraceMocks(getSig: (ref: number) => SignalValues | undefined, getMax?: () => number) {
  const maxOf = () => {
    if (getMax) return getMax();
    let m = 0;
    for (const s of Object.values(trace)) {
      if (s?.times.length) m = Math.max(m, s.times[s.times.length - 1]);
    }
    return m;
  };
  api.traceMaxTime.mockImplementation(async () => String(maxOf()));
  api.signalWindow.mockImplementation(
    async (ref: number, t0: string, t1: string, widthPx: number, slice?: BitSlice) =>
      encodeMockWindow(getSig(ref), Number(t0), Number(t1), widthPx, slice, maxOf()),
  );
  api.valuesAt.mockImplementation(async (queries: SignalQuery[], t?: string) =>
    queries.map((q) => mockMarkerAt(getSig(q.signalRef), t, q.slice)),
  );
  api.nearestEdge.mockImplementation(async (signalRefs: number[], t: string) => {
    const target = Number(t);
    let best: number | null = null;
    let bestD = Infinity;
    for (const r of signalRefs) {
      const s = getSig(r);
      if (!s) continue;
      const e = nearestEdge(s, target);
      if (e != null) {
        const d = Math.abs(e - target);
        if (d < bestD || (d === bestD && (best === null || e < best))) {
          bestD = d;
          best = e;
        }
      }
    }
    return best != null ? String(best) : null;
  });
}

function useSignals() {
  // As in the fixture, a port and the net it connects to share one trace entry.
  refs = { "top.bus.valid": 5, "top.core.mem_valid": 5, "top.bus": 6, "top.state": 7 };
  trace = {
    5: changes("0", "1"),
    6: changes("0000000000000000", "1010101100010010"),
    7: changes("0", "1"),
  };
  api.probeNode.mockImplementation(async (path: string) => signal(path));
  api.signalValues.mockImplementation(async (ref: number) => trace[ref]);
  bindTraceMocks((ref) => trace[ref]);
  api.scopeSignals.mockImplementation(async () =>
    Object.keys(refs).map((path) => ({ path, name: path, kind: "Net", in_trace: true })),
  );
}

/** The pane as the user reads it: group headers, and each lane with its last value. */
const pane = () =>
  [...$("wave-list").querySelectorAll(".wave-group-name, .wave-row-name, .wave-val-lbl")].map((e) =>
    // A new group's number depends on how many loads came before.
    e.textContent!.replace(/^Group \d+/, "Group"),
  );
const laneNames = () =>
  [...$("wave-list").querySelectorAll(".wave-row-name")].map((e) => e.textContent!);
const pickerRow = (path: string) =>
  [...$("wave-picker-sigs").querySelectorAll<HTMLElement>(".snode")].find(
    (r) => r.querySelector(".sname")!.textContent === path,
  )!;
async function pick(path: string) {
  pickerRow(path).click();
  await flush();
}
const choose = (item: string) =>
  [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")]
    .find((i) => i.textContent!.startsWith(item))!
    .click();
const laneMenu = (i: number) =>
  $("wave-list")
    .querySelectorAll(".wave-row-name")
    [i].dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
function subBus(lane: number, hi: number, lo: number) {
  laneMenu(lane);
  choose("Create sub-bus");
  $("subbus-pop").querySelector<HTMLInputElement>(".hi")!.value = String(hi);
  $("subbus-pop").querySelector<HTMLInputElement>(".lo")!.value = String(lo);
  $("subbus-pop").querySelector("button")!.click();
}
function toGroup(lane: number, group: string) {
  laneMenu(lane);
  const item = [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")].find((i) =>
    i.textContent!.startsWith("Move to group"),
  )!;
  item.dispatchEvent(new MouseEvent("mouseenter"));
  [...document.querySelectorAll<HTMLElement>("#ctxsubmenu .ctx-item")]
    .find((i) => i.textContent!.startsWith(group))!
    .click();
}
function removeLane(i: number) {
  const buttons = $("wave-list").querySelectorAll<HTMLButtonElement>(".wave-btn");
  [...buttons].filter((b) => b.textContent === "×")[i].click();
}

describe("a design loaded with errors (#338)", () => {
  it("counts them in the log, and unfolds their text", async () => {
    const text = "soc.sv:2:3: error: unknown module '<gone>'\n  gone u_gone();";
    api.loadDesign.mockResolvedValue(loaded(2, text));
    await load();
    const row = $("status-log").querySelector(".log-warn")!;
    expect(row.querySelector("details")!.open).toBe(false);
    expect(row.querySelector("summary")!.textContent).toBe("loaded top with 2 elaboration errors");
    expect(row.querySelector("pre")!.textContent).toBe(text);
  });

  it("says nothing of a clean design", () => {
    expect($("status-log").querySelector(".log-warn, details")).toBeNull();
    expect($("status-log").textContent).toContain("loaded top");
  });
});

describe("a design without a trace (#339)", () => {
  const schematicMenu = async () => {
    await bus.publish(bus.crossProbeSelection(probe(0), ["source"]));
    await flush();
    await rightClick("source");
    return $("ctxmenu").textContent;
  };

  it("disables the waveform actions and says why, until a trace is loaded", async () => {
    api.probeSource.mockResolvedValue(probe(0));
    api.scopeSignals.mockResolvedValue([{ path: "top.s", name: "s", kind: "Net", in_trace: false }]);
    ($("trace") as HTMLInputElement).value = " ";
    await load();
    expect(api.loadDesign.mock.lastCall![1]).toBe("");
    expect($("status-log").querySelector(".log-error")).toBeNull();
    expect($("status-log").textContent).toContain("no trace loaded");
    const title = () => $("wave-picker-sigs").querySelector<HTMLElement>(".snode")!.title;
    expect(title()).toBe("top.s — no trace loaded");
    expect(await schematicMenu()).toContain("Append to waveform (no trace loaded)");

    dialog.open.mockResolvedValue("new.fst");
    $("load-trace").click();
    await vi.waitFor(() => expect($("status-log").textContent).toContain("loaded trace new.fst"));
    expect(title()).toBe("top.s — not in this trace");
  });
});

describe("adding a signal to the waveform (#340)", () => {
  beforeEach(async () => {
    useSignals();
    await load();
  });

  it("adds two signals that share a trace entry", async () => {
    await pick("top.bus.valid");
    expect(pickerRow("top.core.mem_valid").classList.contains("added")).toBe(false);
    await pick("top.core.mem_valid");
    expect(laneNames()).toEqual(["top.bus.valid", "top.core.mem_valid"]);
  });

  it("adds the same signal once", async () => {
    await pick("top.bus.valid");
    expect(pickerRow("top.bus.valid").classList.contains("added")).toBe(true);
    await pick("top.bus.valid");
    expect(laneNames()).toEqual(["top.bus.valid"]);
  });

  it("marks it in the schematic's signal search", async () => {
    await pick("top.bus.valid");
    $("show-schematic").click();
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "a" }));
    const added = () =>
      [...$("schem-palette-list").querySelectorAll(".snode.added .sname")].map(
        (e) => e.textContent,
      );
    await vi.waitFor(() => expect(added()).toEqual(["top.bus.valid"]));
  });

  it("moves the schematic palette highlight with arrows without rebuilding rows (#428)", async () => {
    $("show-schematic").click();
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "a" }));
    const list = $("schem-palette-list");
    await vi.waitFor(() => expect(list.querySelectorAll(".snode").length).toBeGreaterThanOrEqual(2));
    const before = [...list.querySelectorAll<HTMLElement>(".snode")];
    const input = $("schem-palette-input");
    expect(before[0].classList.contains("active")).toBe(true);
    expect(input.getAttribute("aria-activedescendant")).toBe(before[0].id);

    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    const afterDown = [...list.querySelectorAll<HTMLElement>(".snode")];
    expect(afterDown).toHaveLength(before.length);
    afterDown.forEach((el, i) => expect(el).toBe(before[i]));
    expect(before[0].classList.contains("active")).toBe(false);
    expect(before[0].hasAttribute("aria-selected")).toBe(false);
    expect(before[1].classList.contains("active")).toBe(true);
    expect(before[1].getAttribute("aria-selected")).toBe("true");
    expect(input.getAttribute("aria-activedescendant")).toBe(before[1].id);

    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
    expect(before[0].classList.contains("active")).toBe(true);
    expect(before[1].classList.contains("active")).toBe(false);
    expect(input.getAttribute("aria-activedescendant")).toBe(before[0].id);
  });

  it("adds the full bus next to its sub-bus", async () => {
    await pick("top.bus");
    subBus(0, 7, 0);
    removeLane(0);
    expect(laneNames()).toEqual(["top.bus[7:0]"]);
    await pick("top.state"); // redraws the marks
    expect(pickerRow("top.bus").classList.contains("added")).toBe(false);

    await pick("top.bus");
    expect(laneNames()).toEqual(["top.bus[7:0]", "top.state", "top.bus"]);
  });

  it("adds a slow signal once however often it is clicked", async () => {
    const slow = deferred<ArrayBuffer>();
    api.signalWindow.mockReturnValue(slow.promise);
    await pick("top.bus.valid");
    await pick("top.bus.valid");
    slow.resolve(encodeMockWindow(trace[5], 0, 10, 800));
    await flush();
    expect(laneNames()).toEqual(["top.bus.valid"]);
    expect(api.signalValues).not.toHaveBeenCalled();
  });
});

describe("loading another trace under the lanes (#343)", () => {
  const swapped = async () => {
    await vi.waitFor(() =>
      expect($("status-log").textContent).toContain("loaded trace other.fst"),
    );
    await frame();
  };
  /** Load other.fst, and hold back the values of the first signal it fetches. */
  async function startSwap() {
    const slow = deferred<ArrayBuffer>();
    dialog.open.mockResolvedValue("other.fst");
    trace = { 5: changes("1", "0"), 6: changes("0", "1100110000110100"), 7: changes("0", "0") };
    api.signalWindow.mockClear().mockReturnValueOnce(slow.promise);
    $("load-trace").click();
    await vi.waitFor(() => expect(api.signalWindow).toHaveBeenCalled());
    const [ref, t0, t1, w, slice] = api.signalWindow.mock.calls[0];
    return () =>
      slow.resolve(encodeMockWindow(trace[ref], Number(t0), Number(t1), w, slice, 10));
  }

  beforeEach(async () => {
    useSignals();
    await load();
    for (const path of ["top.bus.valid", "top.bus", "top.state"]) await pick(path);
    await frame(); // draws the values
  });

  it("keeps a signal added meanwhile", async () => {
    const release = await startSwap();
    await pick("top.core.mem_valid");
    release();
    await swapped();
    expect(pane().slice(-3, -1)).toEqual(["top.core.mem_valid", "0"]);
    expect(laneNames()).toHaveLength(4);
  });

  it("fetches a view and a sub-bus made meanwhile as well", async () => {
    const release = await startSwap();
    laneMenu(0);
    choose("Add another view");
    subBus(2, 15, 8);
    release();
    await swapped();
    expect(pane().slice(1, -1)).toEqual([
      "top.bus.valid", "0",
      "top.bus.valid", "0",
      "top.bus", "cc34",
      "top.bus[15:8]", "cc",
      "top.state", "0",
    ]);
  });

  it("applies what a menu opened meanwhile does to the new values", async () => {
    const release = await startSwap();
    laneMenu(1);
    release();
    await swapped();
    choose("Add another view");
    await frame();
    expect(pane().slice(3, 7)).toEqual(["top.bus", "cc34", "top.bus", "cc34"]);
  });

  it("keeps each value beside its own name when a lane is dropped", async () => {
    const before = pane();
    delete refs["top.bus.valid"];
    const release = await startSwap(); // holds back top.bus
    $("wave-zoom-reset").click(); // redraws the tracks
    await frame();
    expect(pane()).toEqual(before);
    release();
    await swapped();
    expect(pane().slice(1, -1)).toEqual(["top.bus", "cc34", "top.state", "0"]);
  });

  it("drops a lane that fails to load, and no other", async () => {
    api.probeNode.mockImplementation(async (path: string) => {
      if (path === "top.bus") throw new Error("no such node");
      return signal(path);
    });
    (await startSwap())();
    await swapped();
    expect(pane().slice(1, -1)).toEqual(["top.bus.valid", "0", "top.state", "0"]);
  });
});

describe("a signal whose values are no bits (#361)", () => {
  const item = (label: string) =>
    [...document.querySelectorAll("#ctxmenu .ctx-item")].find((i) =>
      i.textContent!.startsWith(label),
    )!;
  let swaps = 0;
  const swapTo = async (values: SignalValues) => {
    trace[7] = values;
    const file = `other${swaps++}.fst`;
    dialog.open.mockResolvedValue(file);
    $("load-trace").click();
    await vi.waitFor(() => expect($("status-log").textContent).toContain(`loaded trace ${file}`));
    await frame();
  };

  beforeEach(async () => {
    useSignals();
    trace[7] = { ...changes("0", "1"), kind: "real" }; // top.state, which has state names
    await load();
    await pick("top.state");
    await frame();
  });

  it("shows the value as it is", () => {
    expect(pane().slice(1, 3)).toEqual(["top.state", "1"]);
  });

  it.each([
    ["real", "a real number"],
    ["string", "a string"],
    ["event", "an event"],
  ] as const)("disables radix and sub-bus on a %s, and says why", async (kind, why) => {
    await swapTo({ ...changes("0101", "1010"), kind });
    laneMenu(0);
    for (const label of ["Change radix", "Create sub-bus…"]) {
      expect(item(label).textContent).toBe(`${label} (${why})`);
      expect(item(label).classList.contains("disabled")).toBe(true);
      item(label).dispatchEvent(new MouseEvent("mouseenter"));
      expect(document.getElementById("ctxsubmenu")).toBeNull();
    }
    expect(item("Add another view").classList.contains("disabled")).toBe(false);
  });

  it("goes back to state names, radix and sub-buses on a trace that has bits", async () => {
    await swapTo(changes("0000", "0001"));
    expect(pane().slice(1, 3)).toEqual(["top.state", "BUSY"]);
    subBus(0, 1, 0);
    await frame();
    expect(pane().slice(3, 5)).toEqual(["top.state[1:0]", "1"]);

    // A real has no bits for the sub-bus, and one asked for before the swap comes too late.
    laneMenu(0);
    choose("Create sub-bus");
    await swapTo({ ...changes("1000", "2.5"), kind: "real" });
    $("subbus-pop").querySelector("button")!.click();
    expect(pane().slice(1, -1)).toEqual(["top.state", "2.5"]);
  });

  it("keeps its kind in a pop-out", async () => {
    trace[7] = { ...changes("0", "1.5"), kind: "real" };
    $("pop-waveform").click();
    await vi.waitFor(() => expect(windows.opened).toHaveBeenCalled());
    await bootPage(windows.opened.mock.lastCall![1]);
    await vi.waitFor(() => expect(pane().slice(1, 3)).toEqual(["top.state", "1.5"]));
  });
});

describe("dragging a lane while a menu is open (#404)", () => {
  const dropInEmptyGroup = (lane: number) => {
    $("wave-list").querySelectorAll(".wave-row-name")[lane].dispatchEvent(new Event("dragstart"));
    const closed = $("ctxmenu").style.display === "none";
    const empty = $("wave-list").querySelector(".drop-zone")!;
    empty.dispatchEvent(new Event("dragover"));
    empty.dispatchEvent(new Event("drop"));
    return closed;
  };

  beforeEach(async () => {
    useSignals();
    refs = { "top.a": 5, "top.b": 6 };
    await load();
    await pick("top.a");
    await pick("top.b");
  });

  it("closes the menu, and keeps the lane that an item of it would have moved", () => {
    laneMenu(0);
    menuOpen();
    const more = [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")];
    more.find((i) => i.textContent!.startsWith("Move to group"))!.dispatchEvent(
      new MouseEvent("mouseenter"),
    );
    const toGroup = document.querySelector<HTMLElement>("#ctxsubmenu .ctx-item")!;

    expect(dropInEmptyGroup(1)).toBe(true);
    expect(document.getElementById("ctxsubmenu")).toBeNull();
    toGroup.click(); // its group was replaced by the drop
    expect(laneNames()).toEqual(["top.a", "top.b"]);
  });
});

describe("where a lane's signal is (#321)", () => {
  // Two instances of one line of source, as a generate loop makes them.
  const lane = (i: number) => `top.g_lane[${i}].valid`;
  const at = (path: string, i: number) =>
    ({
      ...signal(path),
      anchor: { id: 40 + i, path, kind: "Net" },
      source: { file: 0, line: 2, end_line: 2 },
    }) as ProbeResponse;
  const items = () =>
    [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")].slice(0, 2);
  const offered = () =>
    items().map((i) => [i.textContent, !i.classList.contains("disabled")] as const);
  const both = (enabled: boolean, why = "") => [
    [`Show in source${why}`, enabled],
    [`Show in schematic${why}`, enabled],
  ];
  /** What the menus have sent out. */
  let sent: import("./bus").Selection[];
  const listen = async () => {
    sent = [];
    await bus.subscribe((s) => void sent.push(s));
  };
  const openMenu = async (i: number) => {
    laneMenu(i);
    await flush();
  };

  beforeEach(async () => {
    useSignals();
    refs = { [lane(0)]: 5, [lane(1)]: 6 };
    texts = { 0: "module lane;\nwire valid;\nendmodule" };
    api.probeNode.mockImplementation(async (path: string) => at(path, path === lane(1) ? 1 : 0));
    await load();
    await pick(lane(0));
    await pick(lane(1));
    await listen();
    api.probeNode.mockClear();
  });

  it("shows the source of the lane that was clicked", async () => {
    await openMenu(1);
    expect(api.probeNode.mock.calls).toEqual([[lane(1), null]]);
    expect(offered()).toEqual(both(true));
    choose("Show in source");
    await flush();
    expect(sent).toEqual([
      { origin: "main", targets: ["source"], resp: at(lane(1), 1), scope: null, dest: null },
    ]);
    expect($("source").querySelector(".line.hl")!.textContent).toContain("wire valid;");
    expect($("ctxmenu").style.display).toBe("none");
  });

  it("shows the instance of the lane that was clicked in the schematic", async () => {
    api.scopeGraph.mockClear();
    await openMenu(1);
    choose("Show in schematic");
    await flush();
    expect(sent.map((s) => [s.targets, s.resp!.anchor])).toEqual([
      [["schematic"], { id: 41, path: lane(1), kind: "Net" }],
    ]);
    expect(api.scopeGraph.mock.calls[0][0]).toBe(lane(1));
  });

  it("asks for the signal of a sub-bus", async () => {
    subBus(1, 3, 0);
    api.probeNode.mockClear();
    await openMenu(2);
    expect(laneNames()[2]).toBe(`${lane(1)}[3:0]`);
    expect(api.probeNode.mock.calls).toEqual([[lane(1), null]]);
    expect(offered()).toEqual(both(true));
  });

  it("says why there is nothing to show", async () => {
    api.probeNode.mockResolvedValueOnce({ ...at(lane(0), 0), source: null });
    await openMenu(0);
    expect(offered()).toEqual([
      ["Show in source (no location)", false],
      ["Show in schematic", true],
    ]);

    api.probeNode.mockResolvedValueOnce(null);
    await openMenu(0);
    expect(offered()).toEqual(both(false, " (not in the design)"));
    choose("Show in source");
    choose("Show in schematic");
    expect(sent).toEqual([]);

    api.probeNode.mockRejectedValueOnce("no design loaded");
    await openMenu(0);
    expect(offered()).toEqual(both(false, " (lookup failed)"));
    expect($("status-log").textContent).toContain("probe failed: no design loaded");
  });

  it("has the rest of the menu ready before the answer", async () => {
    const answer = deferred<ProbeResponse>();
    api.probeNode.mockReturnValueOnce(answer.promise);
    await openMenu(0);
    expect(offered()).toEqual(both(false));
    const more = [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")];
    more.find((i) => i.textContent!.startsWith("Move to group"))!.dispatchEvent(
      new MouseEvent("mouseenter"),
    );
    answer.resolve(at(lane(0), 0));
    await flush();
    expect(offered()).toEqual(both(true));
    expect(document.getElementById("ctxsubmenu")).not.toBeNull(); // still open
  });

  describe("with a flyout", () => {
    // The menu is 100 wide, or 300 with a reason, in a window of 1024.
    let flyoutWidth: number;
    let rect: import("vitest").MockInstance;
    beforeEach(() => {
      flyoutWidth = 80;
      rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect");
      rect.mockImplementation(function (this: HTMLElement) {
        const panel = this.closest<HTMLElement>("#ctxmenu, #ctxsubmenu") ?? this;
        const left = parseFloat(panel.style.left) || 0;
        const reason = panel.textContent!.includes("not in");
        const width = panel.id === "ctxsubmenu" ? flyoutWidth : reason ? 300 : 100;
        return { left, right: left + width, width, top: 0, bottom: 10, height: 10 } as DOMRect;
      });
    });
    afterEach(() => rect.mockRestore());

    const openFlyout = (x: number) => {
      $("wave-list").querySelector(".wave-row-name")!.dispatchEvent(
        new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: x }),
      );
      const more = [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")];
      more.find((i) => i.textContent!.startsWith("Move to group"))!.dispatchEvent(
        new MouseEvent("mouseenter"),
      );
    };
    const lefts = () => [$("ctxmenu"), $("ctxsubmenu")].map((el) => parseFloat(el.style.left));

    it.each([
      ["to the right of its menu", 200, 80, [200, 300]],
      ["to the left at the edge of the window", 1000, 80, [924, 844]],
      ["over its menu, in the window, if neither side has room", 500, 700, [500, 324]],
    ])("opens it %s", (_, x, width, expected) => {
      flyoutWidth = width;
      openFlyout(x);
      expect(lefts()).toEqual(expected);
    });

    it("keeps the menu in the window, and the flyout beside it, when a reason widens it", async () => {
      for (const [x, expected] of [[200, [200, 500]], [window.innerWidth - 150, [724, 644]]] as const) {
        const answer = deferred<ProbeResponse | null>();
        api.probeNode.mockReturnValueOnce(answer.promise);
        openFlyout(x);
        answer.resolve(null);
        await flush();
        expect(lefts()).toEqual(expected);
      }
    });
  });

  it("leaves a menu alone that is not the one it asked for", async () => {
    const slow = [deferred<ProbeResponse>(), deferred<ProbeResponse>()];
    for (const s of slow) api.probeNode.mockReturnValueOnce(s.promise);
    await openMenu(0);
    await openMenu(1);
    slow[0].resolve(at(lane(0), 0));
    await flush();
    expect(offered()).toEqual(both(false));
    document.body.click();
    slow[1].resolve(at(lane(1), 1));
    await flush();
    expect($("ctxmenu").style.display).toBe("none");
  });

  describe("in a pop-out", () => {
    beforeEach(async () => {
      $("pop-waveform").click();
      await vi.waitFor(() => expect(windows.opened).toHaveBeenCalled());
      await bootPage(windows.opened.mock.lastCall![1]);
      await vi.waitFor(() => expect(laneNames()).toHaveLength(2));
      await vi.waitFor(() => expect(api.signalWindow.mock.lastCall![5]).toBe("waveform-1"));
      await flush();
      await listen();
      api.probeNode.mockClear();
    });

    // Its own design can be another than the one main shows.
    it("asks main's session, and sends the answer to main", async () => {
      await openMenu(1);
      expect(api.probeNode.mock.calls).toEqual([[lane(1), null]]);
      choose("Show in source");
      await openMenu(1);
      choose("Show in schematic");
      await flush();
      expect(sent.map((s) => [s.origin, s.targets, s.dest])).toEqual([
        ["waveform-1", ["source"], null],
        ["waveform-1", ["schematic"], null],
      ]);
      expect($("source").childElementCount).toBe(0); // not in this window
    });

    it("says whose design a signal is not in", async () => {
      api.probeNode.mockResolvedValueOnce(null);
      await openMenu(1);
      expect(offered()).toEqual(both(false, " (not in the main window's design)"));
    });

    it("closes the menu when main loads a design", async () => {
      await openMenu(1);
      menuOpen();
      await bus.designLoaded.publish("other");
      expect($("ctxmenu").style.display).toBe("none");
      expect(laneNames()).toHaveLength(2);
    });
  });
});

describe("popping out the waveform (#343)", () => {
  const seeded = () => localStorage.getItem("detach:waveform-1:wave")!;
  const popOut = async () => {
    $("pop-waveform").click();
    await vi.waitFor(() => expect(windows.opened).toHaveBeenCalled());
  };
  /** Continue as the window the last pop-out opened. */
  const enterPopOut = async () => {
    await bootPage(windows.opened.mock.lastCall![1]);
    await vi.waitFor(() => expect($("wave-picker-sigs").children.length).toBeGreaterThan(0));
  };
  const logged = () => $("status-log").textContent;
  /** Set a marker `x` percent along the ruler. */
  const at = (x: number, button: string) => {
    const ruler = $("wave-list").querySelector<HTMLElement>(".wave-ruler")!;
    ruler.getBoundingClientRect = () => ({ left: 0, width: 100 }) as DOMRect;
    const init = { bubbles: true, cancelable: true, clientX: x };
    if (button === "right") ruler.dispatchEvent(new MouseEvent("contextmenu", init));
    else for (const e of ["mousedown", "mouseup"]) ruler.dispatchEvent(new MouseEvent(e, init));
  };
  const readout = () => $("wave-readout").textContent;

  beforeEach(async () => {
    useSignals();
    await load();
    await pick("top.bus.valid");
    await pick("top.bus");
    await pick("top.state");
  });

  it("shows the same groups, lanes and sub-buses, with values of its own session", async () => {
    subBus(1, 15, 8);
    subBus(2, 3, 0); // a sub-bus of the sub-bus
    laneMenu(0);
    choose("Add another view");
    toGroup(5, "Group");
    const shown = [
      "Group",
      "top.bus.valid", "1",
      "top.bus.valid", "1",
      "top.bus", "ab12",
      "top.bus[15:8]", "ab",
      "top.bus[15:8][3:0]", "b",
      "Group",
      "top.state", "BUSY",
      "Group — drop signals here",
    ];
    await vi.waitFor(() => expect(pane()).toEqual(shown));

    await popOut();
    expect(windows.opened).toHaveBeenCalledWith(
      "waveform-1",
      "index.html?pane=waveform&win=waveform-1",
    );
    api.signalWindow.mockClear();
    await enterPopOut();
    await vi.waitFor(() => expect(pane()).toEqual(shown));
    // Each unique (signal, slice) pair fetches one bounded window on the pop-out session,
    // without downloading full-history signalValues (#423).
    expect(api.signalValues).not.toHaveBeenCalled();
    expect(
      api.signalWindow.mock.calls.map(([ref, , , , slice, s]) => [ref, slice ?? null, s]),
    ).toEqual([
      [5, null, "waveform-1"],
      [6, null, "waveform-1"],
      [6, { hi: 15, lo: 8 }, "waveform-1"],
      [6, { hi: 11, lo: 8 }, "waveform-1"],
      [7, null, "waveform-1"],
    ]);
  });

  it("tells what is added in the pop-out from what came along", async () => {
    await popOut();
    await enterPopOut();
    await vi.waitFor(() => expect(pane()).toContain("BUSY"));
    laneMenu(2);
    choose("Add another view");
    removeLane(3); // found by its key, as is the group's number below
    expect(laneNames()).toEqual(["top.bus.valid", "top.bus", "top.state"]);
    toGroup(2, "Group");
    const groups = [...$("wave-list").querySelectorAll(".wave-group-name")].map(
      (e) => /^Group \d+/.exec(e.textContent!)![0],
    );
    expect(new Set(groups).size).toBe(3);
  });

  it("names the lanes and can be used while their values are fetched", async () => {
    await popOut();
    const slow = deferred<ArrayBuffer>();
    api.signalWindow.mockReturnValueOnce(slow.promise);
    await enterPopOut();
    await vi.waitFor(() => expect(api.signalWindow).toHaveBeenCalled());
    expect(pane().slice(1, -1)).toEqual(["top.bus.valid", "", "top.bus", "", "top.state", ""]);
    $("wave-zoom-in").click(); // into nothing yet: must not outlast the wait
    dialog.open.mockResolvedValue(null);
    $("load-trace").click();
    await vi.waitFor(() => expect(dialog.open).toHaveBeenCalled());

    slow.resolve(encodeMockWindow(trace[5], 0, 10, 800, undefined, 10));
    await vi.waitFor(() =>
      expect(pane().slice(1, -1)).toEqual([
        "top.bus.valid", "1", "top.bus", "ab12", "top.state", "BUSY",
      ]),
    );
    at(100, "left");
    await vi.waitFor(() => expect(readout()).toBe("A 10"));
  });

  it("keeps the lanes' names when its design does not load", async () => {
    await popOut();
    api.forkSession.mockResolvedValue(null);
    api.loadDesign.mockRejectedValue("no such file");
    api.probeNode.mockRejectedValue("no design loaded");
    await bootPage(windows.opened.mock.lastCall![1]);
    await vi.waitFor(() => expect(logged()).toContain("pane load failed: no such file"));
    await flush();
    expect(laneNames()).toEqual(["top.bus.valid", "top.bus", "top.state"]);
  });

  it("keeps the view, the markers, the unit and a folded group", async () => {
    trace[5] = changes(...Array.from({ length: 101 }, (_, i) => String(i % 2)));
    api.traceTimescale.mockResolvedValue({ factor: 1, unit: "ns" });
    await load();
    for (const path of ["top.bus.valid", "top.bus", "top.state"]) await pick(path);
    ($("wave-unit") as HTMLSelectElement).value = "us";
    $("wave-unit").dispatchEvent(new Event("change"));
    at(20, "left");
    at(60, "right");
    await vi.waitFor(() => expect(readout()).toBe("A 0.2 us   B 0.6 us   Δ 0.4 us"));
    for (let i = 0; i < 4; i++) $("wave-zoom-in").click();
    $("wave-list").querySelector<HTMLElement>(".wave-twist")!.click();

    await popOut();
    await enterPopOut();
    await vi.waitFor(() => expect(readout()).toBe("A 0.2 us   B 0.6 us   Δ 0.4 us"));
    expect(($("wave-unit") as HTMLSelectElement).value).toBe("us");
    expect(pane()).toEqual(["Group", "Group — drop signals here"]);
    $("wave-list").querySelector<HTMLElement>(".wave-twist")!.click();
    expect(laneNames()).toHaveLength(3);
    // Zoomed in about the middle: the left edge is no longer time 0.
    at(0, "left");
    await vi.waitFor(() => expect(readout()).toMatch(/^A 0\.3 us/));
  });

  it("does not store the values", async () => {
    await popOut();
    const before = seeded().length;
    trace[5] = changes(...Array.from({ length: 5000 }, (_, i) => String(i % 2)));
    await load();
    for (const path of ["top.bus.valid", "top.bus", "top.state"]) await pick(path);
    $("pop-waveform").click();
    await vi.waitFor(() => expect(windows.opened).toHaveBeenCalledTimes(2));
    expect(localStorage.getItem("detach:waveform-2:wave")!.length).toBe(before);
  });

  it("starts on the trace it was popped out from, whatever main loads next", async () => {
    ($("trace") as HTMLInputElement).value = "a.fst";
    await load();
    await pick("top.bus");
    await popOut();
    ($("trace") as HTMLInputElement).value = "b.fst";
    await load();
    api.loadDesign.mockClear();
    api.forkSession.mockClear();
    await enterPopOut();
    expect(api.forkSession.mock.lastCall![0]).toBe("waveform-1");
    expect(api.forkSession.mock.lastCall![1]).toBe("main");
    expect(api.forkSession.mock.lastCall![2]).toBe("a.fst");
    expect(api.loadDesign).not.toHaveBeenCalled();
    // A trace entry number means nothing to another session: the lane is found by path.
    expect(laneNames()).toEqual(["top.bus"]);
  });

  it("forks main's session without re-ingesting, falling back only when fork returns null (#421)", async () => {
    await popOut();
    api.loadDesign.mockClear();
    api.elaborateAndLoad.mockClear();
    api.forkSession.mockClear();
    await enterPopOut();
    expect(api.forkSession).toHaveBeenCalledOnce();
    expect(api.loadDesign).not.toHaveBeenCalled();
    expect(api.elaborateAndLoad).not.toHaveBeenCalled();

    // When main no longer holds the matching design, forkSession returns null and
    // the pop-out falls back to a full load.
    api.forkSession.mockResolvedValueOnce(null);
    await enterPopOut();
    expect(api.loadDesign).toHaveBeenCalledOnce();
  });

  it("unloads the detached waveform session when its window closes (#421)", async () => {
    await popOut();
    const onDestroyed = windows.listeners.get("waveform-1:tauri://destroyed");
    expect(onDestroyed).toBeTypeOf("function");
    onDestroyed!();
    expect(api.unloadDesign).toHaveBeenCalledWith("waveform-1");
  });

  it("looks a lane up by path, and names one its trace no longer has", async () => {
    await popOut();
    refs = { "top.bus.valid": 8, "top.state": 7 };
    trace[8] = changes("1", "0");
    await enterPopOut();
    await vi.waitFor(() =>
      expect(pane()).toEqual([
        "Group",
        "top.bus.valid", "0",
        "top.state", "BUSY",
        "Group — drop signals here",
      ]),
    );
    expect(logged()).toContain("top.bus");
  });

  it("no longer marks a lane as added when it fails to load", async () => {
    await popOut();
    const slow = deferred<ArrayBuffer>();
    api.signalWindow.mockReturnValueOnce(slow.promise);
    await enterPopOut();
    expect(pickerRow("top.bus.valid").classList.contains("added")).toBe(true);
    slow.reject(new Error("trace reader died"));
    await vi.waitFor(() => expect(laneNames()).toEqual(["top.bus", "top.state"]));
    expect(pickerRow("top.bus.valid").classList.contains("added")).toBe(false);
  });

  it("keeps a signal appended while the lanes are being fetched", async () => {
    await popOut();
    const slow = deferred<ArrayBuffer>();
    api.signalWindow.mockReturnValueOnce(slow.promise);
    refs["top.late"] = 5;
    await bootPage(windows.opened.mock.lastCall![1]);
    await vi.waitFor(() => expect(api.signalWindow).toHaveBeenCalled());
    await bus.publish(
      bus.crossProbeSelection(signal("top.late"), ["waveform"], "main", "waveform-1"),
    );
    await flush();
    slow.resolve(encodeMockWindow(trace[5], 0, 10, 800, undefined, 10));
    await vi.waitFor(() =>
      expect(laneNames()).toEqual(["top.bus.valid", "top.bus", "top.state", "top.late"]),
    );
  });

  it("says so when the state cannot be stored, and opens no empty window", async () => {
    failWrites();
    $("pop-waveform").click();
    await flush();
    expect($("status-log").querySelector(".log-error")!.textContent).toContain("quota exceeded");
    expect(windows.opened).not.toHaveBeenCalled();
    expect(laneNames()).toHaveLength(3);
  });

  it("redraws on a new trace even when that cannot be stored", async () => {
    await popOut();
    await enterPopOut();
    dialog.open.mockResolvedValue("other.fst");
    trace[7] = changes("0", "0");
    trace[5] = changes("1", "0");
    failWrites();
    $("load-trace").click();
    await vi.waitFor(() => expect(logged()).toContain("loaded trace other.fst"));
    expect(api.loadTrace).toHaveBeenCalledWith("other.fst", "waveform-1");
    await vi.waitFor(() => expect(pane().slice(0, 3)).toEqual(["Group", "top.bus.valid", "0"]));
    expect(logged()).toContain("quota exceeded");
    expect($("wave-pane").classList.contains("active")).toBe(true);
  });

  it("stores the trace a pop-out swaps to", async () => {
    await popOut();
    await enterPopOut();
    dialog.open.mockResolvedValue("other.fst");
    $("load-trace").click();
    await vi.waitFor(() => expect(logged()).toContain("loaded trace other.fst"));
    await enterPopOut(); // the same window, reloaded
    expect(api.forkSession.mock.lastCall![2]).toBe("other.fst");
    expect(laneNames()).toEqual(["top.bus.valid", "top.bus", "top.state"]);
  });

  it("shows what the previous version stored", async () => {
    await popOut();
    const snap = JSON.parse(seeded());
    const values = [{ time: 0, value: "00" }, { time: 10, value: "10" }];
    snap.groups[0].waves = [
      { key: 1, ref: 6, name: "old", path: "top.bus", values, radix: "hex" },
      // It gave a sub-bus of a sub-bus no path.
      { key: 2, ref: -1, name: "old[3:0][1:0]", values, radix: "hex" },
    ];
    localStorage.setItem("detach:waveform-1:wave", JSON.stringify(snap));
    await enterPopOut();
    await vi.waitFor(() =>
      expect(pane().slice(0, 5)).toEqual(["Group", "old", "ab12", "old[3:0][1:0]", "2"]),
    );

    // So there is nothing to look its signal up by (#321).
    api.probeNode.mockClear();
    laneMenu(1);
    await flush();
    const why = " (its place in the design is not known)";
    const items = [...document.querySelectorAll("#ctxmenu .ctx-item.disabled")];
    expect(items.map((i) => i.textContent)).toEqual([
      `Show in source${why}`,
      `Show in schematic${why}`,
    ]);
    expect(api.probeNode).not.toHaveBeenCalled();
  });
});

describe("popping out the schematic (#343)", () => {
  it("restores the trace walk", async () => {
    $("mode-trace").click();
    await showInSchematic(probe(0, "top.s"));
    const steps = api.traceGraph.mock.lastCall![0];
    expect(steps).toHaveLength(1);
    $("pop-schematic").click();
    await vi.waitFor(() => expect(windows.opened).toHaveBeenCalled());
    api.traceGraph.mockClear();
    await bootPage(windows.opened.mock.lastCall![1]);
    await vi.waitFor(() => expect(api.traceGraph).toHaveBeenCalled());
    expect(api.traceGraph.mock.lastCall![0]).toEqual(steps);
  });

  it("shows the scope and says so when the walk cannot be read", async () => {
    localStorage.setItem("detach:schematic-1:scope", "top");
    localStorage.setItem("detach:schematic-1:trace", "{");
    await bootPage("index.html?pane=schematic&win=schematic-1");
    await vi.waitFor(() =>
      expect($("status-log").textContent).toContain("ignoring an unreadable trace snapshot"),
    );
    expect(api.scopeGraph.mock.lastCall![0]).toBe("top");
  });

  it("says so when the state cannot be stored", async () => {
    failWrites();
    $("pop-schematic").click();
    await flush();
    expect($("status-log").querySelector(".log-error")!.textContent).toContain("quota exceeded");
    expect(windows.opened).not.toHaveBeenCalled();
  });
});

describe("errors and menus in a pop-out (#342)", () => {
  const notices = () =>
    [...$("notice-list").children].map((e) => e.querySelector(".log-msg")!.textContent);
  const active = (id: string) => $(id).classList.contains("active");
  /** Boot as a waveform pop-out showing one lane. */
  const enterWaveform = async () => {
    useSignals();
    await load();
    await pick("top.bus.valid");
    $("pop-waveform").click();
    await vi.waitFor(() => expect(windows.opened).toHaveBeenCalled());
    await bootPage(windows.opened.mock.lastCall![1]);
    await vi.waitFor(() => expect(pane().slice(1, 3)).toEqual(["top.bus.valid", "1"]));
  };
  /** Boot as a schematic pop-out showing one box, `top.u`. */
  const enterSchematic = async () => {
    localStorage.setItem("detach:schematic-1:scope", "top");
    api.scopeGraph.mockImplementation(async (root: string) => ({
      root,
      nodes: [{ id: 2, path: "top.u", label: "u", kind: "Instance", ports: [], expandable: true }],
      edges: [],
    }));
    await bootPage("index.html?pane=schematic&win=schematic-1");
    await vi.waitFor(() => expect($("schematic").querySelector("svg")).not.toBeNull());
  };
  const loadTrace = async (reply: () => Promise<void>) => {
    api.loadTrace.mockImplementationOnce(reply);
    dialog.open.mockResolvedValue("other.fst");
    const calls = api.loadTrace.mock.calls.length;
    $("load-trace").click();
    await vi.waitFor(() => expect(api.loadTrace.mock.calls.length).toBe(calls + 1));
    await flush();
  };
  const badTrace = () => loadTrace(() => Promise.reject("not a waveform"));
  const rightClickBox = async () => {
    const box = $("schematic").querySelector("[data-node-id='2']")!;
    box.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    await flush();
  };

  it("shows a bad trace beside the waveform, until dismissed", async () => {
    await enterWaveform();
    expect(notices()).toEqual([]);
    await badTrace();
    expect(notices()).toEqual(["trace load failed: not a waveform"]);
    expect($("notice-list").getAttribute("role")).toBe("alert"); // screen readers say it
    expect(active("wave-pane")).toBe(true);
    expect(laneNames()).toEqual(["top.bus.valid"]);
    $("notice-close").click();
    expect(notices()).toEqual([]);
  });

  it("lists a repeated message once, the newest first", async () => {
    await enterWaveform();
    await badTrace();
    dialog.open.mockRejectedValueOnce("no portal");
    $("load-trace").click();
    await vi.waitFor(() => expect(notices()).toHaveLength(2));
    expect(notices()[0]).toBe("file dialog failed: no portal");
    await badTrace();
    expect(notices()).toEqual([
      "trace load failed: not a waveform",
      "file dialog failed: no portal",
    ]);
  });

  it("drops the message once a trace loads, but not what that load has to say", async () => {
    await enterWaveform();
    await badTrace();
    failWrites();
    await loadTrace(async () => {});
    await vi.waitFor(() => expect($("status-log").textContent).toContain("loaded trace other"));
    expect(notices()).toEqual(["could not save this window's state: Error: quota exceeded"]);
  });

  it("shows an error in a schematic pop-out", async () => {
    await enterSchematic();
    api.probeNode.mockRejectedValue("no design loaded");
    await rightClickBox();
    expect(notices()).toEqual(["probe failed: no design loaded"]);
    expect(active("schematic-pane")).toBe(true);
  });

  it("says so when a scope cannot be opened", async () => {
    await enterSchematic();
    api.scopeGraph.mockRejectedValueOnce("scope not found: top.u");
    const box = $("schematic").querySelector("[data-node-id='2']")!;
    box.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    await flush();
    expect(notices()).toEqual(["could not show u: scope not found: top.u"]);
    expect($("schematic").querySelector("svg")).not.toBeNull();
  });

  it("shows a warning in a schematic pop-out", async () => {
    localStorage.setItem("detach:schematic-1:trace", "{");
    await enterSchematic();
    expect(notices()).toEqual(["ignoring an unreadable trace snapshot for schematic-1"]);
  });

  it("still switches to the Status tab in the main window", async () => {
    useSignals();
    await load();
    $("show-waveform").click();
    await badTrace();
    expect(active("status-pane")).toBe(true);
    expect($("status-log").querySelector(".log-error")!.textContent).toContain("not a waveform");
    expect(notices()).toEqual([]);
  });

  const inWaveform = async () => laneMenu(0);
  it.each([
    [
      "the main window",
      async () => {
        useSignals();
        await load();
        await pick("top.bus.valid");
      },
      inWaveform,
    ],
    ["a waveform pop-out", enterWaveform, inWaveform],
    ["a schematic pop-out", enterSchematic, rightClickBox],
  ])("closes a menu on Escape and on a click elsewhere in %s", async (_, enter, openMenu) => {
    await enter();
    await openMenu();
    menuOpen();
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect($("ctxmenu").style.display).toBe("none");
    await openMenu();
    menuOpen();
    $("panes").click();
    expect($("ctxmenu").style.display).toBe("none");
    // A tree arrow and a trace's expand button stop the click from reaching the document.
    const button = document.createElement("button");
    button.onclick = (e) => e.stopPropagation();
    $("panes").append(button);
    await openMenu();
    menuOpen();
    button.click();
    expect($("ctxmenu").style.display).toBe("none");
  });
});

describe("clicking in a source file that is not plain ASCII (#344)", () => {
  const TEXT = "\ufeff// \u00a9 Andr\ufffd\r\n\r\n/* \u{1f600} */ x = sig;\rend";
  /** Put the caret on `sig`, whose line the browser sees as several tokens. */
  const caretOnSig = (pane: string) => {
    const line = $(pane).querySelectorAll(".line")[2];
    const token = [...line.childNodes].find((n) => n.textContent!.includes("sig"))!;
    const node = token.firstChild ?? token;
    caretAt(node, node.textContent!.indexOf("sig"));
    return line as HTMLElement;
  };

  beforeEach(async () => {
    files = [...files, { id: 1, path: "foo.cpp", language: "cpp" }];
    texts = { 0: TEXT, 1: TEXT };
    api.nameRefs.mockResolvedValue([{ line: 3, col: 14, len: 3, cls: "signal" }]);
    await load();
    await showInSource(probe(0));
  });

  it.each([
    ["source", 0],
    ["csrc", 1],
  ])("sends the line and column of a right-click in #%s", async (pane, file) => {
    const line = caretOnSig(pane);
    line.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
    expect(api.probeSource.mock.calls).toEqual([[file, 3, 14, "top"]]);
  });

  it("sends the line and column of a left-click in the C/C++ pane", () => {
    caretOnSig("csrc").click();
    expect(api.probeSource.mock.calls).toEqual([[1, 3, 14, "top"]]);
  });

  it("takes a click on a line number as one on the start of the line", () => {
    const line = $("source").querySelectorAll(".line")[2];
    caretAt(line.querySelector(".ln")!.firstChild!, 1);
    line.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
    expect(api.probeSource.mock.calls).toEqual([[0, 3, 1, "top"]]);
  });

  it("colors the name the model has there", () => {
    const names = [...$("source").querySelectorAll(".tok-name-signal")];
    expect(names.map((n) => n.textContent)).toEqual(["sig"]);
  });
});

describe("right-clicking a source name with several copies (#327)", () => {
  const lanes = (n: number) =>
    probe(0, `top.g[${n}].s`, [node(`top.g[${1 - n}].s`)]);
  const picker = () => $("picker").style.display;

  beforeEach(async () => {
    await showInSource(probe(0));
    api.probeSource.mockResolvedValue(lanes(0));
    await rightClick("source");
    await vi.waitFor(menuOpen);
    expect(picker()).toBe("block");
  });

  it("reopens the menu on the copy picked", async () => {
    api.probeNode.mockResolvedValue(lanes(1));
    $("picker").querySelector<HTMLElement>(".alt")!.click();
    await vi.waitFor(() => expect($("picker").textContent).toContain("top.g[0].s"));
    menuOpen();

    $("ctxmenu").querySelector<HTMLElement>(".ctx-item")!.click(); // Show in schematic
    await flush();
    expect(api.scopeGraph).toHaveBeenCalled();
    expect(api.probeNode).toHaveBeenCalledWith("top.g[1].s", "top");
  });

  it.each([
    ["Escape", () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }))],
    ["a click elsewhere", () => document.body.click()],
    ["a menu choice", () => $("ctxmenu").querySelector<HTMLElement>(".ctx-item")!.click()],
  ])("closes the list with the menu on %s", async (_, dismiss) => {
    dismiss();
    await flush();
    expect($("ctxmenu").style.display).toBe("none");
    expect(picker()).toBe("none");
  });

  it("leaves the list of a source jump up", async () => {
    await showInSource(lanes(0));
    document.body.click();
    expect(picker()).toBe("block");
  });

  it("drops a pick the load overtook", async () => {
    const slow = deferred<ProbeResponse>();
    api.probeNode.mockReturnValue(slow.promise);
    $("picker").querySelector<HTMLElement>(".alt")!.click();
    await load();
    slow.resolve(lanes(1));
    await new Promise((r) => setTimeout(r, 50));
    expect($("ctxmenu").style.display).toBe("none");
    expect(picker()).toBe("none");
  });
});

// Loads, trace swaps and source reads leave the window live, so other actions fall in
// between their start and their end.
describe("acting while a load or a trace swap runs (#337)", () => {
  const disabled = () =>
    ["load", "load-trace"].map((id) => ($(id) as HTMLButtonElement).disabled);

  // The backend's current trace. A signal has another number in each.
  let trace: string;
  const refs: Record<string, number> = { old: 1, new: 2 };
  const wave = () => ({ in_trace: true, var_ref: 0, signal_ref: refs[trace], full_name: "s" });
  const append = (resp: ProbeResponse) =>
    bus.publish(bus.crossProbeSelection(resp, ["waveform"], "main", "main"));
  const lanes = () => $("wave-list").querySelectorAll(".wave-track").length;

  beforeEach(() => {
    trace = "old";
    api.probeNode.mockImplementation(async (path: string) => ({ ...probe(0, path), wave: wave() }));
    bindTraceMocks(() => changes("1"), () => 10);
    dialog.open.mockResolvedValue("new.vcd");
  });

  it("allows one load or trace swap at a time", async () => {
    const swap = deferred<void>();
    api.loadTrace.mockReturnValueOnce(swap.promise);
    $("load-trace").click();
    await vi.waitFor(() => expect(api.loadTrace).toHaveBeenCalledOnce());
    expect(disabled()).toEqual([true, true]);
    swap.resolve();
    await vi.waitFor(() => expect(disabled()).toEqual([false, false]));

    const load = deferred<Loaded>();
    api.loadDesign.mockReturnValueOnce(load.promise);
    $("load").click();
    expect(disabled()).toEqual([true, true]);
    load.resolve(loaded());
    await vi.waitFor(() => expect(disabled()).toEqual([false, false]));
  });

  it.each([
    ["the swap fails", () => api.loadTrace.mockRejectedValueOnce("not a trace")],
    ["no file is picked", () => dialog.open.mockResolvedValueOnce(null)],
  ])("allows another one after %s", async (_, given) => {
    given();
    $("load-trace").click();
    expect(disabled()).toEqual([true, true]);
    await vi.waitFor(() => expect(disabled()).toEqual([false, false]));
  });

  it("appends a signal asked for during a swap from the new trace", async () => {
    const swap = deferred<void>();
    api.loadTrace.mockReturnValueOnce(swap.promise);
    $("load-trace").click();
    await vi.waitFor(() => expect(api.loadTrace).toHaveBeenCalledOnce());
    await append({ ...probe(0), wave: wave() } as ProbeResponse);
    await flush();

    trace = "new";
    swap.resolve();
    await vi.waitFor(() => expect(lanes()).toBe(1));
    expect(api.signalWindow.mock.calls.map(([ref]) => ref)).toEqual([2]);
  });

  it("does not use a signal number from before the swap", async () => {
    const menu = { ...probe(0), wave: wave() } as ProbeResponse; // a menu left open
    trace = "new";
    $("load-trace").click();
    await vi.waitFor(() => expect($("status-log").textContent).toContain("loaded trace"));
    await append(menu);
    await vi.waitFor(() => expect(lanes()).toBe(1));
    expect(api.signalWindow.mock.calls.map(([ref]) => ref)).toEqual([2]);
  });

  // Lanes and their menu. A signal's value in the old trace is 1, in the new one 0.
  const laneValues = () =>
    [...$("wave-list").querySelectorAll(".wave-val-lbl")].map((l) => l.textContent);
  const laneName = (i: number) => $("wave-list").querySelectorAll(".wave-row-name")[i];
  const choose = (label: string) =>
    [...document.querySelectorAll<HTMLElement>("#ctxmenu .ctx-item")]
      .find((i) => i.textContent === label)
      ?.click();
  const startSwap = async () => {
    const swap = deferred<void>();
    api.loadTrace.mockReturnValueOnce(swap.promise);
    $("load-trace").click();
    await vi.waitFor(() => expect(api.loadTrace).toHaveBeenCalledOnce());
    return () => {
      trace = "new";
      swap.resolve();
    };
  };
  const swapped = async () => {
    await vi.waitFor(() => expect($("status-log").textContent).toContain("loaded trace"));
    await frame(); // draws the values
  };

  describe("with a lane", () => {
    beforeEach(async () => {
      bindTraceMocks((ref: number) => changes(ref === refs.old ? "1" : "0"), () => 10);
      await append(probe(0));
      await vi.waitFor(() => expect(laneValues()).toEqual(["1"]));
    });

    it("closes a lane menu that was opened for the old trace", async () => {
      const finish = await startSwap();
      laneName(0).dispatchEvent(new MouseEvent("contextmenu"));
      menuOpen();
      finish();
      await swapped();
      expect($("ctxmenu").style.display).toBe("none");
      expect(laneValues()).toEqual(["0"]);
    });

    // The backend is on the new trace, but the lanes are still being looked up in it.
    it.each([
      ["removed", () => $("wave-list").querySelectorAll<HTMLElement>(".wave-btn")[2].click(), []],
      [
        "cloned",
        () => {
          laneName(0).dispatchEvent(new MouseEvent("contextmenu"));
          choose("Add another view");
        },
        ["0", "0"],
      ],
      [
        "dragged to another group",
        () => {
          laneName(0).dispatchEvent(new Event("dragstart"));
          const empty = $("wave-list").querySelector(".drop-zone")!;
          empty.dispatchEvent(new Event("dragover"));
          empty.dispatchEvent(new Event("drop"));
        },
        ["0"],
      ],
    ])("keeps a lane %s while the swap ends as it is", async (_, act, values) => {
      const slow = deferred<ArrayBuffer>();
      const finish = await startSwap();
      api.signalWindow.mockClear();
      api.signalWindow.mockReturnValueOnce(slow.promise);
      finish();
      await vi.waitFor(() => expect(api.signalWindow).toHaveBeenCalledOnce());
      act();
      expect(laneValues()).toHaveLength(values.length);
      slow.resolve(encodeMockWindow(changes("0"), 0, 10, 800, undefined, 10));
      await swapped();
      expect(laneValues()).toEqual(values);
    });

    it("appends the next signal after one that failed", async () => {
      api.probeNode.mockRejectedValueOnce("no answer");
      await append(probe(0, "top.bad"));
      const other = { ...wave(), signal_ref: 7 };
      api.probeNode.mockResolvedValueOnce({ ...probe(0, "top.t"), wave: other });
      await append(probe(0, "top.t"));
      await vi.waitFor(() => expect(lanes()).toBe(2));
    });
  });

  it("drops a signal whose design the load replaced", async () => {
    const slow = deferred<ArrayBuffer>();
    api.signalWindow.mockReturnValueOnce(slow.promise);
    await append({ ...probe(0), wave: wave() } as ProbeResponse);
    await flush();
    await load();
    slow.resolve(encodeMockWindow(changes(), 0, 1, 800));
    await flush();
    expect(lanes()).toBe(0);
  });

  async function bootWavePopOut() {
    localStorage.setItem(
      "detach:waveform-1:wave",
      JSON.stringify({ load: { mode: "model", model: "m", trace: "t", excluded: [], srcRoot: "" } }),
    );
    await bootPage("?pane=waveform&win=waveform-1");
  }

  it("allows a waveform window one trace swap at a time", async () => {
    await bootWavePopOut();
    const swap = deferred<void>();
    api.loadTrace.mockReturnValueOnce(swap.promise);
    $("load-trace").click();
    expect(disabled()).toEqual([true, true]);
    $("load-trace").click();
    await vi.waitFor(() => expect(api.loadTrace).toHaveBeenCalledOnce());
    swap.resolve();
    await vi.waitFor(() => expect(disabled()).toEqual([false, false]));
    expect(api.loadTrace.mock.calls).toEqual([["new.vcd", "waveform-1"]]);
  });

  it("keeps what a waveform window is sent while its session loads", async () => {
    const slow = deferred<Loaded>();
    api.forkSession.mockReturnValueOnce(slow.promise);
    await bootWavePopOut();
    api.probeNode.mockClear();
    await bus.publish(bus.crossProbeSelection(probe(0), ["waveform"], "main", "waveform-1"));
    await flush();
    expect(api.probeNode).not.toHaveBeenCalled(); // it has no session to answer yet

    slow.resolve(loaded());
    await vi.waitFor(() => expect(lanes()).toBe(1));
  });

  it("shows the last source jump, not the last one to be read", async () => {
    files = [...files, { id: 1, path: "slow.sv" }];
    await load();
    const slow = deferred<string>();
    api.sourceText.mockReturnValueOnce(slow.promise);
    await showInSource(probe(1, "top.slow", [node("top.old")]));
    await showInSource(probe(0));
    expect(shown("source")).toEqual(["module old;"]);

    slow.resolve("module slow;");
    await flush();
    expect(shown("source")).toEqual(["module old;"]);
    expect($("picker").style.display).toBe("none");
  });

  it("does not let the names setting cancel a source jump", async () => {
    files = [...files, { id: 1, path: "slow.sv", language: "systemverilog" }];
    await load();
    await showInSource(probe(0));
    const slow = deferred<string>();
    api.sourceText.mockReturnValueOnce(slow.promise);
    await showInSource(probe(1, "top.slow"));
    $("set-semantic-names").dispatchEvent(new Event("change"));
    await flush();
    expect(shown("source")).toEqual(["module old;"]);

    slow.resolve("module slow;");
    await flush();
    expect(shown("source")).toEqual(["module slow;"]);
  });

  it.each([
    ["a tree jump", () => bus.publish(bus.scopeSelection("top.old"))],
    ["a schematic jump", () => bus.publish(bus.crossProbeSelection(probe(0, "top.old"), ["schematic"]))],
  ])("drops %s the load overtook", async (_, jump) => {
    const slow = deferred<unknown>();
    api.scopeGraph.mockReturnValueOnce(slow.promise);
    await jump();
    await load();
    slow.resolve({ root: "top.old", nodes: [], edges: [] });
    await flush();
    expect($("breadcrumb").textContent).toBe("top");
  });

  it("does not report a tree jump that failed after the load overtook it", async () => {
    const slow = deferred<unknown>();
    api.scopeGraph.mockReturnValueOnce(slow.promise);
    await bus.publish(bus.scopeSelection("top.old"));
    await load();
    slow.reject("scope not found: top.old");
    await flush();
    expect($("status-log").textContent).not.toContain("could not show");
  });
});

describe("redrawing the waveform (#333)", () => {
  it("draws once per animation frame, from the latest state", async () => {
    bindTraceMocks(() => changes("0", "1"), () => 10);
    const wave = { in_trace: true, signal_ref: 1, full_name: "top.s" };
    const resp = { ...probe(0), wave } as unknown as ProbeResponse;
    api.probeNode.mockResolvedValueOnce(resp);
    await bus.publish(bus.crossProbeSelection(resp, ["waveform"]));
    await vi.waitFor(() => expect($("wave-list").querySelector(".wave-track")).not.toBeNull());
    await new Promise((r) => requestAnimationFrame(r));

    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb));
    const draws = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    try {
      const track = $("wave-list").querySelector(".wave-track")!;
      for (let i = 0; i < 3; i++) $("wave-zoom-in").click();
      track.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })); // marker B
      expect(draws).not.toHaveBeenCalled();
      expect(frames).toHaveLength(1);
      frames.shift()!(0);
      expect(draws).toHaveBeenCalledTimes(2); // the ruler and the one lane
      expect($("wave-readout").textContent).toMatch(/^B /);

      $("wave-zoom-reset").click();
      expect(frames).toHaveLength(1); // the next change asks for a frame again
    } finally {
      draws.mockRestore();
      vi.stubGlobal("requestAnimationFrame", raf);
    }
  });
});

describe("dense-scope LoD and layout cache (#425)", () => {
  it("surfaces LoD compression in the banner, renders stubs/badges, and expands on click or dblclick", async () => {
    const lodGraph = {
      root: "top",
      nodes: [
        {
          id: 1,
          kind: "GenBlock",
          label: "g_tile[0..15]",
          path: "top.g_tile",
          expandable: true,
          module: "tile",
          arrayCount: 16,
          ports: [{ id: 10, name: "clk", side: "west" as const, path: "top.clk", stub: "clk" }],
        },
        {
          id: 2,
          kind: "Comb",
          label: "comb",
          path: "top.$comb",
          expandable: true,
          gateCount: 120,
          ports: [],
        },
      ],
      edges: [],
      stubbedNets: [{ name: "clk", path: "top.clk", fanout: 32 }],
      foldedArrays: [{ label: "g_tile[0..15]", path: "top.g_tile", count: 16 }],
      collapsedBlocks: [{ path: "top.$comb", gates: 120 }],
    };
    api.scopeGraph.mockResolvedValue(lodGraph);
    await load();
    await vi.waitFor(() => expect($("schematic").querySelector("svg")).not.toBeNull());

    // LoD banner explicitly lists stubbed nets, folded arrays, and collapsed gate blocks.
    const banner = $("trace-banner");
    expect(banner.hidden).toBe(false);
    expect(banner.textContent).toContain("1 global net stubbed (clk)");
    expect(banner.textContent).toContain("1 array folded (16 instances)");
    expect(banner.textContent).toContain("1 logic block collapsed (120 gates)");

    // Pin stub carries canonical net path; folded array gets stacked card & ×16 badge;
    // collapsed block gets +120 gates badge.
    const stubEl = $("schematic").querySelector<SVGTextElement>(".pin-stub")!;
    expect(stubEl).not.toBeNull();
    expect(stubEl.dataset.netPath).toBe("top.clk");
    expect($("schematic").querySelector(".array-stack")).not.toBeNull();
    const sublabels = [...$("schematic").querySelectorAll(".box-sublabel")].map((e) => e.textContent);
    expect(sublabels).toContain("(tile) ×16");
    expect(sublabels).toContain("+120 gates");

    // Double-clicking the folded array expands it via expandedArrays (does not drill).
    const arrRect = $("schematic").querySelector<SVGRectElement>('rect.box[data-node-id="1"]')!;
    arrRect.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    await vi.waitFor(() =>
      expect(api.scopeGraph).toHaveBeenLastCalledWith(
        "top",
        undefined,
        "process-level",
        expect.objectContaining({ expandedArrays: ["top.g_tile"] }),
      ),
    );

    // Double-clicking the collapsed logic block adds it to expandedBlocks.
    await vi.waitFor(() =>
      expect($("schematic").querySelector('rect.box[data-node-id="2"]')).not.toBeNull(),
    );
    const blkRect = $("schematic").querySelector<SVGRectElement>('rect.box[data-node-id="2"]')!;
    blkRect.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    await vi.waitFor(() =>
      expect(api.scopeGraph).toHaveBeenLastCalledWith(
        "top",
        undefined,
        "process-level",
        expect.objectContaining({
          expandedArrays: ["top.g_tile"],
          expandedBlocks: ["top.$comb"],
        }),
      ),
    );

    // Clicking "Show all wires" disables globalFanout stubbing for this scope.
    const showAll = [...banner.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all wires"),
    )!;
    showAll.click();
    await vi.waitFor(() =>
      expect(api.scopeGraph).toHaveBeenLastCalledWith(
        "top",
        undefined,
        "process-level",
        expect.objectContaining({ globalFanout: 0 }),
      ),
    );

    // Clicking "Reset LoD" clears the per-scope override (reverts to default 3-arg call).
    const resetBtn = [...banner.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Reset LoD"),
    )!;
    resetBtn.click();
    await vi.waitFor(() =>
      expect(api.scopeGraph).toHaveBeenLastCalledWith("top", undefined, "process-level"),
    );
  });

  it("reuses the LRU layout cache on revisit and clears it on design reload", async () => {
    const elkMod = await import("./elk");
    const layoutSpy = vi.fn(async (g: any) => ({
      ...g,
      width: 200,
      height: 120,
      children: (g.children ?? []).map((c: any, i: number) => ({ ...c, x: i * 100, y: 10 })),
      edges: [],
    }));
    elkMod._setElkFactoryForTest(async () => ({ layout: layoutSpy }));
    try {
      const topG = {
        root: "top",
        nodes: [{ id: 1, kind: "Instance", label: "u", path: "top.u", expandable: true, ports: [] }],
        edges: [],
      };
      const subG = {
        root: "top.u",
        nodes: [{ id: 2, kind: "Instance", label: "leaf", path: "top.u.leaf", expandable: false, ports: [] }],
        edges: [],
      };
      api.scopeGraph.mockImplementation(async (scope: string) => (scope === "top.u" ? subG : topG));

      await load();
      await vi.waitFor(() => expect($("schematic").querySelector("svg")).not.toBeNull());
      expect(layoutSpy).toHaveBeenCalledTimes(1);

      // Drill into top.u (cache miss -> layout #2).
      const box = $("schematic").querySelector<SVGRectElement>('rect.box[data-node-id="1"]')!;
      box.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
      await vi.waitFor(() => expect($("breadcrumb").textContent).toBe("top / u"));
      await vi.waitFor(() => expect(layoutSpy).toHaveBeenCalledTimes(2));

      // Return to top via breadcrumb (cache hit -> ELK NOT called again!).
      $("breadcrumb").querySelectorAll<HTMLElement>("span")[0].click();
      await vi.waitFor(() => expect($("breadcrumb").textContent).toBe("top"));
      await flush();
      expect(layoutSpy).toHaveBeenCalledTimes(2);

      // Reloading a design clears layoutCache -> layout #3.
      await load();
      await vi.waitFor(() => expect(layoutSpy).toHaveBeenCalledTimes(3));
    } finally {
      elkMod._setElkFactoryForTest(null);
    }
  });
});

describe("virtualized source pane, bounded file cache, and paginated pickers (#427)", () => {
  it("virtualizes large source files while preserving exact highlight and click line/col", async () => {
    const lines = Array.from({ length: 2000 }, (_, i) => `  wire sig_${i} = a_${i} & b_${i};`);
    api.sourceText.mockResolvedValueOnce(lines.join("\n"));
    api.nameRefs.mockResolvedValueOnce([]);
    const p = {
      ...probe(0),
      source: { file: 0, path: "big.sv", line: 1500, end_line: 1500, col: 1, offset: 0, end_offset: 1 },
    } as unknown as ProbeResponse;
    await bus.publish(bus.crossProbeSelection(p, ["source"]));
    await vi.waitFor(() => expect($("source").querySelector(".line.hl")).not.toBeNull());

    // Bounded DOM: far fewer than 2,000 .line divs are mounted.
    const rendered = $("source").querySelectorAll<HTMLElement>(".line");
    expect(rendered.length).toBeGreaterThan(20);
    expect(rendered.length).toBeLessThan(200);
    const hl = $("source").querySelector<HTMLElement>(".line.hl")!;
    expect(hl.dataset.lineIndex).toBe("1499");
    expect(hl.textContent).toContain("sig_1499");

    // Clicking inside a token of virtualized line 1500 sends exact 1-based line & col to probeSource.
    const textNode = [...hl.childNodes].find((n) => n.nodeType === Node.TEXT_NODE && n.textContent?.includes("sig_1499"))!;
    const offsetInNode = textNode.textContent!.indexOf("sig_1499");
    const doc = document as unknown as {
      caretRangeFromPoint?: (x: number, y: number) => { startContainer: Node; startOffset: number };
    };
    const origCaret = doc.caretRangeFromPoint;
    doc.caretRangeFromPoint = () => ({ startContainer: textNode, startOffset: offsetInNode });
    api.probeSource.mockResolvedValueOnce(null);
    try {
      hl.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 10, clientY: 10 }));
      await vi.waitFor(() => expect(api.probeSource).toHaveBeenCalled());
      const [fileArg, lineArg, colArg] = api.probeSource.mock.lastCall!;
      expect(fileArg).toBe(0);
      expect(lineArg).toBe(1500);
      // "  wire sig_1499..." -> "sig_1499" starts at 0-based index 7 -> 1-based column 8.
      expect(colArg).toBe(8);
    } finally {
      doc.caretRangeFromPoint = origCaret;
    }
  });

  it("evicts old files from the 16-entry JS LRU source cache", async () => {
    api.sourceText.mockImplementation(async (f: number) => `module m_${f}; endmodule`);
    api.nameRefs.mockResolvedValue([]);
    for (let f = 0; f < 17; f++) {
      const p = {
        ...probe(f),
        source: { file: f, path: `f${f}.sv`, line: 1, end_line: 1, col: 1, offset: 0, end_offset: 1 },
      } as unknown as ProbeResponse;
      await bus.publish(bus.crossProbeSelection(p, ["source"]));
      await vi.waitFor(() => expect($("source").textContent).toContain(`m_${f}`));
    }
    expect(api.sourceText).toHaveBeenCalledTimes(17);

    // File 16 is MRU -> cache hit (no new sourceText call).
    const hit16 = {
      ...probe(16),
      source: { file: 16, path: "f16.sv", line: 1, end_line: 1, col: 1, offset: 0, end_offset: 1 },
    } as unknown as ProbeResponse;
    await bus.publish(bus.crossProbeSelection(hit16, ["source"]));
    await flush();
    expect(api.sourceText).toHaveBeenCalledTimes(17);

    // File 0 was evicted -> cache miss (fetches again).
    const miss0 = {
      ...probe(0),
      source: { file: 0, path: "f0.sv", line: 1, end_line: 1, col: 1, offset: 0, end_offset: 1 },
    } as unknown as ProbeResponse;
    await bus.publish(bus.crossProbeSelection(miss0, ["source"]));
    await vi.waitFor(() => expect(api.sourceText).toHaveBeenCalledTimes(18));
  });

  it("paginates wide signal pickers and ambiguous-source pickers with explicit Show-more rows", async () => {
    const manySigs = Array.from({ length: 260 }, (_, i) => ({
      path: `top.sig_${i}`,
      name: `sig_${i}`,
      kind: "Var" as const,
      in_trace: true,
    }));
    api.scopeSignals.mockResolvedValue(manySigs);
    await load();

    // Waveform signal picker renders 200 rows + Show-more button.
    expect($("wave-picker-sigs").querySelectorAll(".snode")).toHaveLength(200);
    const sigMore = $("wave-picker-sigs").querySelector<HTMLButtonElement>(".show-more")!;
    expect(sigMore).not.toBeNull();
    sigMore.click();
    expect($("wave-picker-sigs").querySelectorAll(".snode")).toHaveLength(260);

    // Schematic palette paginates too (activate schematic tab so bare `a` hotkey opens it).
    document.querySelector<HTMLElement>('.tab[data-panel="schematic-pane"]')!.click();
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "a" }));
    await vi.waitFor(() => expect($("schem-palette-list").querySelectorAll(".snode")).toHaveLength(200));
    $("schem-palette-list").querySelector<HTMLButtonElement>(".show-more")!.click();
    expect($("schem-palette-list").querySelectorAll(".snode")).toHaveLength(260);

    // Ambiguous-source picker paginates alternatives too.
    const alts = Array.from({ length: 250 }, (_, i) => ({ id: i + 1, path: `top.g[${i}].x`, kind: "Var" }));
    const ambig = { ...probe(0), alternatives: alts } as unknown as ProbeResponse;
    await bus.publish(bus.crossProbeSelection(ambig, ["source"]));
    await vi.waitFor(() => expect($("picker").querySelectorAll(".alt")).toHaveLength(200));
    $("picker").querySelector<HTMLButtonElement>(".show-more")!.click();
    expect($("picker").querySelectorAll(".alt")).toHaveLength(250);
  });
});


