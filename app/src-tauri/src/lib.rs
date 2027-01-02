//! Tauri shell for hdl-schemview: thin commands over [`svxprobe_gui::Session`].
//!
//! All logic lives in `svxprobe-gui` (CI-tested without a UI toolkit). These
//! commands clone the session handle and forward calls; serialization is automatic.
//!
//! **Threads (#337, #420):** Tauri runs a non-async command on the UI thread, which is
//! kept only for cheap O(1) lookups (`probe_*`, `trace_timescale`, `startup_args`).
//! Loads, source reads, graph extraction, tree/signal queries, `name_refs`, and waveform
//! decodes are `async` and run on `spawn_blocking` threads without holding [`Slot`]'s
//! session mutex. Waveform reads lock only `LoadedWave` inside `Session`. See [`Slot`].
//!
//! **Multi-session (#168):** the shell keys sessions by id in a map so that
//! independent windows (e.g. waveform panes each loading their own trace, #170)
//! can hold different designs/traces at once. Every command takes an optional
//! `session_id`; omitting it (the default for existing frontend calls) targets the
//! `"main"` session, so single-session behavior is unchanged. Windows create their
//! own session by passing a distinct id to `load_design`/`elaborate_and_load` and
//! drop it via `unload_design` on close.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use svxprobe_gui::appimage::user_path;
use svxprobe_gui::{
    BitSlice, ConeLimits, DesignOrigin, HarnessReport, MarkerValue, NameRefDto, ProbeResponse,
    Projection, ScopeLod, Session, SignalEntry, SignalQuery, SourceFile, StartupArgs, StartupError,
    TraceStepReq, TreeNode,
};

mod bench;
mod console;
pub use console::attach_parent_console;
use svxprobe_schematic::SchematicGraph;
use svxprobe_wave::{SignalValues, TraceTimescale};
use tauri::async_runtime::{spawn_blocking, Mutex as AsyncMutex};
use tauri::State;

/// The session id used when a command omits `session_id` — the main window's
/// design. Keeps existing single-session callers working untouched (#168).
const DEFAULT_SESSION: &str = "main";

/// One window's design + trace.
struct Slot {
    id: String,
    /// Held by a load, trace swap or unload from start to end. Those of one session run
    /// one at a time, so none of them has to expect the session to be replaced or dropped
    /// underneath it. They queue here once their command runs. That is normally the order
    /// they were asked for in, but Tauri does not promise it for two sent back to back.
    changing: AsyncMutex<()>,
    /// The session, `None` until it is loaded and again once its window has closed.
    /// Held only long enough to clone the `Arc<Session>` or swap in a finished load —
    /// never while executing a query or reading a trace (#420).
    session: Mutex<Option<Arc<Session>>>,
}

impl Slot {
    /// Snapshot the current session handle. Errors loudly if none is loaded.
    fn current(&self) -> CmdResult<Arc<Session>> {
        let session = lock(&self.session);
        session
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| format!("no design loaded for session '{}'", self.id))
    }

    /// Put `session` in place. The previous session is freed after the lock is released,
    /// since that takes a while for a large one.
    fn store(&self, session: Session, report: HarnessReport) -> Loaded {
        let top = session.design_top();
        let old = lock(&self.session).replace(Arc::new(session));
        drop(old);
        Loaded { top, report }
    }
}

/// The answer to loading a design. Mirrors `app/src/types.ts` `Loaded`.
#[derive(Debug, Serialize)]
struct Loaded {
    /// The design's top scope.
    top: String,
    /// Empty for a model file, which carries no such report.
    #[serde(flatten)]
    report: HarnessReport,
}

/// Lock `m` even if a command panicked while holding it. Nothing here is left half
/// changed by that: the slot lock only swaps or clones an `Arc<Session>`. Refusing
/// would make the window unusable for good.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sessions keyed by id; independent windows own separate entries (#168). Slots are
/// created on load/fork and removed on `unload_design` once idle (#421).
#[derive(Default)]
struct AppState(Mutex<HashMap<String, Arc<Slot>>>);

impl AppState {
    fn key(session_id: Option<String>) -> String {
        session_id.unwrap_or_else(|| DEFAULT_SESSION.to_string())
    }

    /// The slot of `session_id`, creating one if absent. Used only by commands that
    /// load/mutate a session (`change_session`).
    fn slot(&self, session_id: Option<String>) -> Arc<Slot> {
        let id = Self::key(session_id);
        let new = |id: &String| {
            Arc::new(Slot {
                id: id.clone(),
                changing: AsyncMutex::default(),
                session: Mutex::default(),
            })
        };
        let mut slots = lock(&self.0);
        Arc::clone(slots.entry(id).or_insert_with_key(new))
    }

    /// Look up an existing slot without inserting a new entry.
    fn existing_slot(&self, id: &str) -> Option<Arc<Slot>> {
        lock(&self.0).get(id).cloned()
    }

    /// Snapshot the current session handle without inserting a slot for unknown ids.
    fn current(&self, session_id: Option<String>) -> CmdResult<Arc<Session>> {
        let id = Self::key(session_id);
        match self.existing_slot(&id) {
            Some(slot) => slot.current(),
            None => Err(format!("no design loaded for session '{id}'")),
        }
    }

    /// Remove `id` from the map when `slot` is still empty and no other caller holds
    /// a handle to it (no queued `change_session` waiter, #421).
    fn remove_if_idle(&self, id: &str, slot: &Arc<Slot>) {
        let mut slots = lock(&self.0);
        if slots.get(id).is_some_and(|s| Arc::ptr_eq(s, slot))
            && Arc::strong_count(slot) == 2
            && lock(&slot.session).is_none()
        {
            slots.remove(id);
        }
    }
}

/// CLI launch arguments parsed before the window opened (#136); `None` for a
/// normal no-argument launch. The frontend pulls this once via `startup_args`.
struct StartupState(Option<StartupArgs>);

type CmdResult<T> = Result<T, String>;

/// Flatten a backend error for the frontend, keeping its whole context chain
/// (#240).
///
/// `to_string()` on an `anyhow::Error` renders only the outermost context and
/// silently drops every `.context(...)` below it — so a failed elaboration
/// arrived as one generic line with the actual cause missing. `{:#}` is
/// anyhow's alternate-`Display` form, which joins the chain with `": "`; the
/// status pane shows it verbatim.
///
/// Generic over `Display` rather than naming `anyhow::Error`, so the shell does
/// not take a direct dependency on anyhow for one formatting call. Intended for
/// the anyhow-returning commands.
fn fmt_err<E: std::fmt::Display>(e: E) -> String {
    format!("{e:#}")
}

/// Run `f` against the session `session_id` without holding the slot lock.
fn with_session<T>(
    state: &AppState,
    session_id: Option<String>,
    f: impl FnOnce(&Session) -> CmdResult<T>,
) -> CmdResult<T> {
    let session = state.current(session_id)?;
    f(&session)
}

/// Run slow `work` on a thread of its own, not on one of the few that serve all async
/// commands. A panic in it comes back as an error.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CmdResult<T> + Send + 'static,
) -> CmdResult<T> {
    spawn_blocking(work).await.map_err(fmt_err)?
}

/// Run a potentially heavy read-only or wave-locked query off the UI thread and
/// off the async executor pool, holding no slot lock while it runs (#420).
async fn blocking_session<T: Send + 'static>(
    state: &AppState,
    session_id: Option<String>,
    work: impl FnOnce(&Session) -> CmdResult<T> + Send + 'static,
) -> CmdResult<T> {
    let session = state.current(session_id)?;
    blocking(move || work(&session)).await
}

/// Run `work`, which loads, changes or drops the session `session_id`, once those already
/// running or waiting for that session are done.
async fn change_session<T: Send + 'static>(
    state: &AppState,
    session_id: Option<String>,
    work: impl FnOnce(&Slot) -> CmdResult<T> + Send + 'static,
) -> CmdResult<T> {
    let slot = state.slot(session_id);
    let _turn = slot.changing.lock().await;
    let theirs = Arc::clone(&slot);
    blocking(move || work(&theirs)).await
}

#[tauri::command]
async fn load_design(
    state: State<'_, AppState>,
    session_id: Option<String>,
    model: String,
    trace: String,
    excluded: Vec<String>,
    src_root: String,
) -> CmdResult<Loaded> {
    change_session(&state, session_id, move |slot| {
        let [model, trace, src_root] = [model, trace, src_root].map(user_path);
        let session = Session::load(&model, &trace, excluded, &src_root).map_err(fmt_err)?;
        Ok(slot.store(session, HarnessReport::default()))
    })
    .await
}

/// Designlist flow (#93): elaborate a `.f` filelist with the external pyslang
/// harness (`svxprobe-elaborate` on PATH), then load the produced model.
#[tauri::command]
#[allow(clippy::too_many_arguments)] // Tauri command mirrors the elaborate flow's inputs + session_id
async fn elaborate_and_load(
    state: State<'_, AppState>,
    session_id: Option<String>,
    filelist: String,
    top: String,
    incdirs: Vec<String>,
    trace: String,
    excluded: Vec<String>,
    src_root: String,
    hls_src: Option<Vec<String>>,
) -> CmdResult<Loaded> {
    // Optional so an omitted arg means "no C sources declared" (#222) — the same
    // shape as session_id, keeping existing callers working unchanged.
    let hls_src = hls_src.unwrap_or_default();
    change_session(&state, session_id, move |slot| {
        let [filelist, trace, src_root] = [filelist, trace, src_root].map(user_path);
        let [incdirs, hls_src] =
            [incdirs, hls_src].map(|v| v.into_iter().map(user_path).collect::<Vec<_>>());
        let (session, report) = Session::elaborate_and_load(
            &filelist, &top, &incdirs, &trace, excluded, &src_root, &hls_src,
        )
        .map_err(fmt_err)?;
        Ok(slot.store(session, report))
    })
    .await
}

/// Fork an existing session into `session_id`, sharing its `Arc<Design>` and source
/// table without re-ingesting or re-elaborating (#421).
///
/// When `origin` is provided, verifies the source session was loaded from the same
/// design inputs; returns `Ok(None)` if the source session is missing or holds a
/// different design so the caller can fall back to `load_design`/`elaborate_and_load`.
/// When `trace` matches the source session's current trace (or is `None`), also
/// shares `TraceMatch` and `LoadedWave` with zero disk I/O.
#[tauri::command]
async fn fork_session(
    state: State<'_, AppState>,
    from_session_id: Option<String>,
    session_id: String,
    trace: Option<String>,
    origin: Option<DesignOrigin>,
) -> CmdResult<Option<Loaded>> {
    let Ok(source) = state.current(from_session_id) else {
        return Ok(None);
    };
    if let Some(expected) = origin {
        let expected = expected.map_paths(user_path);
        if source.origin() != Some(&expected) {
            return Ok(None);
        }
    }
    let trace = trace.map(user_path);
    change_session(&state, Some(session_id), move |slot| {
        let forked = source.fork(trace.as_deref()).map_err(fmt_err)?;
        Ok(Some(slot.store(forked, HarnessReport::default())))
    })
    .await
}

/// Swap a session's trace, reusing its already-ingested design (#176). Backs a waveform
/// pane's "Load trace…" (#170): the design is unchanged, so this skips the model
/// re-ingest — and, for a designlist, the whole re-elaboration — that a full
/// `load_design`/`elaborate_and_load` would pay.
///
/// The session keeps answering for its old trace until the new one is open and matched,
/// and keeps that trace if either fails.
#[tauri::command]
async fn load_trace(
    state: State<'_, AppState>,
    session_id: Option<String>,
    trace: String,
) -> CmdResult<()> {
    change_session(&state, session_id, move |slot| {
        let current = slot.current()?;
        let trace = current
            .trace_loader()
            .open(&user_path(trace))
            .map_err(fmt_err)?;
        let next = Arc::new(current.with_trace(trace));
        let old = lock(&slot.session).replace(next);
        drop(old); // outside the lock, like the old session in `Slot::store`
        Ok(())
    })
    .await
}

/// Drop a session (window closed, #168) and remove its idle `AppState` entry (#421).
/// Idempotent — unloading an unknown id is a no-op, so a double close or a
/// never-loaded pane can't error. Closing a window that is still loading drops the
/// session once the load is done.
#[tauri::command]
async fn unload_design(state: State<'_, AppState>, session_id: Option<String>) -> CmdResult<()> {
    let id = AppState::key(session_id);
    let Some(slot) = state.existing_slot(&id) else {
        return Ok(());
    };
    let _turn = slot.changing.lock().await;
    let old = lock(&slot.session).take();
    if let Some(old) = old {
        blocking(move || {
            drop(old);
            Ok(())
        })
        .await?;
    }
    state.remove_if_idle(&id, &slot);
    Ok(())
}

/// `async` + `spawn_blocking` because dense or gate-level scopes can build thousands
/// of boxes and edges (#266, #420). Applies [`ScopeLod::default`] when `lod` is omitted (#425).
#[tauri::command]
async fn scope_graph(
    state: State<'_, AppState>,
    session_id: Option<String>,
    scope: String,
    projection: Option<Projection>,
    lod: Option<ScopeLod>,
) -> CmdResult<SchematicGraph> {
    let projection = projection.unwrap_or_default();
    let lod = lod.unwrap_or_default();
    blocking_session(&state, session_id, move |s| {
        s.scope_graph_lod(&scope, projection, &lod)
            .ok_or_else(|| format!("scope not found: {scope}"))
    })
    .await
}

#[tauri::command]
async fn hierarchy_tree(
    state: State<'_, AppState>,
    session_id: Option<String>,
    scope: String,
    depth: usize,
) -> CmdResult<TreeNode> {
    blocking_session(&state, session_id, move |s| {
        s.hierarchy_tree(&scope, depth)
            .ok_or_else(|| format!("scope not found: {scope}"))
    })
    .await
}

/// The signals inside a scope, for a waveform pane's signal picker (#171). Paired
/// with `hierarchy_tree`: that lists the scopes, this lists what is in one. Scoped
/// to `session_id`, so each independent waveform pane answers from its own trace.
#[tauri::command]
async fn scope_signals(
    state: State<'_, AppState>,
    session_id: Option<String>,
    scope: String,
) -> CmdResult<Vec<SignalEntry>> {
    blocking_session(&state, session_id, move |s| {
        s.scope_signals(&scope)
            .ok_or_else(|| format!("scope not found: {scope}"))
    })
    .await
}

/// The schematic trace mode's graph (#244 PR2): the accumulated fan-in/out of an
/// ordered list of expansion steps.
///
/// The pane sends its whole step list on every expansion and gets a whole graph
/// back, rather than posting its current graph to be merged into. Pin ids come
/// from a per-call allocator, so ids from two calls are not comparable — one call
/// per render is what keeps the graph internally consistent, and it also means the
/// backend holds no per-pane trace state (a detached pane restores its trace from
/// its own snapshot).
///
/// `limits` is partial-friendly: `{"fanout": 8}` inherits the other two defaults.
#[tauri::command]
async fn trace_graph(
    state: State<'_, AppState>,
    session_id: Option<String>,
    steps: Vec<TraceStepReq>,
    limits: Option<ConeLimits>,
    projection: Option<Projection>,
) -> CmdResult<SchematicGraph> {
    let limits = limits.unwrap_or_default();
    let projection = projection.unwrap_or_default();
    blocking_session(&state, session_id, move |s| {
        s.trace_graph(&steps, limits, projection).map_err(fmt_err)
    })
    .await
}

#[tauri::command]
fn probe_signal(
    state: State<AppState>,
    session_id: Option<String>,
    full_name: String,
    context: Option<String>,
) -> CmdResult<Option<ProbeResponse>> {
    with_session(&state, session_id, |s| {
        Ok(s.probe_signal(&full_name, context.as_deref()))
    })
}

#[tauri::command]
fn probe_node(
    state: State<AppState>,
    session_id: Option<String>,
    path: String,
    context: Option<String>,
) -> CmdResult<Option<ProbeResponse>> {
    with_session(&state, session_id, |s| {
        Ok(s.probe_node(&path, context.as_deref()))
    })
}

/// What stands at a place in the text that `source_text` returned: a 1-based `line` and a
/// 1-based `col` in UTF-16 units. Fails without that text. It is kept, so this reads no
/// file and is quick enough for the UI thread.
#[tauri::command]
fn probe_source(
    state: State<AppState>,
    session_id: Option<String>,
    file: u32,
    line: u32,
    col: u32,
    context: Option<String>,
) -> CmdResult<Option<ProbeResponse>> {
    with_session(&state, session_id, |s| {
        s.probe_source(file, line, col, context.as_deref())
            .map_err(fmt_err)
    })
}

fn parse_tick(name: &str, raw: &str) -> CmdResult<u64> {
    raw.parse::<u64>()
        .map_err(|_| format!("invalid {name} timestamp '{raw}'"))
}

/// Waveform decompression + serialization can take hundreds of ms on high-toggle
/// signals; runs on a blocking thread and locks only the session's `LoadedWave` (#420).
#[tauri::command]
async fn signal_values(
    state: State<'_, AppState>,
    session_id: Option<String>,
    signal_ref: u32,
) -> CmdResult<SignalValues> {
    blocking_session(&state, session_id, move |s| {
        s.signal_values(signal_ref).map_err(fmt_err)
    })
    .await
}

/// Pixel-decimated waveform window over `[t0, t1]` at `width_px`, returned as a raw
/// binary `tauri::ipc::Response` (zero JSON overhead, exact 64-bit timestamps, #423).
/// `t0` and `t1` arrive as decimal strings so timestamps > 2^53 never truncate in JSON.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn signal_window(
    state: State<'_, AppState>,
    session_id: Option<String>,
    signal_ref: u32,
    t0: String,
    t1: String,
    width_px: u32,
    slice: Option<BitSlice>,
) -> CmdResult<tauri::ipc::Response> {
    let t0 = parse_tick("t0", &t0)?;
    let t1 = parse_tick("t1", &t1)?;
    let bytes = blocking_session(&state, session_id, move |s| {
        let win = s
            .signal_window(signal_ref, t0, t1, width_px, slice)
            .map_err(fmt_err)?;
        Ok(win.to_bytes())
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Batch marker readout for one or more lanes (with optional sub-bus slices) at exact
/// 64-bit tick `t`, or the latest sample when `t` is omitted (#423).
#[tauri::command]
async fn values_at(
    state: State<'_, AppState>,
    session_id: Option<String>,
    queries: Vec<SignalQuery>,
    t: Option<String>,
) -> CmdResult<Vec<MarkerValue>> {
    let t = t.as_deref().map(|raw| parse_tick("t", raw)).transpose()?;
    blocking_session(&state, session_id, move |s| {
        s.values_at(&queries, t).map_err(fmt_err)
    })
    .await
}

/// Closest value-change timestamp to exact 64-bit tick `t` across `signal_refs`,
/// returned as a decimal string (#423).
#[tauri::command]
async fn nearest_edge(
    state: State<'_, AppState>,
    session_id: Option<String>,
    signal_refs: Vec<u32>,
    t: String,
) -> CmdResult<Option<String>> {
    let t = parse_tick("t", &t)?;
    blocking_session(&state, session_id, move |s| {
        let edge = s.nearest_edge(&signal_refs, t).map_err(fmt_err)?;
        Ok(edge.map(|v| v.to_string()))
    })
    .await
}

/// Release decoded waveform buffers for signals that have no remaining open lanes (#426).
/// Idempotent when no session is loaded, matching `unload_design`.
#[tauri::command]
async fn unload_signals(
    state: State<'_, AppState>,
    session_id: Option<String>,
    signal_refs: Vec<u32>,
) -> CmdResult<()> {
    if signal_refs.is_empty() {
        return Ok(());
    }
    let Ok(session) = state.current(session_id) else {
        return Ok(());
    };
    blocking(move || {
        session.unload_signals(&signal_refs);
        Ok(())
    })
    .await
}

/// The file's text, with U+FFFD for whatever is not UTF-8. The same text until the next
/// load. Read without the session's lock: on a slow network share this can take a while.
#[tauri::command]
async fn source_text(
    state: State<'_, AppState>,
    session_id: Option<String>,
    file: u32,
) -> CmdResult<String> {
    let source = with_session(&state, session_id, |s| s.source(file).map_err(fmt_err))?;
    blocking(move || source.read().map_err(fmt_err)).await
}

/// Every source file in the design, with its language (#159). The frontend reveals a
/// C/C++ source pane when this reports a non-SystemVerilog file (an HLS flow).
#[tauri::command]
async fn source_files(
    state: State<'_, AppState>,
    session_id: Option<String>,
) -> CmdResult<Vec<SourceFile>> {
    blocking_session(&state, session_id, |s| Ok(s.source_files())).await
}

/// Every identifier occurrence in `file` (#225), for the source pane's semantic
/// coloring. Bulk (one call per file); empty for a model elaborated without `--name-refs`.
/// Like `probe_source`, it fails without the file's text.
#[tauri::command]
async fn name_refs(
    state: State<'_, AppState>,
    session_id: Option<String>,
    file: u32,
) -> CmdResult<Vec<NameRefDto>> {
    blocking_session(&state, session_id, move |s| {
        s.name_refs(file).map_err(fmt_err)
    })
    .await
}

#[tauri::command]
fn trace_timescale(
    state: State<AppState>,
    session_id: Option<String>,
) -> CmdResult<Option<TraceTimescale>> {
    with_session(&state, session_id, |s| Ok(s.trace_timescale()))
}

/// Trace end timestamp as a decimal string (preserving full 64-bit precision, #423).
#[tauri::command]
fn trace_max_time(state: State<AppState>, session_id: Option<String>) -> CmdResult<String> {
    with_session(&state, session_id, |s| Ok(s.trace_max_time().to_string()))
}

/// The launch arguments parsed from argv (#136), or `null` for a normal launch.
/// The frontend queries this once at init: if present it prefills the load form
/// and auto-loads, byte-identical to clicking **Load**.
#[tauri::command]
fn startup_args(startup: State<StartupState>) -> Option<StartupArgs> {
    startup.0.clone()
}

/// Parse the CLI launch arguments before any window opens (#136). Exits the
/// process directly on the terminal cases, EDA-tool style: `-h`/`--help` prints
/// usage to stdout and exits 0; a usage error prints to stderr and exits 2.
fn parse_launch_or_exit() -> svxprobe_gui::startup::Launch {
    use svxprobe_gui::startup::{self, USAGE};
    // `args_os` + lossy conversion, not `args()` — the latter panics on a
    // non-UTF-8 argument, which in a release (windows_subsystem) build would
    // make the app vanish with no console output, the worst mode for a CLI.
    let argv = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned());
    match startup::parse_launch(argv) {
        Ok(l) => l,
        Err(StartupError::Help) => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        Err(StartupError::Usage(msg)) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}

/// Path-resolve the GUI launch arguments. A missing filelist/trace prints to
/// stderr and exits 1; a normal no-argument launch yields `StartupState(None)`.
///
/// Only ever called with the `Gui` arm — [`bench::intercept`] has already
/// diverged for the benchmark ones (#240).
fn gui_startup(launch: svxprobe_gui::startup::Launch) -> StartupState {
    use svxprobe_gui::startup::{self, Launch};
    let parsed = match launch {
        Launch::Gui(None) => return StartupState(None),
        Launch::Gui(Some(a)) => a,
        Launch::Bench(_) | Launch::BenchScenario(_) => {
            unreachable!("the benchmark arms exit inside bench::intercept")
        }
    };
    // Resolve relative paths against the directory the user launched from —
    // INIT_CWD under `npm run tauri dev` (the tauri CLI runs the binary from
    // src-tauri), OWD in an AppImage, else the process cwd — so a relative
    // `-f`/`-trace` means the same thing in both, and fail fast on a bad path.
    let cwd = startup::invocation_dir(
        std::env::var_os("INIT_CWD"),
        svxprobe_gui::appimage::launch_dir(),
        std::env::current_dir().ok(),
    );
    match parsed.resolve(&cwd) {
        Ok(a) => StartupState(Some(a)),
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(1);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before the builder, deliberately: `--bench` is headless and must construct
    // no Tauri state at all (#240 tier 1). Diverges for both benchmark arms.
    let launch = bench::intercept(parse_launch_or_exit());
    tauri::Builder::default()
        // Native file picker for a waveform pane's "Load trace…" (#170).
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .manage(gui_startup(launch))
        .invoke_handler(tauri::generate_handler![
            load_design,
            elaborate_and_load,
            fork_session,
            load_trace,
            unload_design,
            scope_graph,
            hierarchy_tree,
            scope_signals,
            trace_graph,
            probe_signal,
            probe_node,
            probe_source,
            signal_values,
            signal_window,
            values_at,
            nearest_edge,
            unload_signals,
            source_text,
            source_files,
            name_refs,
            trace_timescale,
            trace_max_time,
            startup_args,
        ])
        .run(tauri::generate_context!())
        .expect("error while running hdl-schemview");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;
    use tauri::async_runtime::{block_on, spawn};
    use tauri::test::{mock_app, MockRuntime};
    use tauri::{App, AppHandle, Manager};

    /// `app/src/types.ts` `Loaded`; `dto_samples.rs` in core checks the rest of the types.
    #[test]
    fn a_loaded_design_is_one_flat_object() {
        let report = HarnessReport {
            errors: 2,
            messages: "x".into(),
        };
        let loaded = Loaded {
            top: "soc".into(),
            report,
        };
        let json = serde_json::to_value(loaded).unwrap();
        let want = serde_json::json!({"top": "soc", "errors": 2, "messages": "x"});
        assert_eq!(json, want);
    }

    /// The clock's name in the fixture trace and in `write_vcd`'s. They differ, so an
    /// answer tells which trace it is for.
    const FST_CLK: &str = "tb.dut.clk";
    const OTHER_CLK: &str = "picorv32_soc.clk";

    fn fixture(rel: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/picorv32_soc");
        root.join(rel).to_string_lossy().into_owned()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hdl-schemview-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A VCD in which only the top's clock exists.
    fn write_vcd(dir: &Path) -> String {
        let vcd = "$timescale 1ns $end\n$scope module picorv32_soc $end\n\
             $var wire 1 ! clk $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\n#1\n1!\n";
        let path = dir.join("other.vcd");
        std::fs::write(&path, vcd).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// Load the fixture as session `id`, with the sources under `src_root`.
    async fn load_from(
        app: &AppHandle<MockRuntime>,
        id: &str,
        trace: String,
        src_root: &Path,
    ) -> CmdResult<Loaded> {
        let (id, model) = (Some(id.to_string()), fixture("golden/hierarchy.json"));
        let src_root = src_root.to_string_lossy().into_owned();
        load_design(app.state(), id, model, trace, vec![], src_root).await
    }

    async fn load(app: &AppHandle<MockRuntime>, id: &str) -> CmdResult<Loaded> {
        let trace = fixture("traces/picorv32_soc.fst");
        load_from(app, id, trace, Path::new(&fixture("../.."))).await
    }

    /// An app with the fixture loaded as the main session.
    fn app() -> App<MockRuntime> {
        let app = mock_app();
        app.manage(AppState::default());
        block_on(load(app.handle(), DEFAULT_SESSION)).unwrap();
        app
    }

    /// The clock's name in the trace the main session answers for.
    fn clk(app: &AppHandle<MockRuntime>) -> String {
        let probe = probe_node(app.state(), None, "picorv32_soc.clk".into(), None).unwrap();
        probe.unwrap().wave.full_name
    }

    /// Where source file 0 is, relative to the source root.
    fn source_path(app: &App<MockRuntime>) -> String {
        let files = block_on(source_files(app.state(), None)).unwrap();
        files.into_iter().find(|f| f.id == 0).unwrap().path
    }

    /// Start a change of session `id` that goes on until something is sent, and wait for
    /// it to have its turn.
    fn hold(app: &App<MockRuntime>, id: &str) -> mpsc::Sender<()> {
        let (started, has_started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (app, id) = (app.handle().clone(), Some(id.to_string()));
        spawn(async move {
            let work = move |_: &Slot| {
                started.send(()).unwrap();
                released.recv().map_err(fmt_err)
            };
            change_session(&app.state::<AppState>(), id, work).await
        });
        has_started.recv().unwrap();
        release
    }

    /// A file that whoever opens it has to wait for, as on a network share that has
    /// stalled. Linux makes them wait while someone holds a write lease on the file; it
    /// ends when this is dropped, or after 45 s.
    #[cfg(target_os = "linux")]
    struct Stalled(std::fs::File);

    #[cfg(target_os = "linux")]
    impl Stalled {
        fn new(path: impl AsRef<Path>) -> Self {
            let file = Stalled(std::fs::File::open(path).unwrap());
            // Sent to the holder when somebody opens the file; it would end the process.
            // SAFETY: ignoring a signal runs no handler.
            unsafe { libc::signal(libc::SIGIO, libc::SIG_IGN) };
            file.fcntl(libc::F_SETLEASE, libc::F_WRLCK);
            file
        }

        fn fcntl(&self, command: i32, arg: i32) -> i32 {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is open, and these commands take an integer.
            let got = unsafe { libc::fcntl(self.0.as_raw_fd(), command, arg) };
            assert!(got >= 0, "{}", std::io::Error::last_os_error());
            got
        }

        fn wait_until_opened(&self) {
            while self.fcntl(libc::F_GETLEASE, 0) == libc::F_WRLCK {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// The main session still answers for its old trace, both on the UI thread and in an
    /// async command.
    #[cfg(target_os = "linux")]
    fn assert_answers(app: &App<MockRuntime>) {
        let (tx, answer) = mpsc::channel();
        let (handle, probe) = (app.handle().clone(), tx.clone());
        std::thread::spawn(move || probe.send(clk(&handle)));
        let handle = app.handle().clone();
        spawn(async move {
            let graph = scope_graph(handle.state(), None, "picorv32_soc".into(), None, None).await;
            tx.send(graph.unwrap().root)
        });
        let answer = || answer.recv_timeout(Duration::from_secs(10));
        let mut answers = [answer(), answer()].map(|a| a.expect("a command had to wait"));
        answers.sort();
        assert_eq!(answers, ["picorv32_soc", FST_CLK]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_session_answers_while_its_trace_is_swapped() {
        let app = app();
        let dir = scratch("swap");
        let trace = write_vcd(&dir);
        let stalled = Stalled::new(&trace);
        let handle = app.handle().clone();
        let swap = spawn(async move { load_trace(handle.state(), None, trace).await });
        stalled.wait_until_opened();
        assert_answers(&app);

        drop(stalled);
        block_on(swap).unwrap().unwrap();
        assert_eq!(clk(app.handle()), OTHER_CLK);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_session_answers_while_a_load_replaces_it() {
        let app = app();
        let dir = scratch("load");
        let trace = write_vcd(&dir);
        let stalled = Stalled::new(&trace);
        let handle = app.handle().clone();
        let loading =
            spawn(async move { load_from(&handle, DEFAULT_SESSION, trace, Path::new(".")).await });
        stalled.wait_until_opened();
        assert_answers(&app);

        drop(stalled);
        block_on(loading).unwrap().unwrap();
        assert_eq!(clk(app.handle()), OTHER_CLK);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_session_answers_while_its_sources_are_read() {
        let app = app();
        let dir = scratch("slow-source");
        let source = dir.join(source_path(&app));
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, "module slow;").unwrap();
        let trace = fixture("traces/picorv32_soc.fst");
        block_on(load_from(app.handle(), DEFAULT_SESSION, trace, &dir)).unwrap();

        let stalled = Stalled::new(&source);
        // As many as there are threads for async commands, which they must not take up.
        let threads = std::thread::available_parallelism().unwrap().get();
        let reads: Vec<_> = (0..threads)
            .map(|_| {
                let handle = app.handle().clone();
                spawn(async move { source_text(handle.state(), None, 0).await })
            })
            .collect();
        stalled.wait_until_opened();
        assert_answers(&app);

        drop(stalled);
        for read in reads {
            assert_eq!(block_on(read).unwrap().unwrap(), "module slow;");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_swap_or_load_keeps_what_was_loaded() {
        let app = app();
        for bad in [
            "traces/no-such-trace.fst",
            "golden/hierarchy.json",
            "traces",
        ] {
            assert!(block_on(load_trace(app.state(), None, fixture(bad))).is_err());
            assert_eq!(clk(app.handle()), FST_CLK);
        }
        // A single header block, but not of a header's length: the FST reader panics.
        let dir = scratch("bad-trace");
        let bad = dir.join("bad.fst");
        let mut block = [0; 56];
        block[8] = 55;
        std::fs::write(&bad, block).unwrap();
        let bad = bad.to_string_lossy().into_owned();
        let e = block_on(load_trace(app.state(), None, bad.clone())).unwrap_err();
        assert!(e.contains(&bad), "{e}");
        assert_eq!(clk(app.handle()), FST_CLK);
        std::fs::remove_dir_all(dir).unwrap();

        let (model, trace) = (fixture("no-such-model.json"), fixture("traces"));
        let load = load_design(app.state(), None, model, trace, vec![], ".".into());
        assert!(block_on(load).is_err());
        assert_eq!(clk(app.handle()), FST_CLK);
    }

    #[test]
    fn a_window_closed_while_it_loads_leaves_no_session() {
        let app = app();
        let release = hold(&app, "waveform-1");
        let handle = app.handle().clone();
        let loading = spawn(async move { load(&handle, "waveform-1").await });
        std::thread::sleep(Duration::from_millis(50)); // the load is waiting for its turn
        let handle = app.handle().clone();
        let closing =
            spawn(async move { unload_design(handle.state(), Some("waveform-1".into())).await });

        // Another window is not held up.
        assert_eq!(
            block_on(load(app.handle(), "waveform-2")).unwrap().top,
            "picorv32_soc"
        );

        release.send(()).unwrap();
        assert_eq!(block_on(loading).unwrap().unwrap().top, "picorv32_soc");
        block_on(closing).unwrap().unwrap();
        let e = trace_timescale(app.state(), Some("waveform-1".into())).unwrap_err();
        assert_eq!(e, "no design loaded for session 'waveform-1'");
    }

    #[test]
    fn a_swap_asked_for_during_a_load_applies_to_the_new_design() {
        let app = app();
        let dir = scratch("load-then-swap");
        let trace = write_vcd(&dir);
        let release = hold(&app, DEFAULT_SESSION);
        let handle = app.handle().clone();
        let loading = spawn(async move { load(&handle, DEFAULT_SESSION).await });
        std::thread::sleep(Duration::from_millis(50)); // the load is waiting for its turn
        let handle = app.handle().clone();
        let swap = spawn(async move { load_trace(handle.state(), None, trace).await });
        release.send(()).unwrap();
        block_on(loading).unwrap().unwrap();
        block_on(swap).unwrap().unwrap();
        assert_eq!(clk(app.handle()), OTHER_CLK);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_panic_does_not_make_the_session_unusable() {
        let app = app();
        let state = app.state::<AppState>();
        let probe = std::panic::AssertUnwindSafe(|| {
            with_session::<()>(&state, None, |_| panic!("in an answer"))
        });
        assert!(std::panic::catch_unwind(probe).is_err());
        assert_eq!(clk(app.handle()), FST_CLK);

        let change = change_session::<()>(&state, None, |_| panic!("in a change"));
        assert!(block_on(change).is_err());
        assert_eq!(clk(app.handle()), FST_CLK);
        assert!(block_on(load(app.handle(), DEFAULT_SESSION)).is_ok());
    }

    #[test]
    fn places_in_a_source_need_its_text() {
        let app = app();
        let click = || probe_source(app.state(), None, 0, 27, 29, None);
        assert!(click().unwrap_err().contains("has not been read"));
        assert!(block_on(name_refs(app.state(), None, 0)).is_err());

        block_on(source_text(app.state(), None, 0)).unwrap();
        let path = click().unwrap().unwrap().anchor.path;
        assert_eq!(path, "picorv32_soc.g_lane[0].lane_state");
        let refs = block_on(name_refs(app.state(), None, 0)).unwrap();
        assert!(refs.iter().any(|r| (r.line, r.col, r.len) == (27, 29, 10)));
    }

    #[test]
    fn source_text_is_read_or_refused() {
        let app = app();
        assert!(block_on(source_text(app.state(), None, 0))
            .unwrap()
            .contains("module"));

        let dir = scratch("source");
        std::fs::create_dir_all(dir.join(source_path(&app))).unwrap(); // a directory in its place
        let trace = fixture("traces/picorv32_soc.fst");
        block_on(load_from(app.handle(), DEFAULT_SESSION, trace, &dir)).unwrap();
        let e = block_on(source_text(app.state(), None, 0)).unwrap_err();
        assert!(e.contains("is not a regular file"), "{e}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn heavy_commands_are_async_and_decoupled_from_session_lock() {
        let app = app();
        let state = app.state::<AppState>();
        block_on(source_text(state.clone(), None, 0)).unwrap();

        let tree = block_on(hierarchy_tree(
            state.clone(),
            None,
            "picorv32_soc".into(),
            1,
        ))
        .unwrap();
        assert_eq!(tree.path, "picorv32_soc");

        let sigs = block_on(scope_signals(state.clone(), None, "picorv32_soc".into())).unwrap();
        assert!(!sigs.is_empty());

        let step = TraceStepReq {
            path: "picorv32_soc.clk".into(),
            dir: svxprobe_gui::Dir::Out,
            depth: Some(1),
            fanout: None,
        };
        let trace = block_on(trace_graph(state.clone(), None, vec![step], None, None)).unwrap();
        assert!(!trace.nodes.is_empty());

        let files = block_on(source_files(state.clone(), None)).unwrap();
        assert!(!files.is_empty());

        let refs = block_on(name_refs(state.clone(), None, 0)).unwrap();
        assert!(!refs.is_empty());

        let probe = probe_node(state.clone(), None, "picorv32_soc.clk".into(), None)
            .unwrap()
            .unwrap();
        let vals = block_on(signal_values(state.clone(), None, probe.wave.signal_ref)).unwrap();
        assert!(vals.times.len() > 2);

        // Concurrent heavy commands + UI-thread probes execute without contending
        // on a single session lock (#420).
        let (tx, rx) = mpsc::channel();
        let h1 = app.handle().clone();
        let t1 = tx.clone();
        spawn(async move {
            let g = scope_graph(h1.state(), None, "picorv32_soc".into(), None, None)
                .await
                .unwrap();
            t1.send(g.root).unwrap();
        });
        let h2 = app.handle().clone();
        let t2 = tx.clone();
        spawn(async move {
            let v = signal_values(h2.state(), None, probe.wave.signal_ref)
                .await
                .unwrap();
            t2.send(v.times.len().to_string()).unwrap();
        });
        let p = probe_node(state, None, "picorv32_soc.clk".into(), None)
            .unwrap()
            .unwrap();
        assert_eq!(p.wave.full_name, FST_CLK);
        let a = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let b = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(a == "picorv32_soc" || b == "picorv32_soc");
    }

    #[test]
    fn fork_session_shares_design_and_checks_origin() {
        let app = app();
        let state = app.state::<AppState>();
        let matching_origin = DesignOrigin::Model {
            model: fixture("golden/hierarchy.json"),
            excluded: vec![],
            src_root: fixture("../.."),
        };

        // 1. Fork with matching origin and same trace shares Arc<Design>.
        let forked = block_on(fork_session(
            state.clone(),
            Some(DEFAULT_SESSION.into()),
            "waveform-1".into(),
            Some(fixture("traces/picorv32_soc.fst")),
            Some(matching_origin.clone()),
        ))
        .unwrap()
        .expect("matching origin must fork");
        assert_eq!(forked.top, "picorv32_soc");
        let main_sess = state.current(None).unwrap();
        let w1_sess = state.current(Some("waveform-1".into())).unwrap();
        assert!(Arc::ptr_eq(
            &main_sess.shared_design(),
            &w1_sess.shared_design()
        ));

        // 2. Independent load_trace swap on waveform-1 does not mutate main.
        let dir = scratch("fork-swap");
        let vcd = write_vcd(&dir);
        block_on(load_trace(
            state.clone(),
            Some("waveform-1".into()),
            vcd.clone(),
        ))
        .unwrap();
        assert_eq!(clk(app.handle()), FST_CLK);
        let w1_clk = probe_node(
            state.clone(),
            Some("waveform-1".into()),
            "picorv32_soc.clk".into(),
            None,
        )
        .unwrap()
        .unwrap()
        .wave
        .full_name;
        assert_eq!(w1_clk, OTHER_CLK);

        // 3. Forking with a different trace than main still shares Arc<Design>.
        let forked2 = block_on(fork_session(
            state.clone(),
            Some(DEFAULT_SESSION.into()),
            "waveform-2".into(),
            Some(vcd),
            Some(matching_origin),
        ))
        .unwrap()
        .expect("same design with different trace must still fork");
        assert_eq!(forked2.top, "picorv32_soc");
        let w2_sess = state.current(Some("waveform-2".into())).unwrap();
        assert!(Arc::ptr_eq(
            &main_sess.shared_design(),
            &w2_sess.shared_design()
        ));
        let w2_clk = probe_node(
            state.clone(),
            Some("waveform-2".into()),
            "picorv32_soc.clk".into(),
            None,
        )
        .unwrap()
        .unwrap()
        .wave
        .full_name;
        assert_eq!(w2_clk, OTHER_CLK);

        // 4. Origin mismatch or missing source returns Ok(None) so caller falls back.
        let wrong_origin = DesignOrigin::Model {
            model: fixture("golden/other.json"),
            excluded: vec![],
            src_root: fixture("../.."),
        };
        assert!(block_on(fork_session(
            state.clone(),
            Some(DEFAULT_SESSION.into()),
            "waveform-3".into(),
            None,
            Some(wrong_origin),
        ))
        .unwrap()
        .is_none());
        assert!(block_on(fork_session(
            state.clone(),
            Some("no-such-parent".into()),
            "waveform-3".into(),
            None,
            None,
        ))
        .unwrap()
        .is_none());

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unload_design_cleans_up_idle_app_state_entries() {
        let app = app();
        let state = app.state::<AppState>();
        block_on(fork_session(
            state.clone(),
            None,
            "waveform-1".into(),
            None,
            None,
        ))
        .unwrap()
        .unwrap();
        assert!(lock(&state.0).contains_key("waveform-1"));

        block_on(unload_design(state.clone(), Some("waveform-1".into()))).unwrap();
        assert!(
            !lock(&state.0).contains_key("waveform-1"),
            "idle slot must be removed from AppState on unload_design"
        );

        // Querying or unloading an unknown session must not allocate a slot.
        assert!(trace_timescale(state.clone(), Some("waveform-99".into())).is_err());
        block_on(unload_design(state.clone(), Some("waveform-99".into()))).unwrap();
        assert!(!lock(&state.0).contains_key("waveform-99"));
    }

    #[test]
    fn windowed_waveform_commands_return_binary_and_exact_ticks() {
        let app = app();
        let state = app.state::<AppState>();
        let max_str = trace_max_time(state.clone(), None).unwrap();
        let max_t: u64 = max_str.parse().unwrap();
        assert!(max_t > 0);

        let probed = probe_node(state.clone(), None, "picorv32_soc.clk".into(), None)
            .unwrap()
            .unwrap();
        let sig_ref = probed.wave.signal_ref;

        let resp = block_on(signal_window(
            state.clone(),
            None,
            sig_ref,
            "0".into(),
            max_str.clone(),
            100,
            None,
        ))
        .unwrap();
        use tauri::ipc::IpcResponse;
        let tauri::ipc::InvokeResponseBody::Raw(bytes) = resp.body().unwrap() else {
            panic!("signal_window must return raw binary InvokeResponseBody::Raw");
        };
        assert!(bytes.len() >= 20);
        assert_eq!(bytes[0], 1); // version
        let seg_count = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        assert!(seg_count > 0 && seg_count <= 120);

        let edge = block_on(nearest_edge(state.clone(), None, vec![sig_ref], "0".into()))
            .unwrap()
            .expect("nearest edge");
        let mv = block_on(values_at(
            state.clone(),
            None,
            vec![SignalQuery {
                signal_ref: sig_ref,
                slice: None,
            }],
            Some(edge),
        ))
        .unwrap();
        assert_eq!(mv.len(), 1);
        assert!(!mv[0].value.is_empty());

        // Reject non-numeric timestamp strings cleanly.
        assert!(block_on(signal_window(
            state.clone(),
            None,
            sig_ref,
            "not-a-tick".into(),
            max_str,
            100,
            None,
        ))
        .is_err());
    }
}
