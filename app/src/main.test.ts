// @vitest-environment happy-dom
//
// Per-design state across a load (#325). The bug lived in the wiring — a cache nothing
// cleared, and fetches that outlive the design they were made for — so this boots the
// real main.ts against the real index.html, with only the Tauri transport faked.
import { beforeEach, describe, expect, it, vi } from "vitest";

import html from "../index.html?raw";
import type { NodeRef, ProbeResponse, SourceFile } from "./types";

const api = vi.hoisted(() => ({
  loadDesign: vi.fn(),
  hierarchyTree: vi.fn(),
  scopeSignals: vi.fn(),
  scopeGraph: vi.fn(),
  traceGraph: vi.fn(),
  traceTimescale: vi.fn(),
  sourceFiles: vi.fn(),
  sourceText: vi.fn(),
  nameRefs: vi.fn(),
  probeNode: vi.fn(),
  probeSource: vi.fn(),
  signalValues: vi.fn(),
  startupArgs: vi.fn(),
}));
vi.mock("./api", () => ({ api }));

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
const shown = (pane: string) =>
  [...$(pane).querySelectorAll(".line")].map((l) =>
    l.textContent!.slice(l.querySelector(".ln")!.textContent!.length),
  );

/** A promise settled by hand, for holding a backend call open across a load. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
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

/** Right-click the first character of a pane's first line (or the bare pane, if empty). */
async function rightClick(pane: string) {
  const line = $(pane).querySelector(".line");
  (document as unknown as { caretRangeFromPoint: unknown }).caretRangeFromPoint = () => {
    const range = document.createRange();
    range.setStart(line?.childNodes[1] ?? $(pane), 0);
    return range;
  };
  (line ?? $(pane)).dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
  await flush();
}

const menuOpen = () => expect($("ctxmenu").style.display).toBe("block");

let files: SourceFile[];
let texts: Record<number, string>;

beforeEach(async () => {
  vi.resetAllMocks();
  files = [{ id: 0, path: "top.sv", language: "systemverilog" }];
  texts = { 0: "module old;" };
  api.loadDesign.mockResolvedValue("top");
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
  api.sourceFiles.mockImplementation(async () => files);
  api.sourceText.mockImplementation(async (file: number) => texts[file]);
  api.nameRefs.mockResolvedValue([]);
  api.startupArgs.mockResolvedValue(null);

  document.body.innerHTML = html.replace(/^[\s\S]*<body[^>]*>|<script[\s\S]*$/g, "");
  // Each test gets its own main.ts. Its boot handler is called directly: dispatching
  // DOMContentLoaded would re-boot every earlier test's copy as well.
  vi.resetModules();
  const listen = vi.spyOn(document, "addEventListener");
  await import("./main");
  const boot = listen.mock.calls.find(([type]) => type === "DOMContentLoaded")![1];
  listen.mockRestore();
  bus = await import("./bus");
  (boot as () => void)();
  await flush();
  ($("load-mode") as HTMLSelectElement).value = "model";
  await load();
  expect($("status-log").querySelector(".log-error")).toBeNull();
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
    const slow = deferred<string>();
    api.loadDesign.mockReturnValueOnce(slow.promise);
    $("load").click();
    await rightClick("source");
    await vi.waitFor(menuOpen);

    slow.resolve("top");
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
    expect(api.probeSource).toHaveBeenCalledWith(0, 0, "top");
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

describe("redrawing the waveform (#333)", () => {
  it("draws once per animation frame, from the latest state", async () => {
    const values = [
      { time: 0, value: "0" },
      { time: 100, value: "1" },
    ];
    api.signalValues.mockResolvedValue(values);
    const wave = { in_trace: true, signal_ref: 1, full_name: "top.s" };
    const resp = { ...probe(0), wave } as unknown as ProbeResponse;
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
