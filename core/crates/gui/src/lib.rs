//! GUI session logic for hdl-schemview (roadmap Phase 3, the app's brain).
//!
//! Holds a loaded design + trace and answers the requests the three views make —
//! schematic graphs, cross-probe resolutions, source text, and signal values —
//! as serializable DTOs. UI-toolkit-free so it builds and tests in CI; the Tauri
//! shell in `app/src-tauri` is a thin wrapper that exposes these as commands.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};

pub mod appimage;
mod harness;
mod source;
pub mod startup;
pub use harness::{harness_bin, harness_missing_message, HARNESS_ENV};
use serde::{Deserialize, Serialize};
pub use source::Source;
use source::SourceCache;
pub use startup::{StartupArgs, StartupError};
use svxprobe_matcher::MatchOptions;
pub use svxprobe_model::Dir;
use svxprobe_model::{Design, EnumMember, NameRefView, NodeId, NodeKind, NodeView, Range};
use svxprobe_schematic::{
    is_navigable_scope_cached, module_of, pin_width, scope_graph, scope_graph_lod,
    scope_graph_with, trace_graph, TraceStep,
};
// Re-exported so the shell and tests name the projection + graph DTOs through the
// session crate (the Tauri layer's single import surface), not the schematic crate.
pub use svxprobe_schematic::{
    CollapsedBlock, ConeLimits, FoldedArray, Projection, SchematicGraph, ScopeLod, StubbedNet,
};
pub use svxprobe_wave::{BitSlice, MarkerValue, SignalQuery, SignalWindow, WindowSegment};
use svxprobe_wave::{LoadedWave, SignalValues, TraceTimescale};
use svxprobe_xprobe::{CrossProbe, Resolution, Selection, TraceMatch, WaveTarget};

/// Build the harness invocation shared by *every* elaboration path (#255).
///
/// The single argv builder is the point: the desktop app's designlist load and
/// the benchmark's `real` basis come from this one function, so `--gate-level`
/// and `--name-refs` cannot drift between them. Before #255 that guarantee was
/// a sentence in `docs/benchmarking.md` and a manual step for the operator.
///
/// `-o` is deliberately *not* set here — it is what the two output shapes
/// ([`elaborate_to_json`], [`elaborate_to_file`]) differ in.
fn harness_command(
    filelist: &str,
    top: &str,
    incdirs: &[String],
    hls_src: &[String],
) -> Result<std::process::Command> {
    // Without --top the harness would silently auto-select one; require an
    // explicit name so the caller's guard compares against the user's intent.
    anyhow::ensure!(
        !top.trim().is_empty(),
        "a top module name is required to elaborate a designlist"
    );
    let mut cmd = std::process::Command::new(harness_bin());
    appimage::restore_env(&mut cmd);
    // The harness is a console program, and the app has no console to share: without this
    // Windows opens an empty one for as long as the harness runs.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NO_WINDOW);
    }
    cmd.arg("--top").arg(top).arg("-f").arg(filelist);
    for dir in incdirs {
        cmd.arg("-I").arg(dir);
    }
    // Always emit the gate-level projection (#157), like the committed golden. It is
    // additive — process-level rendering ignores the primitives — but the frontend's
    // gate-level toggle switches the view at scope_graph time without re-elaborating,
    // so the primitives must already be in the model. Without this, a designlist-
    // loaded design shows combinational logic as opaque Comb/Assign blocks even with
    // the toggle on, since there are no gates to dissolve.
    cmd.arg("--gate-level");
    // Always emit identifier-occurrence spans (#225), like the committed golden, for
    // the same reason as --gate-level: the frontend's semantic-name coloring and a
    // source *usage* click resolving to the signal it names both need `name_refs` in
    // the model. Without this, a designlist-loaded design renders lexically only and a
    // click on `clk` inside an always_ff resolves to the enclosing Ff block, not clk.
    cmd.arg("--name-refs");
    // Declared C/C++ sources (#222) drive the HLS provenance pass. `--hls-map` is
    // passed *only* when sources are declared: it regex-scans every line of every
    // RTL file, which a pure-RTL design gains nothing from, and declaring C sources
    // is itself the opt-in. (Before #222 the flag was never passed at all, so a
    // designlist-loaded HLS design produced no source_map and could not cross-probe
    // to its C sources.)
    if !hls_src.is_empty() {
        cmd.arg("--hls-map");
        for path in hls_src {
            cmd.arg("--hls-src").arg(path);
        }
    }
    Ok(cmd)
}

/// Discriminate "no harness" from every other spawn failure: it has ways forward, so it
/// gets its own message instead of a bare OS error.
fn harness_spawn_error(e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        anyhow::anyhow!("{}", harness_missing_message())
    } else {
        anyhow::Error::new(e).context("running svxprobe-elaborate")
    }
}

/// Elaborate a designlist and return `(model JSON, harness stderr)`.
///
/// The in-memory shape, backing [`Session::elaborate_and_load`]: the model
/// never lands on disk, which is why that path has no rkyv load cache. The
/// stderr is returned because the caller's empty-design guard quotes it.
pub fn elaborate_to_json(
    filelist: &str,
    top: &str,
    incdirs: &[String],
    hls_src: &[String],
) -> Result<(Vec<u8>, String)> {
    let mut cmd = harness_command(filelist, top, incdirs, hls_src)?;
    cmd.arg("-o").arg("-"); // model JSON on stdout; progress goes to stderr
    let out = cmd.output().map_err(harness_spawn_error)?;
    let log = String::from_utf8_lossy(&out.stderr).trim().to_string();
    anyhow::ensure!(
        out.status.success(),
        "svxprobe-elaborate failed ({}): {log}",
        out.status
    );
    Ok((out.stdout, log))
}

/// What the harness said about a design that it did elaborate. It goes on after compile
/// errors, so the model can have holes that nothing else tells of (#338).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HarnessReport {
    pub errors: usize,
    /// The rendered errors, and warnings about the designlist. Empty if there are none.
    pub messages: String,
}

impl HarnessReport {
    /// Take apart the stderr of a successful run, which ends in
    /// `elaborated <design>: <n> nodes, <m> files, <k> errors`. A harness from before that
    /// count still gives its messages.
    fn parse(log: &str) -> Self {
        let (messages, last) = log.rsplit_once('\n').unwrap_or(("", log));
        if !last.starts_with("elaborated ") {
            return Self {
                errors: 0,
                messages: log.to_string(),
            };
        }
        let count = last
            .rsplit(", ")
            .next()
            .and_then(|s| s.strip_suffix(" errors"));
        Self {
            errors: count.and_then(|n| n.parse().ok()).unwrap_or(0),
            messages: messages.trim_end().to_string(),
        }
    }
}

/// Elaborate a designlist straight to `out`, returning the harness stderr.
///
/// The on-disk shape (#255), for callers that need a real *file* — the
/// benchmark matrix copies one into its scratch dir and `ingest::from_path`
/// builds `.schemview_data/` beside it. Writing from the child also keeps a
/// possibly-hundreds-of-MB model out of this process entirely, which
/// [`elaborate_to_json`] cannot avoid.
pub fn elaborate_to_file(
    filelist: &str,
    top: &str,
    incdirs: &[String],
    hls_src: &[String],
    out: &Path,
) -> Result<String> {
    let mut cmd = harness_command(filelist, top, incdirs, hls_src)?;
    cmd.arg("-o").arg(out);
    // Echo progress as it arrives rather than capturing it and dumping it at
    // the end: elaborating a real design takes minutes, and `output()` would
    // show nothing at all until it finished. Reading the one pipe inline is
    // deadlock-free precisely *because* stdout is not piped — with `-o <path>`
    // the harness writes the model to disk, so there is no second pipe to fill.
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(harness_spawn_error)?;
    let mut log = String::new();
    if let Some(pipe) = child.stderr.take() {
        for line in std::io::BufReader::new(pipe).lines() {
            let line = line.context("reading svxprobe-elaborate output")?;
            eprintln!("{line}");
            log.push_str(&line);
            log.push('\n');
        }
    }
    let status = child.wait().context("waiting for svxprobe-elaborate")?;
    let log = log.trim().to_string();
    // The harness exits nonzero *without writing the file* when nothing
    // elaborated for the requested top, so this is an exact guard against a
    // blank model — no need to re-read what the child just wrote.
    anyhow::ensure!(
        status.success(),
        "svxprobe-elaborate failed ({status}): {log}"
    );
    Ok(log)
}

/// A reference to a model node, for the frontend.
#[derive(Debug, Clone, Serialize)]
pub struct NodeRef {
    pub id: NodeId,
    pub path: String,
    pub kind: String,
}

/// Where the source view should scroll.
#[derive(Debug, Clone, Serialize)]
pub struct SourceLoc {
    pub file: u32,
    pub path: String,
    pub line: u32,
    /// Last line the construct spans (1-based, inclusive). The frontend highlights
    /// `line..=end_line` by line number — line numbers are line-ending-independent,
    /// so the highlight is correct whether the `def_range` byte offsets were computed
    /// against an LF or CRLF checkout (#203).
    pub end_line: u32,
    /// 1-based byte column in the file, like the offsets: not a column of the text shown.
    pub col: u32,
    pub offset: u32,
    pub end_offset: u32,
}

/// The waveform target for a selection.
#[derive(Debug, Clone, Serialize)]
pub struct WaveLink {
    pub in_trace: bool,
    pub var_ref: u32,
    pub signal_ref: u32,
    pub full_name: String,
    /// value→name members when the signal is enum-typed, for FSM state display (#81).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enum_map: Option<Vec<EnumMember>>,
}

/// A full cross-probe answer: the anchor, where each other view goes, and the
/// picker alternatives.
#[derive(Debug, Clone, Serialize)]
pub struct ProbeResponse {
    pub anchor: NodeRef,
    pub source: Option<SourceLoc>,
    /// The cross-language counterpart location (#159): the C/C++ span that `source`'s
    /// generated-RTL span maps to via the HLS provenance map, when one exists. Lets the
    /// frontend highlight both the RTL and C panes from one probe. `None` when the design
    /// has no provenance map or the anchor's span isn't covered by it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapped_source: Option<SourceLoc>,
    pub wave: WaveLink,
    pub alternatives: Vec<NodeRef>,
}

/// One source file in the loaded design (#159), for the frontend to enumerate and open
/// — in particular the C/C++ files an HLS design references, so it can reveal a C
/// source pane. `language` mirrors `FileEntry::language` (`None` ⇒ SystemVerilog).
#[derive(Debug, Clone, Serialize)]
pub struct SourceFile {
    pub id: u32,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// One identifier occurrence in a source file (#225), for the source pane's semantic
/// coloring: a declaration name token or a resolved value reference, with the span the
/// frontend paints over and the kind that picks the color. The span is one of the text that
/// `source_text` returns: `line` and `col` are 1-based, and `col` and `len` count UTF-16
/// units (the model has bytes). The model's `rel`/`offset` stay backend-only — the pane
/// needs neither to render.
#[derive(Debug, Clone, Serialize)]
pub struct NameRefDto {
    pub line: u32,
    pub col: u32,
    pub len: u32,
    /// The `NameClass`, kebab-cased (`enum-member`), matching the class the model stores.
    pub cls: String,
}

/// One node of the lazy instance-hierarchy tree (#92): a structural scope with
/// its children populated down to the requested depth. `expandable` flags an
/// unexpanded node that has more levels below, so the frontend fetches them on
/// demand instead of loading the whole tree at startup.
#[derive(Debug, Clone, Serialize)]
pub struct TreeNode {
    /// Last path segment (e.g. `g_lane[0]`, `memory`).
    pub label: String,
    /// Canonical model path — feeds straight into `scope_graph`/`setScope`.
    pub path: String,
    /// Module/interface type sublabel (same recovery as schematic boxes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    pub expandable: bool,
    pub children: Vec<TreeNode>,
}

/// One expansion step of a schematic trace, as the frontend names it (#244 PR2).
///
/// The seed is a canonical model **path**, not a `NodeId`: that is what a pin, a
/// wire and a box already carry (`SchPort.path`, `SchEdge.net_path`,
/// `SchNode.path`), and it is what survives in a detached pane's `localStorage`
/// snapshot across a reload — a node id would not.
///
/// `depth` is optional and defaults to one hop, because the affordance it backs is
/// a single click on a fan-in/fan-out control.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceStepReq {
    pub path: String,
    pub dir: Dir,
    #[serde(default)]
    pub depth: Option<usize>,
    /// Per-step fan-out override (#244 PR4) — what the "N more…" affordance sends
    /// so expanding one capped signal does not un-cap the whole trace. Unlike
    /// `depth` this is **not** clamped to the shared budget: exceeding it is the
    /// entire point, and `ConeLimits::boxes` still bounds the result.
    #[serde(default)]
    pub fanout: Option<usize>,
}

/// One signal declared directly inside a scope (#171) — a row of a waveform pane's
/// signal picker. The tree lists the design's scopes (`hierarchy_tree`); this lists
/// what is *inside* one, so a pane picks its own lanes without borrowing another
/// window's tree.
///
/// Every field is the cross-probe's own answer for `path` rather than a
/// re-derivation, so a row and the `probe_node` that follows it cannot disagree.
/// Note there is deliberately no `dir`: a modport member's direction is relative to
/// the view reading it, so one signal's equivalence set carries contradictory
/// directions (`out` of a producer's view, `in` to a consumer's). No single model
/// answer ⇒ no field.
#[derive(Debug, Clone, Serialize)]
pub struct SignalEntry {
    /// Canonical model path — the picker's key, and what a click probes.
    pub path: String,
    /// Last path segment, as declared.
    pub name: String,
    /// The *cross-probe's* representative kind for this path. `best_kind` ranks the
    /// backing `Var` above its `Port`, so a module port reports `Var` — that names
    /// the node a click actually selects, which is the point.
    pub kind: NodeKind,
    /// Bit-range (`[31:0]`), or `None` for a scalar. Annotated by the schematic's own
    /// `pin_width`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<String>,
    /// Whether this session's trace carries the signal. False → the frontend dims the
    /// row rather than pruning it: the model has the signal, the trace doesn't.
    pub in_trace: bool,
}

/// The kinds the picker lists: real signal declarations a trace can carry.
///
/// `Param` is excluded — an elaboration-time constant is never in a trace, so it
/// could only ever be a permanently-dimmed row. `Instance`/`GenBlock` and a bare
/// `Interface` are the *tree's* scopes, `Modport` is a view of a bundle, and
/// `Ff`/`Comb`/`Latch`/`Assign` are synthesized boxes with no declaration of their
/// own. Excluding `Interface` also keeps the picker from recursing into a
/// modport-qualified port, whose children's paths live in a *different* scope.
fn is_signal_kind(k: NodeKind) -> bool {
    matches!(
        k,
        NodeKind::Port | NodeKind::Net | NodeKind::Var | NodeKind::Memory
    )
}

/// A generate-for's array container: a named `GenBlock` (`g_lane`) whose
/// children are the unnamed per-iteration `GenBlock`s (`g_lane[0]`, …). The
/// tree hoists these one level (#107) — iterations show, the container
/// doesn't — mirroring the schematic's GenBlock dissolve but keeping the
/// iterations as navigable scopes. Named if/case generate blocks have no
/// unnamed GenBlock children and stay visible.
fn is_gen_array_container(design: &Design, id: NodeId) -> bool {
    design.node(id).is_some_and(|n| {
        n.kind() == NodeKind::GenBlock
            && !n.name().is_empty()
            && n.children().iter().any(|c| {
                design
                    .node(c)
                    .is_some_and(|k| k.kind() == NodeKind::GenBlock && k.name().is_empty())
            })
    })
}

/// The tree children of a scope: its structural-scope children, with each
/// generate-array container replaced by its iteration scopes.
fn tree_children(
    design: &Design,
    node: NodeView<'_>,
    memo: &mut HashMap<NodeId, bool>,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    for c in node.children().iter() {
        if !is_navigable_scope_cached(design, c, memo) {
            continue;
        }
        if is_gen_array_container(design, c) {
            if let Some(cn) = design.node(c) {
                out.extend(
                    cn.children()
                        .iter()
                        .filter(|&g| is_navigable_scope_cached(design, g, memo)),
                );
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Short-circuiting check for whether `node` has at least one tree child (#427):
/// avoids allocating a `Vec` and checking all siblings when `depth == 0` only
/// needs `expandable: bool`.
fn has_tree_children(
    design: &Design,
    node: NodeView<'_>,
    memo: &mut HashMap<NodeId, bool>,
) -> bool {
    for c in node.children().iter() {
        if !is_navigable_scope_cached(design, c, memo) {
            continue;
        }
        if is_gen_array_container(design, c) {
            if let Some(cn) = design.node(c) {
                if cn
                    .children()
                    .iter()
                    .any(|g| is_navigable_scope_cached(design, g, memo))
                {
                    return true;
                }
            }
        } else {
            return true;
        }
    }
    false
}

/// Choose the on-disk path for a model source file. An absolute path is used as-is;
/// otherwise `src_root/path` is preferred, but when that is missing and the stored
/// `path` exists (already relative to the process CWD — e.g. a designlist whose model
/// records `../../fixtures/...`), the stored path wins. This stops a mismatched src
/// root from double-applying `../..` into a non-existent path. When neither exists the
/// joined path is kept, so the "source unavailable" error names the configured
/// location. The existence check is injected so the decision is unit-testable.
fn pick_source_path(src_root: &Path, path: &Path, exists: impl Fn(&Path) -> bool) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    let joined = src_root.join(path);
    if exists(&joined) || !exists(path) {
        joined
    } else {
        path.to_path_buf()
    }
}

/// Identifies the design inputs a [`Session`] was built from (excluding `trace`,
/// which can be swapped independently), so `fork_session` can verify a parent
/// session still holds the same design before sharing its `Arc<Design>` (#421).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum DesignOrigin {
    #[serde(rename_all = "camelCase")]
    Model {
        model: String,
        excluded: Vec<String>,
        src_root: String,
    },
    #[serde(rename_all = "camelCase")]
    Filelist {
        filelist: String,
        top: String,
        incdirs: Vec<String>,
        excluded: Vec<String>,
        src_root: String,
        #[serde(default)]
        hls_src: Vec<String>,
    },
}

impl DesignOrigin {
    /// Normalize all path fields with `f` (e.g. `appimage::user_path`) so comparisons
    /// agree with the normalized paths used during loading.
    pub fn map_paths(self, mut f: impl FnMut(String) -> String) -> Self {
        match self {
            Self::Model {
                model,
                excluded,
                src_root,
            } => Self::Model {
                model: f(model),
                excluded,
                src_root: f(src_root),
            },
            Self::Filelist {
                filelist,
                top,
                incdirs,
                excluded,
                src_root,
                hls_src,
            } => Self::Filelist {
                filelist: f(filelist),
                top,
                incdirs: incdirs.into_iter().map(&mut f).collect(),
                excluded,
                src_root: f(src_root),
                hls_src: hls_src.into_iter().map(&mut f).collect(),
            },
        }
    }
}

/// Opens traces for one session's design. Apart from the session, which can keep
/// answering for its current trace in the meantime (#337).
pub struct TraceLoader {
    design: Arc<Design>,
    model: Option<PathBuf>,
    opts: MatchOptions,
}

/// A trace that is open and matched against a session's design, or a session's lack of one.
pub struct LoadedTrace {
    wave: Option<Arc<Mutex<LoadedWave>>>,
    timescale: Option<TraceTimescale>,
    max_time: u64,
    links: Arc<TraceMatch>,
    path: Option<String>,
}

fn lock_wave(m: &Mutex<LoadedWave>) -> MutexGuard<'_, LoadedWave> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TraceLoader {
    /// Open `trace` and match it. Takes seconds for a large one.
    pub fn open(&self, trace: &str) -> Result<LoadedTrace> {
        let wave = LoadedWave::open(trace)?;
        let timescale = wave.timescale();
        let max_time = wave.max_time();
        // With the model on disk, the new trace's index is cached like a fresh load's
        // (#153); an in-memory (elaborated) design has no cache key, so it matches.
        let links = match &self.model {
            Some(m) => TraceMatch::new_cached(&self.design, &wave, &self.opts, m, Path::new(trace)),
            None => TraceMatch::new(&self.design, &wave, &self.opts),
        };
        Ok(LoadedTrace {
            wave: Some(Arc::new(Mutex::new(wave))),
            timescale,
            max_time,
            links: Arc::new(links),
            path: Some(trace.to_string()),
        })
    }
}

/// A loaded design + trace: the state behind the GUI.
///
/// Query methods take `&self` and waveform reads lock only `wave` (#420), so a
/// shared `Arc<Session>` can serve concurrent schematic/source/probe/waveform
/// requests off the UI thread without contending on one session mutex.
pub struct Session {
    cross: CrossProbe,
    /// `None` until a trace is loaded, for a design opened without one (#339).
    /// Held behind its own `Mutex` so slow waveform reads never block probes or
    /// schematic queries on the same session (#420).
    wave: Option<Arc<Mutex<LoadedWave>>>,
    /// Immutable timescale snapshot from `wave`, read lock-free even during a decode.
    timescale: Option<TraceTimescale>,
    /// Immutable trace end time snapshot from `wave`, read lock-free (#423).
    max_time: u64,
    /// Lazy, bounded-LRU cache of opened source files (#427).
    sources: Arc<SourceCache>,
    /// Memoized `GenBlock` navigability verdicts shared across tree queries (#427).
    navigable_cache: Arc<Mutex<HashMap<NodeId, bool>>>,
    /// The model file the design was ingested from — `None` when it was elaborated
    /// in-memory (no on-disk path, so no wave_index cache key). Kept, with `opts`,
    /// so [`load_trace`](Self::load_trace) can re-match a new trace against this
    /// same design (#176).
    model: Option<PathBuf>,
    opts: MatchOptions,
    /// Inputs this design was loaded/elaborated from, for verifying `fork_session` (#421).
    origin: Option<DesignOrigin>,
    /// Currently open trace path (`None` when opened without a trace), so [`fork`](Self::fork)
    /// can share `TraceMatch` + `LoadedWave` when the requested trace matches (#421).
    trace_path: Option<String>,
}

impl Session {
    /// Load a design (Node-model JSON), a trace, and the excluded scopes; `src_root`
    /// is the base dir for resolving the model's source file paths. An empty `trace`
    /// opens the design without one, and no signal is in the trace until
    /// [`load_trace`](Self::load_trace) (#339).
    pub fn load(
        model: &str,
        trace: &str,
        excluded: Vec<String>,
        src_root: impl AsRef<Path>,
    ) -> Result<Self> {
        let design = svxprobe_ingest::from_path(model)?;
        let origin = DesignOrigin::Model {
            model: model.to_string(),
            excluded: excluded.clone(),
            src_root: src_root.as_ref().to_string_lossy().into_owned(),
        };
        Self::from_design(design, Some(model), trace, excluded, src_root, Some(origin))
    }

    /// Elaborate a designlist with the external pyslang harness, then load the
    /// resulting model (#93). Runs `svxprobe-elaborate` (on `PATH`, or wherever
    /// [`HARNESS_ENV`] points; bundling is future packaging work) as a
    /// subprocess — the roadmap's out-of-process boundary — captures the model
    /// JSON from its stdout via [`elaborate_to_json`], and feeds it to the same
    /// ingest path as [`Session::load`]. No persistent cache: every call
    /// re-elaborates (caching is #21/#22).
    ///
    /// The session comes with what the harness reported, for the user to see.
    pub fn elaborate_and_load(
        filelist: &str,
        top: &str,
        incdirs: &[String],
        trace: &str,
        excluded: Vec<String>,
        src_root: impl AsRef<Path>,
        hls_src: &[String],
    ) -> Result<(Self, HarnessReport)> {
        let (json, log) = elaborate_to_json(filelist, top, incdirs, hls_src)?;
        let design = svxprobe_ingest::from_vec(json)?;
        // The harness itself fails a top that elaborates nothing, so this is
        // belt-and-braces against a *different* design coming back than the one
        // asked for; keep it, and surface whatever the harness said on stderr.
        anyhow::ensure!(
            design.top() == top,
            "elaboration produced no design for top '{top}' — check the top module name \
             and the filelist. Harness output: {log}"
        );
        let origin = DesignOrigin::Filelist {
            filelist: filelist.to_string(),
            top: top.to_string(),
            incdirs: incdirs.to_vec(),
            excluded: excluded.clone(),
            src_root: src_root.as_ref().to_string_lossy().into_owned(),
            hls_src: hls_src.to_vec(),
        };
        // No model file on disk (elaborated in-memory), so no wave_index cache key.
        let session = Self::from_design(design, None, trace, excluded, src_root, Some(origin))?;
        Ok((session, HarnessReport::parse(&log)))
    }

    fn from_design(
        design: Design,
        model: Option<&str>,
        trace: &str,
        excluded: Vec<String>,
        src_root: impl AsRef<Path>,
        origin: Option<DesignOrigin>,
    ) -> Result<Self> {
        let wave = match trace {
            "" => None,
            path => Some(LoadedWave::open(path)?),
        };
        let timescale = wave.as_ref().and_then(LoadedWave::timescale);
        let max_time = wave.as_ref().map_or(0, LoadedWave::max_time);
        let opts = MatchOptions {
            excluded_scopes: excluded,
            anchor: None,
        };
        // With a model file on disk, reuse the persisted wave_index (skips the
        // matcher on repeat launches, #153); otherwise match fresh.
        let cross = match (&wave, model) {
            (None, _) => CrossProbe::without_trace(design),
            (Some(wave), Some(m)) => {
                CrossProbe::build_cached(design, wave, &opts, Path::new(m), Path::new(trace))
            }
            (Some(wave), None) => CrossProbe::build(design, wave, &opts),
        };
        let sources = Arc::new(SourceCache::new(src_root.as_ref()));
        let navigable_cache = Arc::new(Mutex::new(HashMap::new()));
        Ok(Self {
            cross,
            wave: wave.map(|w| Arc::new(Mutex::new(w))),
            timescale,
            max_time,
            sources,
            navigable_cache,
            model: model.map(PathBuf::from),
            opts,
            origin,
            trace_path: (!trace.is_empty()).then(|| trace.to_string()),
        })
    }

    /// Swap this session's trace, reusing the already-ingested design (#176).
    ///
    /// The design is unchanged, so only the trace and its matching are rebuilt: a
    /// waveform pane's "Load trace…" (#170) no longer re-ingests a model — or, worse,
    /// re-runs the elaboration harness — for a design that did not change. Cross-probe
    /// resolution stays a model lookup; the new trace is re-matched through the same
    /// Phase-1 matcher.
    ///
    /// The trace is opened *before* any state changes, so a bad path leaves the
    /// session intact and still serving its current trace.
    ///
    /// Keeps the session borrowed throughout. To go on using it meanwhile, run the two
    /// steps separately: [`trace_loader`](Self::trace_loader), then
    /// [`swap_trace`](Self::swap_trace) or [`with_trace`](Self::with_trace).
    pub fn load_trace(&mut self, trace: &str) -> Result<()> {
        let trace = self.trace_loader().open(trace)?;
        self.swap_trace(trace);
        Ok(())
    }

    pub fn trace_loader(&self) -> TraceLoader {
        TraceLoader {
            design: self.cross.shared_design(),
            model: self.model.clone(),
            opts: self.opts.clone(),
        }
    }

    /// Switch to `trace`, which must come from this session's own
    /// [`trace_loader`](Self::trace_loader). Returns the previous trace, because freeing
    /// a large one takes a while.
    pub fn swap_trace(&mut self, trace: LoadedTrace) -> LoadedTrace {
        LoadedTrace {
            wave: std::mem::replace(&mut self.wave, trace.wave),
            timescale: std::mem::replace(&mut self.timescale, trace.timescale),
            max_time: std::mem::replace(&mut self.max_time, trace.max_time),
            links: self.cross.swap_trace(trace.links),
            path: std::mem::replace(&mut self.trace_path, trace.path),
        }
    }

    /// Build a replacement session sharing this session's design and source-file
    /// table with a newly loaded `trace` (#420). Lets callers swap an `Arc<Session>`
    /// atomically without mutating or blocking in-flight readers of the previous one.
    pub fn with_trace(&self, trace: LoadedTrace) -> Self {
        Self {
            cross: CrossProbe::from_shared(self.cross.shared_design(), trace.links),
            wave: trace.wave,
            timescale: trace.timescale,
            max_time: trace.max_time,
            sources: Arc::clone(&self.sources),
            navigable_cache: Arc::clone(&self.navigable_cache),
            model: self.model.clone(),
            opts: self.opts.clone(),
            origin: self.origin.clone(),
            trace_path: trace.path,
        }
    }

    /// Fork this session, sharing its `Arc<Design>` and source-file table (#421).
    ///
    /// When `trace` is `None` or matches this session's current trace (including
    /// both having no trace), also shares `Arc<TraceMatch>` and the `LoadedWave`
    /// handle with zero disk I/O. When `trace` names a different trace file, opens
    /// and matches only that trace against the shared `Arc<Design>`.
    pub fn fork(&self, trace: Option<&str>) -> Result<Self> {
        let requested = trace.filter(|t| !t.is_empty());
        if trace.is_none() || requested == self.trace_path.as_deref() {
            return Ok(Self {
                cross: CrossProbe::from_shared(
                    self.cross.shared_design(),
                    self.cross.shared_trace(),
                ),
                wave: self.wave.as_ref().map(Arc::clone),
                timescale: self.timescale.clone(),
                max_time: self.max_time,
                sources: Arc::clone(&self.sources),
                navigable_cache: Arc::clone(&self.navigable_cache),
                model: self.model.clone(),
                opts: self.opts.clone(),
                origin: self.origin.clone(),
                trace_path: self.trace_path.clone(),
            });
        }
        match requested {
            None => Ok(Self {
                cross: CrossProbe::from_parts(self.cross.shared_design(), TraceMatch::default()),
                wave: None,
                timescale: None,
                max_time: 0,
                sources: Arc::clone(&self.sources),
                navigable_cache: Arc::clone(&self.navigable_cache),
                model: self.model.clone(),
                opts: self.opts.clone(),
                origin: self.origin.clone(),
                trace_path: None,
            }),
            Some(path) => {
                let loaded = self.trace_loader().open(path)?;
                Ok(self.with_trace(loaded))
            }
        }
    }

    /// Shared handle to the elaborated design (for sharing checks and tests, #421).
    pub fn shared_design(&self) -> Arc<Design> {
        self.cross.shared_design()
    }

    /// The design inputs this session was loaded or elaborated from (#421).
    pub fn origin(&self) -> Option<&DesignOrigin> {
        self.origin.as_ref()
    }

    pub fn design_top(&self) -> String {
        self.cross.design().top().to_string()
    }

    pub fn scope_graph(&self, scope: &str) -> Option<SchematicGraph> {
        scope_graph(self.cross.design(), scope)
    }

    /// [`scope_graph`] at an explicit [`Projection`] (#157 PR4). The bare method is
    /// exactly this at [`Projection::ProcessLevel`]; the shell forwards the frontend's
    /// gate-level toggle here.
    pub fn scope_graph_with(&self, scope: &str, projection: Projection) -> Option<SchematicGraph> {
        scope_graph_with(self.cross.design(), scope, projection)
    }

    /// [`scope_graph_with`] with explicit level-of-detail compression controls (#425).
    pub fn scope_graph_lod(
        &self,
        scope: &str,
        projection: Projection,
        lod: &ScopeLod,
    ) -> Option<SchematicGraph> {
        scope_graph_lod(self.cross.design(), scope, projection, lod)
    }

    /// The instance-hierarchy tree under `scope`, `depth` levels deep (#92).
    /// Tree nodes are the structural scopes (`Instance` / `GenBlock` — the same
    /// kinds `scope_graph` accepts as roots, so every node is navigable); the
    /// frontend expands lazily by re-calling with a child's path. `None` when
    /// `scope` names no structural node.
    pub fn hierarchy_tree(&self, scope: &str, depth: usize) -> Option<TreeNode> {
        let design = self.cross.design();
        let mut memo = self
            .navigable_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let root = design
            .nodes_at_path(scope)
            .iter()
            .copied()
            .find(|&id| is_navigable_scope_cached(design, id, &mut memo))?;
        self.tree_node(root, depth, &mut memo)
    }

    /// The signals declared directly inside `scope` (#171) — the rows of a waveform
    /// pane's signal picker, listed in declaration order (matching the source; a sort
    /// would be one more place to diverge). `None` when `scope` names no structural
    /// scope, so the shell 404s it exactly as `hierarchy_tree` does; `Some(vec![])`
    /// for a real scope that declares nothing.
    ///
    /// Roots are **every** structural node at the path, not the first: a path can
    /// carry several (the fixture's `core.genblk1` is three `GenBlock`s, only one of
    /// which holds children), and a tree row carries only a path — so the union is
    /// the only answer consistent with whichever identical row the user clicked.
    /// This deliberately diverges from `hierarchy_tree`'s `find`.
    ///
    /// Children are never recursed. Beyond scope-vs-signal, an `Interface` port's
    /// children carry the *underlying members'* paths, which live in another scope
    /// entirely — recursing would list a neighbour's signals here.
    pub fn scope_signals(&self, scope: &str) -> Option<Vec<SignalEntry>> {
        let design = self.cross.design();
        let roots: Vec<NodeId> = {
            let mut memo = self
                .navigable_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            design
                .nodes_at_path(scope)
                .iter()
                .copied()
                .filter(|&id| is_navigable_scope_cached(design, id, &mut memo))
                .collect()
        };
        if roots.is_empty() {
            return None;
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out = Vec::new();
        for root in roots {
            let Some(rn) = design.node(root) else {
                continue;
            };
            for c in rn.children().iter() {
                let Some(n) = design.node(c) else { continue };
                if !is_signal_kind(n.kind()) {
                    continue;
                }
                // Every port is two nodes at one path — the `Port` and its backing
                // `Var` (the dual-node pattern `ingest` whitelists). One signal, one
                // row: dedupe on the canonical path, which is what identifies it.
                if !seen.insert(n.path()) {
                    continue;
                }
                if let Some(e) = self.signal_entry(n.path()) {
                    out.push(e);
                }
            }
        }
        Some(out)
    }

    /// One picker row, answered directly from `CrossProbe::signal_summary` (#427):
    /// picks the equivalence set's `best_kind` representative (backing `Var` over
    /// `Port`) and checks `WaveIndex` across the full equivalence set — identical to
    /// `probe_node` without allocating a `BTreeMap`/`Selection` per signal.
    fn signal_entry(&self, path: &str) -> Option<SignalEntry> {
        let (anchor, in_trace) = self.cross.signal_summary(path)?;
        let design = self.cross.design();
        let n = design.node(anchor)?;
        Some(SignalEntry {
            path: n.path().to_string(),
            name: n.name().to_string(),
            kind: n.kind(),
            width: pin_width(design, n),
            in_trace,
        })
    }

    fn tree_node(
        &self,
        id: NodeId,
        depth: usize,
        memo: &mut HashMap<NodeId, bool>,
    ) -> Option<TreeNode> {
        let design = self.cross.design();
        let n = design.node(id)?;
        let (expandable, children) = if depth > 0 {
            let kids = tree_children(design, n, memo);
            let exp = !kids.is_empty();
            let ch = kids
                .iter()
                .filter_map(|&c| self.tree_node(c, depth - 1, memo))
                .collect();
            (exp, ch)
        } else {
            // Short-circuit on the first navigable child when only `expandable` is needed (#427).
            (has_tree_children(design, n, memo), Vec::new())
        };
        Some(TreeNode {
            label: n.path().rsplit('.').next().unwrap_or(n.path()).to_string(),
            path: n.path().to_string(),
            module: module_of(design, n),
            expandable,
            children,
        })
    }

    /// The schematic trace mode's graph (#244 PR2): the accumulated fan-in/out of
    /// an ordered list of expansion steps, each naming its seed by canonical path.
    ///
    /// The whole list is re-walked per call rather than merged into the caller's
    /// existing graph, because `PinAlloc` hands out pin ids from a per-call
    /// counter — two calls' ids are not comparable, so re-deriving is what keeps
    /// them consistent. The frontend therefore holds a list of steps, not a graph.
    ///
    /// Errors on a path that names no node, rather than quietly returning a
    /// smaller graph: a step the user asked for and did not get is a bug report,
    /// not a rendering decision.
    pub fn trace_graph(
        &self,
        steps: &[TraceStepReq],
        limits: ConeLimits,
        projection: Projection,
    ) -> Result<SchematicGraph> {
        let design = self.cross.design();
        let resolved: Result<Vec<TraceStep>> = steps
            .iter()
            .map(|s| {
                // Any node at the path will do: `seed_signals` re-expands a signal
                // seed over `nodes_at_path` itself, so the port/backing-net dual
                // node folds back in whichever one is picked, and a box path names
                // exactly one node anyway.
                let seed = *design
                    .nodes_at_path(&s.path)
                    .first()
                    .with_context(|| format!("trace seed not found: {}", s.path))?;
                Ok(TraceStep {
                    seed,
                    dir: s.dir,
                    // One click is one hop; a step may not outrun the global cap.
                    depth: s.depth.unwrap_or(1).min(limits.depth),
                    fanout: s.fanout,
                })
            })
            .collect();
        Ok(trace_graph(design, &resolved?, limits, projection))
    }

    pub fn source_text(&self, file: u32) -> Result<String> {
        self.source(file)?.read()
    }

    /// The source file `file`, lazily retrieved from the bounded-LRU cache (#427)
    /// so callers can read it outside any session lock.
    pub fn source(&self, file: u32) -> Result<Arc<Source>> {
        self.sources.get_or_create(self.cross.design(), file)
    }

    /// Every source file in the loaded design, with its language (#159). The frontend
    /// uses this to reveal a C/C++ source pane when the design references non-SV files
    /// (an HLS flow) and to populate that pane's file picker.
    pub fn source_files(&self) -> Vec<SourceFile> {
        self.cross
            .design()
            .files()
            .map(|f| SourceFile {
                id: f.id,
                path: f.path.to_string(),
                language: f.language.map(str::to_string),
            })
            .collect()
    }

    /// Every identifier occurrence in `file` (#225), for the source pane's semantic
    /// coloring. The bulk feed — one call per rendered file — so the pane never point-
    /// probes per token. Answered straight from the model's `name_refs` index; empty for
    /// a model elaborated without `--name-refs` (so the pane just renders lexically).
    /// They are places in the file's text, so that has to be read first.
    pub fn name_refs(&self, file: u32) -> Result<Vec<NameRefDto>> {
        let source = self.source(file)?;
        let text = source.text()?;
        let refs = self.cross.design().name_refs_in_file(file);
        let dto = |r: NameRefView<'_>| {
            let (col, len) = text.columns(r.line, r.col, r.len)?;
            Some(NameRefDto {
                line: r.line,
                col,
                len,
                cls: r.class.as_str().to_string(),
            })
        };
        Ok(refs.filter_map(dto).collect())
    }

    pub fn signal_values(&self, signal_ref: u32) -> Result<SignalValues> {
        match &self.wave {
            Some(wave) => lock_wave(wave).signal_values(signal_ref),
            None => Ok(SignalValues::default()),
        }
    }

    /// Pixel-decimated waveform window for one signal (or sub-bus slice) (#423).
    pub fn signal_window(
        &self,
        signal_ref: u32,
        t0: u64,
        t1: u64,
        width_px: u32,
        slice: Option<BitSlice>,
    ) -> Result<SignalWindow> {
        match &self.wave {
            Some(wave) => lock_wave(wave).signal_window(signal_ref, t0, t1, width_px, slice),
            None => Ok(SignalWindow::default()),
        }
    }

    /// Batch marker readout for `queries` at exact 64-bit tick `t` (or latest if `None`) (#423).
    pub fn values_at(&self, queries: &[SignalQuery], t: Option<u64>) -> Result<Vec<MarkerValue>> {
        match &self.wave {
            Some(wave) => lock_wave(wave).values_at(queries, t),
            None => Ok(vec![MarkerValue::default(); queries.len()]),
        }
    }

    /// Closest value-change timestamp to `t` across `signal_refs` (#423).
    pub fn nearest_edge(&self, signal_refs: &[u32], t: u64) -> Result<Option<u64>> {
        match &self.wave {
            Some(wave) => lock_wave(wave).nearest_edge(signal_refs, t),
            None => Ok(None),
        }
    }

    /// Release decoded waveform buffers for signals no longer displayed (#426).
    pub fn unload_signals(&self, signal_refs: &[u32]) {
        if let Some(wave) = &self.wave {
            lock_wave(wave).unload_signals(signal_refs);
        }
    }

    /// The trace's timescale (tick → physical time), for time-axis labelling.
    /// Read from the snapshot taken at open time, so it never blocks on a waveform decode.
    pub fn trace_timescale(&self) -> Option<TraceTimescale> {
        self.timescale.clone()
    }

    /// The trace's largest raw timestamp (0 when no trace is loaded), read lock-free (#423).
    pub fn trace_max_time(&self) -> u64 {
        self.max_time
    }

    // -- cross-probe --------------------------------------------------------

    pub fn probe_signal(&self, full_name: &str, _context: Option<&str>) -> Option<ProbeResponse> {
        let r = self.cross.from_signal(full_name)?;
        Some(self.response(r))
    }

    pub fn probe_node(&self, path: &str, context: Option<&str>) -> Option<ProbeResponse> {
        let ctx = self.resolve_context(context);
        let r = self.cross.from_node_path_in(path, ctx)?;
        Some(self.response(r))
    }

    /// What stands at a place in the text of `file`: `line` and `col` are 1-based, and
    /// `col` counts UTF-16 units, as a browser does. The text has to be read first: a place
    /// is only known in the text that was shown.
    pub fn probe_source(
        &self,
        file: u32,
        line: u32,
        col: u32,
        context: Option<&str>,
    ) -> Result<Option<ProbeResponse>> {
        let offset = self.source(file)?.text()?.offset_at(line, col);
        let ctx = self.resolve_context(context);
        let r = offset.and_then(|offset| self.cross.from_source_in(file, offset, ctx));
        Ok(r.map(|r| self.response(r)))
    }

    // -- helpers ------------------------------------------------------------

    fn resolve_context(&self, context: Option<&str>) -> Option<NodeId> {
        context.and_then(|c| self.cross.design().nodes_at_path(c).first().copied())
    }

    fn node_ref(&self, id: NodeId) -> NodeRef {
        let n = self.cross.design().node(id);
        NodeRef {
            id,
            path: n.map(|n| n.path().to_string()).unwrap_or_default(),
            kind: n.map(|n| format!("{:?}", n.kind())).unwrap_or_default(),
        }
    }

    fn response(&self, r: Resolution) -> ProbeResponse {
        let source = self.source_loc(&r.selection);
        // The C/C++ counterpart of the (RTL) anchor's span, via the provenance map (#159).
        let mapped_source = source.as_ref().and_then(|s| self.mapped_source_loc(s));
        ProbeResponse {
            anchor: self.node_ref(r.selection.anchor),
            source,
            mapped_source,
            wave: self.wave_link(&r.selection),
            alternatives: r.alternatives.iter().map(|&id| self.node_ref(id)).collect(),
        }
    }

    /// The C/C++ `SourceLoc` a generated-RTL `SourceLoc` maps to, via the HLS provenance
    /// map (#159). A pure lookup off the model spine — `None` when the design carries no
    /// provenance or the RTL span isn't covered.
    fn mapped_source_loc(&self, rtl: &SourceLoc) -> Option<SourceLoc> {
        let r = self
            .cross
            .design()
            .mapped_from_gen(rtl.file, rtl.offset as usize)?;
        Some(self.source_loc_of(r))
    }

    fn source_loc_of(&self, r: Range) -> SourceLoc {
        let file = self.cross.design().file(r.file);
        SourceLoc {
            file: r.file,
            path: file.map(|f| f.path.to_string()).unwrap_or_default(),
            line: r.start.line,
            end_line: r.end.line,
            col: r.start.col,
            offset: r.start.offset,
            end_offset: r.end.offset,
        }
    }

    fn source_loc(&self, sel: &Selection) -> Option<SourceLoc> {
        let st = self.cross.to_source(sel);
        let r = st.def.or(st.inst)?;
        Some(self.source_loc_of(r))
    }

    fn wave_link(&self, sel: &Selection) -> WaveLink {
        match self.cross.to_wave(sel) {
            WaveTarget::Linked { var_ref, full_name } => WaveLink {
                in_trace: true,
                var_ref,
                signal_ref: self
                    .cross
                    .wave_var(var_ref)
                    .map(|v| v.signal_ref)
                    .unwrap_or(0),
                full_name,
                enum_map: self.enum_members(sel.anchor),
            },
            WaveTarget::NotInTrace => WaveLink {
                in_trace: false,
                var_ref: 0,
                signal_ref: 0,
                full_name: String::new(),
                enum_map: None,
            },
        }
    }

    /// The enum members for a node's declared type, when that type is an enum.
    fn enum_members(&self, node: NodeId) -> Option<Vec<EnumMember>> {
        let design = self.cross.design();
        let type_ = design.node(node)?.type_()?;
        design.enum_for_type(type_).map(|e| e.members)
    }
}

#[cfg(test)]
mod tests {
    use super::{harness_command, pick_source_path, HarnessReport};
    use std::path::{Path, PathBuf};

    fn argv(cmd: &std::process::Command) -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_harness_report_leaves_out_the_closing_line() {
        let report = |log: &str| {
            let r = HarnessReport::parse(log);
            (r.errors, r.messages)
        };
        let done = "elaborated soc: 7 nodes, 2 files";
        assert_eq!(report(&format!("{done}, 0 errors")), (0, String::new()));
        let log = format!("a.sv:1:1: error: unknown module 'm'\n  m u();\n{done}, 12 errors");
        let messages = "a.sv:1:1: error: unknown module 'm'\n  m u();".to_string();
        assert_eq!(report(&log), (12, messages));
        // From a harness that does not count, or says something else altogether.
        assert_eq!(report(&format!("oh\n{done}")), (0, "oh".into()));
        assert_eq!(report("oh\nwell"), (0, "oh\nwell".into()));
        assert_eq!(report(""), (0, String::new()));
    }

    // The one argv builder is what #255 is *for*: the app's designlist load and
    // the benchmark's `real` basis share it, so --gate-level/--name-refs cannot
    // drift between them. `tests/session.rs` exercises the same flags but skips
    // without a harness, so this pure test pins them everywhere. Assert verbatim.
    #[test]
    fn the_harness_argv_always_carries_gate_level_and_name_refs() {
        let cmd = harness_command("soc.f", "soc_top", &[], &[]).expect("valid");
        assert_eq!(
            argv(&cmd),
            [
                "--top",
                "soc_top",
                "-f",
                "soc.f",
                "--gate-level",
                "--name-refs"
            ]
        );
    }

    #[test]
    fn the_harness_argv_repeats_include_dirs_and_declared_c_sources() {
        let cmd = harness_command(
            "soc.f",
            "soc_top",
            &["rtl/inc".into(), "vendor/inc".into()],
            &["src/foo.cpp".into(), "src/".into()],
        )
        .expect("valid");
        assert_eq!(
            argv(&cmd),
            [
                "--top",
                "soc_top",
                "-f",
                "soc.f",
                "-I",
                "rtl/inc",
                "-I",
                "vendor/inc",
                "--gate-level",
                "--name-refs",
                // --hls-map only appears once C sources are declared (#222); a
                // pure-RTL design must not pay for the provenance scan.
                "--hls-map",
                "--hls-src",
                "src/foo.cpp",
                "--hls-src",
                "src/",
            ]
        );
    }

    #[test]
    fn an_empty_top_is_rejected_before_the_harness_is_spawned() {
        assert!(harness_command("soc.f", "   ", &[], &[]).is_err());
    }

    // The bug (#204/#205 follow-up): a designlist model records `../../fixtures/x.sv`,
    // already resolvable from the CWD, but a stale `src_root` double-applies `../..`.
    // The stored path must win when the joined path misses.
    #[test]
    fn falls_back_to_stored_path_when_joined_is_missing() {
        let src = Path::new("../..");
        let p = Path::new("../../fixtures/rtl/x.sv");
        // Only the stored path exists on disk.
        let picked = pick_source_path(src, p, |c| c == p);
        assert_eq!(picked, PathBuf::from("../../fixtures/rtl/x.sv"));
    }

    #[test]
    fn prefers_joined_path_when_it_exists() {
        let src = Path::new("/root");
        let p = Path::new("fixtures/rtl/x.sv");
        let joined = PathBuf::from("/root/fixtures/rtl/x.sv");
        let picked = pick_source_path(src, p, |c| c == joined);
        assert_eq!(picked, joined);
    }

    #[test]
    fn keeps_joined_path_for_the_error_when_neither_exists() {
        let src = Path::new("/root");
        let p = Path::new("fixtures/rtl/x.sv");
        let picked = pick_source_path(src, p, |_| false);
        assert_eq!(picked, PathBuf::from("/root/fixtures/rtl/x.sv"));
    }

    #[test]
    fn absolute_path_is_used_as_is() {
        let abs = Path::new("/abs/rtl/x.sv");
        let picked = pick_source_path(Path::new("/root"), abs, |_| false);
        assert_eq!(picked, PathBuf::from("/abs/rtl/x.sv"));
    }

    #[test]
    fn wave_lock_does_not_block_probes_or_queries() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let fx = root.join("fixtures/picorv32_soc");
        let session = Arc::new(
            super::Session::load(
                fx.join("golden/hierarchy.json").to_str().unwrap(),
                fx.join("traces/picorv32_soc.fst").to_str().unwrap(),
                vec!["TOP".into(), "tb".into(), "soc_pkg".into()],
                &root,
            )
            .expect("load fixture"),
        );

        // Hold the waveform mutex on this thread, simulating a slow signal decode.
        let wave_guard = super::lock_wave(session.wave.as_ref().expect("trace loaded"));

        let s = Arc::clone(&session);
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let probed = s
                .probe_node("picorv32_soc.clk", None)
                .expect("probe_node while wave locked");
            assert!(probed.wave.in_trace);
            assert!(s.scope_graph("picorv32_soc").is_some());
            assert!(s.hierarchy_tree("picorv32_soc", 1).is_some());
            assert!(s.scope_signals("picorv32_soc").is_some());
            assert!(s.trace_timescale().is_some());
            let files = s.source_files();
            assert!(!files.is_empty());
            let _ = s.source_text(files[0].id).expect("source_text");
            let _ = s.name_refs(files[0].id).expect("name_refs");
            tx.send(probed.wave.signal_ref).unwrap();
        });

        let sig_ref = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("non-waveform queries must not block on the wave mutex");
        worker.join().unwrap();

        // Once the wave mutex is released, waveform reads succeed normally.
        drop(wave_guard);
        let vals = session.signal_values(sig_ref).expect("signal_values");
        assert!(!vals.times.is_empty());
    }

    #[test]
    fn scope_signals_matches_probe_node_and_source_cache_is_lazy_lru() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let fx = root.join("fixtures/picorv32_soc");
        let session = super::Session::load(
            fx.join("golden/hierarchy.json").to_str().unwrap(),
            fx.join("traces/picorv32_soc.fst").to_str().unwrap(),
            vec!["TOP".into(), "tb".into(), "soc_pkg".into()],
            &root,
        )
        .expect("load fixture");

        // SourceCache starts empty (zero eager Arc<Source> allocations at load time).
        assert_eq!(session.sources.len(), 0);

        // Verify direct signal_summary matches full probe_node on every signal of top + core.
        for scope in ["picorv32_soc", "picorv32_soc.g_lane[0].core"] {
            let sigs = session.scope_signals(scope).expect("scope_signals");
            assert!(!sigs.is_empty(), "{scope} must have signals");
            for s in sigs {
                let p = session.probe_node(&s.path, None).expect("probe_node");
                assert_eq!(s.path, p.anchor.path);
                assert_eq!(format!("{:?}", s.kind), p.anchor.kind);
                assert_eq!(s.in_trace, p.wave.in_trace);
            }
        }

        // Verify bounded LRU eviction on SourceCache with cap = 2.
        let files = session.source_files();
        assert!(files.len() >= 3, "fixture has >= 3 source files");
        let cache = super::SourceCache::with_capacity(&root, 2);
        let design = session.cross.design();
        let s0 = cache.get_or_create(design, files[0].id).unwrap();
        let s1 = cache.get_or_create(design, files[1].id).unwrap();
        assert_eq!(cache.len(), 2);
        // Touch files[0] so files[1] becomes LRU.
        let s0_again = cache.get_or_create(design, files[0].id).unwrap();
        assert!(std::sync::Arc::ptr_eq(&s0, &s0_again));
        // Inserting files[2] evicts files[1], keeping files[0] resident.
        let _s2 = cache.get_or_create(design, files[2].id).unwrap();
        assert_eq!(cache.len(), 2);
        assert!(std::sync::Arc::ptr_eq(
            &s0,
            &cache.get_or_create(design, files[0].id).unwrap()
        ));
        let s1_reloaded = cache.get_or_create(design, files[1].id).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&s1, &s1_reloaded));
    }
}
