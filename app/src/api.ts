// Typed wrappers over the Tauri commands exposed by app/src-tauri.
//
// Multi-session (#168): every command accepts an optional trailing `sessionId`.
// Omitting it (all existing callers) targets the backend's "main" session, so
// single-session behavior is unchanged; an independent window passes its own id
// to load/query a separate design + trace. `undefined` is dropped from the invoke
// payload, so the Rust `Option<String>` resolves to the default.
import { invoke } from "@tauri-apps/api/core";
import type {
  BitSlice,
  ConeLimits,
  Loaded,
  MarkerValue,
  NameRefDto,
  ProbeResponse,
  Projection,
  SchematicGraph,
  ScopeLod,
  SignalEntry,
  SignalQuery,
  SignalValues,
  SourceFile,
  StartupArgs,
  TraceStep,
  TraceTimescale,
  TreeNode,
} from "./types";

import type { LoadSpec } from "./snapshot";

export const api = {
  // An empty `trace` loads the design without one (#339); loadTrace can add it later.
  loadDesign: (
    model: string,
    trace: string,
    excluded: string[],
    srcRoot: string,
    sessionId?: string,
  ) => invoke<Loaded>("load_design", { sessionId, model, trace, excluded, srcRoot }),
  elaborateAndLoad: (
    filelist: string,
    top: string,
    incdirs: string[],
    trace: string,
    excluded: string[],
    srcRoot: string,
    sessionId?: string,
    // Declared C/C++ sources / search roots (#222). Empty ⇒ the harness skips the
    // HLS provenance pass entirely, so a pure-RTL designlist is unaffected.
    hlsSrc: string[] = [],
  ) =>
    invoke<Loaded>("elaborate_and_load", {
      sessionId,
      filelist,
      top,
      incdirs,
      trace,
      excluded,
      srcRoot,
      hlsSrc,
    }),
  // Fork an existing session, sharing its Arc<Design> (+ TraceMatch/LoadedWave when
  // the trace matches) without re-ingesting or re-elaborating (#421). Returns null
  // when `fromSessionId` is absent or holds a different design so callers fall back
  // to loadDesign/elaborateAndLoad.
  forkSession: (
    sessionId: string,
    fromSessionId?: string,
    trace?: string,
    origin?: LoadSpec,
  ) => invoke<Loaded | null>("fork_session", { fromSessionId, sessionId, trace, origin }),
  // Swap a session's trace, keeping its design (#176) — far cheaper than a full
  // loadDesign/elaborateAndLoad, which re-ingests (or re-elaborates) an unchanged design.
  loadTrace: (trace: string, sessionId?: string) =>
    invoke<void>("load_trace", { sessionId, trace }),
  unloadDesign: (sessionId?: string) => invoke<void>("unload_design", { sessionId }),

  // `projection` (#157) picks the schematic granularity: "process-level" (default,
  // omit) keeps today's one-box-per-process view; "gate-level" dissolves each
  // combinational block into its gate/mux primitives. `undefined` is dropped from
  // the payload, so the Rust `Option<Projection>` resolves to ProcessLevel.
  scopeGraph: (scope: string, sessionId?: string, projection?: Projection, lod?: ScopeLod) =>
    invoke<SchematicGraph>("scope_graph", { sessionId, scope, projection, lod }),
  hierarchyTree: (scope: string, depth: number, sessionId?: string) =>
    invoke<TreeNode>("hierarchy_tree", { sessionId, scope, depth }),
  // The signals inside a scope, for a waveform pane's signal picker (#171).
  scopeSignals: (scope: string, sessionId?: string) =>
    invoke<SignalEntry[]>("scope_signals", { sessionId, scope }),
  // The schematic trace mode's graph (#244 PR2). The pane owns the step list and
  // sends all of it every time, getting a whole graph back: pin ids are minted per
  // call, so ids from two calls cannot be merged — re-deriving is what keeps one
  // graph self-consistent, and it leaves no trace state on the backend. `limits`
  // is partial-friendly ({ fanout: 8 } inherits the rest); both it and
  // `projection` drop out of the payload when undefined, so Rust sees `None`.
  traceGraph: (
    steps: TraceStep[],
    sessionId?: string,
    projection?: Projection,
    limits?: ConeLimits,
  ) =>
    invoke<SchematicGraph>("trace_graph", {
      sessionId,
      steps,
      projection,
      limits,
    }),

  probeNode: (path: string, context: string | null, sessionId?: string) =>
    invoke<ProbeResponse | null>("probe_node", { sessionId, path, context }),
  probeSignal: (fullName: string, context: string | null, sessionId?: string) =>
    invoke<ProbeResponse | null>("probe_signal", { sessionId, fullName, context }),
  // What stands at a place in the text `sourceText` returned: a 1-based `line` and a
  // 1-based `col` in UTF-16 units, as the DOM counts. Fails for a file whose text this
  // session has not asked for.
  probeSource: (
    file: number,
    line: number,
    col: number,
    context: string | null,
    sessionId?: string,
  ) => invoke<ProbeResponse | null>("probe_source", { sessionId, file, line, col, context }),

  signalValues: (signalRef: number, sessionId?: string) =>
    invoke<SignalValues>("signal_values", { sessionId, signalRef }),
  // Pixel-decimated waveform window over [t0, t1] at widthPx as a raw binary ArrayBuffer (#423).
  // Timestamps are decimal strings so 64-bit ticks > 2^53 survive JSON without truncation.
  signalWindow: (
    signalRef: number,
    t0: string,
    t1: string,
    widthPx: number,
    slice?: BitSlice,
    sessionId?: string,
  ) => invoke<ArrayBuffer>("signal_window", { sessionId, signalRef, t0, t1, widthPx, slice }),
  // Batch marker readout at exact 64-bit tick `t` (omit for latest sample, #423).
  valuesAt: (queries: SignalQuery[], t?: string, sessionId?: string) =>
    invoke<MarkerValue[]>("values_at", { sessionId, queries, t }),
  // Closest value-change tick to `t` across `signalRefs`, as a decimal string (#423).
  nearestEdge: (signalRefs: number[], t: string, sessionId?: string) =>
    invoke<string | null>("nearest_edge", { sessionId, signalRefs, t }),
  unloadSignals: (signalRefs: number[], sessionId?: string) =>
    invoke<void>("unload_signals", { sessionId, signalRefs }),
  // A file's text, with U+FFFD for whatever is not UTF-8. Stays the same until the next
  // load, whatever happens to the file.
  sourceText: (file: number, sessionId?: string) =>
    invoke<string>("source_text", { sessionId, file }),
  // Every source file + language, so the frontend can reveal a C/C++ pane (#159).
  sourceFiles: (sessionId?: string) =>
    invoke<SourceFile[]>("source_files", { sessionId }),
  // Identifier-occurrence spans for a file's semantic coloring (#225). Empty for a
  // model elaborated without --name-refs, so the pane just renders lexically. Places are
  // those of `probeSource`, and `sourceText` has to come first here too.
  nameRefs: (file: number, sessionId?: string) =>
    invoke<NameRefDto[]>("name_refs", { sessionId, file }),
  traceTimescale: (sessionId?: string) =>
    invoke<TraceTimescale | null>("trace_timescale", { sessionId }),
  // Largest raw tick in the trace as a decimal string (#423).
  traceMaxTime: (sessionId?: string) =>
    invoke<string>("trace_max_time", { sessionId }),
  startupArgs: () => invoke<StartupArgs | null>("startup_args", {}),
};
