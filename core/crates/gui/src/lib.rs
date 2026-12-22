//! GUI session logic for hdl-schemview (roadmap Phase 3, the app's brain).
//!
//! Holds a loaded design + trace and answers the requests the three views make —
//! schematic graphs, cross-probe resolutions, source text, and signal values —
//! as serializable DTOs. UI-toolkit-free so it builds and tests in CI; the Tauri
//! shell in `app/src-tauri` is a thin wrapper that exposes these as commands.

use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};

pub mod startup;
use serde::{Deserialize, Serialize};
pub use startup::{StartupArgs, StartupError};
use svxprobe_matcher::MatchOptions;
use svxprobe_model::{Design, Dir, EnumMember, NodeId, NodeKind};
use svxprobe_schematic::{
    cone, expand, expand_with, is_navigable_scope, module_of, pin_width, scope_graph,
    scope_graph_with, trace_graph, TraceStep,
};
// Re-exported so the shell and tests name the projection + graph DTOs through the
// session crate (the Tauri layer's single import surface), not the schematic crate.
pub use svxprobe_schematic::{ConeLimits, Projection, SchematicGraph};
use svxprobe_wave::{LoadedWave, TraceTimescale, ValueChange};
use svxprobe_xprobe::{CrossProbe, Resolution, Selection, TraceMatch, WaveTarget};

/// The name the elaboration harness is resolved under, on `PATH`.
const HARNESS_BIN: &str = "svxprobe-elaborate";

/// Overrides [`HARNESS_BIN`] with an explicit path to the harness executable.
///
/// The isolated-machine runbook (`docs/benchmarking.md`) deliberately invokes
/// `elaborate/.venv/Scripts/svxprobe-elaborate.exe` **by absolute path** so uv
/// never tries to re-resolve the environment — which a `PATH`-only lookup
/// cannot express. Needed by the benchmark's designlist mode (#255) on exactly
/// the machine that mode exists for.
pub const HARNESS_ENV: &str = "SVXPROBE_ELABORATE";

/// Message shown when [`HARNESS_BIN`] is not on `PATH` (#240, ADR 0009 tier 1).
///
/// Elaboration is the one runtime dependency the app does not carry: it needs
/// Python + pyslang out-of-process. Bundling it is tier 2, gated on a
/// PyInstaller spike — so on the isolated target machine this state is normal
/// and permanent, and the message has to name the *other* way to get a design
/// in (elaborate elsewhere, copy the JSON) rather than only "install this".
///
/// Multi-line by design; the status pane renders `\n` (`.log-row` is
/// `white-space: pre-wrap`).
pub fn harness_missing_message() -> String {
    format!(
        "'{HARNESS_BIN}' was not found on PATH, so a designlist (.f) cannot be elaborated.\n\
         This build does not bundle the elaboration harness — it needs Python 3.11+ with pyslang.\n\
         \n\
         Two ways forward:\n\
         \x20 1. Install the harness on this machine (see elaborate/README.md), then reload.\n\
         \x20 2. Elaborate on a connected machine and copy the resulting hierarchy.json here,\n\
         \x20    then open it with 'Load model' instead of a designlist.\n\
         \n\
         Option 2 is the supported workflow for an isolated environment; see app/README.md."
    )
}

/// The harness executable to spawn: [`HARNESS_ENV`] when set, else [`HARNESS_BIN`].
pub fn harness_bin() -> std::ffi::OsString {
    std::env::var_os(HARNESS_ENV)
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| HARNESS_BIN.into())
}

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

/// Discriminate "not installed" from every other spawn failure.
///
/// On the isolated target machine (ADR 0009 tier 1) a missing harness is the
/// *expected* state, not a fault, and it has a concrete way forward — so it
/// gets its own actionable message instead of a bare OS error. Windows resolves
/// `.exe` via PATHEXT, so an unactivated venv lands here too, which is the
/// common developer case.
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
/// coloring: a declaration name token or a resolved value reference, with the byte span
/// (`line`/`col`/`len`) the frontend paints over and the kind that picks the color. The
/// model's `rel`/`offset` stay backend-only — the pane needs neither to render.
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
    /// Declared bit-range (`[31:0]`), enum width fallback included; `None` for a
    /// scalar. Annotated by the schematic's own `pin_width`.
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

/// A structural scope the hierarchy tree shows — exactly the roots `scope_graph`
/// accepts, so clicking any tree node yields a schematic. This is the schematic
/// crate's `is_navigable_scope` verbatim (Instances, *navigable* generate blocks, and
/// drillable bare interface bundles), reused rather than re-derived so the tree and
/// the schematic can never disagree on what is navigable. In particular a generate
/// block that holds only logic is not a scope (#184): its contents render dissolved
/// into the enclosing module, so a row for it would be a redundant, dead click.
fn is_tree_scope(design: &Design, id: NodeId) -> bool {
    is_navigable_scope(design, id)
}

/// A generate-for's array container: a named `GenBlock` (`g_lane`) whose
/// children are the unnamed per-iteration `GenBlock`s (`g_lane[0]`, …). The
/// tree hoists these one level (#107) — iterations show, the container
/// doesn't — mirroring the schematic's GenBlock dissolve but keeping the
/// iterations as navigable scopes. Named if/case generate blocks have no
/// unnamed GenBlock children and stay visible.
fn is_gen_array_container(design: &Design, id: NodeId) -> bool {
    design.node(id).is_some_and(|n| {
        n.kind == NodeKind::GenBlock
            && !n.name.is_empty()
            && n.children.iter().any(|&c| {
                design
                    .node(c)
                    .is_some_and(|k| k.kind == NodeKind::GenBlock && k.name.is_empty())
            })
    })
}

/// The tree children of a scope: its structural-scope children, with each
/// generate-array container replaced by its iteration scopes.
fn tree_children(design: &Design, children: &[NodeId]) -> Vec<NodeId> {
    let mut out = Vec::new();
    for &c in children {
        if !is_tree_scope(design, c) {
            continue;
        }
        if is_gen_array_container(design, c) {
            if let Some(cn) = design.node(c) {
                out.extend(
                    cn.children
                        .iter()
                        .copied()
                        .filter(|&g| is_tree_scope(design, g)),
                );
            }
        } else {
            out.push(c);
        }
    }
    out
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

/// A source file of the model, not looked at on disk yet. Apart from the session, so that
/// reading it (from a slow network share, say) does not keep the session busy (#337).
pub struct SourcePath {
    src_root: PathBuf,
    path: String,
}

impl SourcePath {
    pub fn read(&self) -> Result<String> {
        let full = pick_source_path(&self.src_root, Path::new(&self.path), |p| p.exists());
        let context = || format!("reading {}", full.display());
        // Checked before opening: opening a named pipe waits for a writer that may never
        // come. `metadata` follows symlinks.
        let meta = std::fs::metadata(&full).with_context(context)?;
        anyhow::ensure!(meta.is_file(), "{} is not a regular file", full.display());
        std::fs::read_to_string(&full).with_context(context)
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
    wave: Option<LoadedWave>,
    links: TraceMatch,
}

impl TraceLoader {
    /// Open `trace` and match it. Takes seconds for a large one.
    pub fn open(&self, trace: &str) -> Result<LoadedTrace> {
        let wave = LoadedWave::open(trace)?;
        // With the model on disk, the new trace's index is cached like a fresh load's
        // (#153); an in-memory (elaborated) design has no cache key, so it matches.
        let links = match &self.model {
            Some(m) => TraceMatch::new_cached(&self.design, &wave, &self.opts, m, Path::new(trace)),
            None => TraceMatch::new(&self.design, &wave, &self.opts),
        };
        Ok(LoadedTrace {
            wave: Some(wave),
            links,
        })
    }
}

/// A loaded design + trace: the state behind the GUI.
pub struct Session {
    cross: CrossProbe,
    /// `None` until a trace is loaded, for a design opened without one (#339).
    wave: Option<LoadedWave>,
    src_root: PathBuf,
    /// The model file the design was ingested from — `None` when it was elaborated
    /// in-memory (no on-disk path, so no wave_index cache key). Kept, with `opts`,
    /// so [`load_trace`](Self::load_trace) can re-match a new trace against this
    /// same design (#176).
    model: Option<PathBuf>,
    opts: MatchOptions,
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
        Self::from_design(design, Some(model), trace, excluded, src_root)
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
            design.doc.design == top,
            "elaboration produced no design for top '{top}' — check the top module name \
             and the filelist. Harness output: {log}"
        );
        // No model file on disk (elaborated in-memory), so no wave_index cache key.
        let session = Self::from_design(design, None, trace, excluded, src_root)?;
        Ok((session, HarnessReport::parse(&log)))
    }

    fn from_design(
        design: Design,
        model: Option<&str>,
        trace: &str,
        excluded: Vec<String>,
        src_root: impl AsRef<Path>,
    ) -> Result<Self> {
        let wave = match trace {
            "" => None,
            path => Some(LoadedWave::open(path)?),
        };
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
        Ok(Self {
            cross,
            wave,
            src_root: src_root.as_ref().to_path_buf(),
            model: model.map(PathBuf::from),
            opts,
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
    /// [`swap_trace`](Self::swap_trace).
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
            links: self.cross.swap_trace(trace.links),
        }
    }

    pub fn design_top(&self) -> String {
        self.cross.design().doc.design.clone()
    }

    /// Top-level scopes to seed the schematic (the design top).
    pub fn list_scopes(&self) -> Vec<NodeRef> {
        let top = &self.cross.design().doc.design;
        self.cross
            .design()
            .nodes_at_path(top)
            .iter()
            .map(|&id| self.node_ref(id))
            .collect()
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

    /// The instance-hierarchy tree under `scope`, `depth` levels deep (#92).
    /// Tree nodes are the structural scopes (`Instance` / `GenBlock` — the same
    /// kinds `scope_graph` accepts as roots, so every node is navigable); the
    /// frontend expands lazily by re-calling with a child's path. `None` when
    /// `scope` names no structural node.
    pub fn hierarchy_tree(&self, scope: &str, depth: usize) -> Option<TreeNode> {
        let design = self.cross.design();
        let root = design
            .nodes_at_path(scope)
            .iter()
            .copied()
            .find(|&id| is_tree_scope(design, id))?;
        self.tree_node(root, depth)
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
        let roots: Vec<NodeId> = design
            .nodes_at_path(scope)
            .iter()
            .copied()
            .filter(|&id| is_tree_scope(design, id))
            .collect();
        if roots.is_empty() {
            return None;
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out = Vec::new();
        for root in roots {
            let Some(rn) = design.node(root) else {
                continue;
            };
            for &c in &rn.children {
                let Some(n) = design.node(c) else { continue };
                if !is_signal_kind(n.kind) {
                    continue;
                }
                // Every port is two nodes at one path — the `Port` and its backing
                // `Var` (the dual-node pattern `ingest` whitelists). One signal, one
                // row: dedupe on the canonical path, which is what identifies it.
                if !seen.insert(n.path.as_str()) {
                    continue;
                }
                if let Some(e) = self.signal_entry(&n.path) {
                    out.push(e);
                }
            }
        }
        Some(out)
    }

    /// One picker row, answered by the cross-probe itself rather than read off the
    /// child node: `from_node_path` picks the equivalence set's representative
    /// (`best_kind` — the backing `Var` over its `Port`) and `to_wave` answers the
    /// trace question across the *whole* set. Asking the child directly would report
    /// `in_trace: false` for a dual-node `Port` whose `Var` is the matched node — a
    /// row that contradicts its own click.
    fn signal_entry(&self, path: &str) -> Option<SignalEntry> {
        let r = self.cross.from_node_path(path)?;
        let design = self.cross.design();
        let n = design.node(r.selection.anchor)?;
        Some(SignalEntry {
            path: n.path.clone(),
            name: n.name.clone(),
            kind: n.kind,
            width: pin_width(design, &n.type_),
            in_trace: matches!(self.cross.to_wave(&r.selection), WaveTarget::Linked { .. }),
        })
    }

    fn tree_node(&self, id: NodeId, depth: usize) -> Option<TreeNode> {
        let design = self.cross.design();
        let n = design.node(id)?;
        let kids = tree_children(design, &n.children);
        let children = if depth > 0 {
            kids.iter()
                .filter_map(|&c| self.tree_node(c, depth - 1))
                .collect()
        } else {
            Vec::new()
        };
        Some(TreeNode {
            label: n.path.rsplit('.').next().unwrap_or(&n.path).to_string(),
            path: n.path.clone(),
            module: module_of(design, n),
            expandable: !kids.is_empty(),
            children,
        })
    }

    pub fn expand(&self, node: NodeId) -> Option<SchematicGraph> {
        expand(self.cross.design(), node)
    }

    /// [`expand`] at an explicit [`Projection`] (#157 PR4) — the drill-down twin of
    /// [`scope_graph_with`]. The bare method is this at [`Projection::ProcessLevel`].
    pub fn expand_with(&self, node: NodeId, projection: Projection) -> Option<SchematicGraph> {
        expand_with(self.cross.design(), node, projection)
    }

    pub fn cone(&self, net: NodeId, dir: &str, depth: usize) -> SchematicGraph {
        use svxprobe_model::Dir;
        let d = match dir {
            "in" => Dir::In,
            "out" => Dir::Out,
            _ => Dir::Inout,
        };
        cone(self.cross.design(), net, d, depth)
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
        self.source_path(file)?.read()
    }

    /// Where `file` is, for reading it without the session. Resolved against the source
    /// root, robustly: an absolute path is used as-is; otherwise `src_root/path` is
    /// preferred, but when that does not exist and the path resolves as stored (already
    /// relative to the process CWD — e.g. a designlist whose model records
    /// `../../fixtures/...`) the stored path is used. This stops a mismatched src root
    /// from double-applying `../..` into a path that points nowhere (the
    /// `src_root/../../fixtures/...` "source unavailable" error).
    pub fn source_path(&self, file: u32) -> Result<SourcePath> {
        let path = self
            .cross
            .design()
            .doc
            .files
            .iter()
            .find(|f| f.id == file)
            .map(|f| f.path.clone())
            .with_context(|| format!("unknown file id {file}"))?;
        Ok(SourcePath {
            src_root: self.src_root.clone(),
            path,
        })
    }

    /// Every source file in the loaded design, with its language (#159). The frontend
    /// uses this to reveal a C/C++ source pane when the design references non-SV files
    /// (an HLS flow) and to populate that pane's file picker.
    pub fn source_files(&self) -> Vec<SourceFile> {
        self.cross
            .design()
            .doc
            .files
            .iter()
            .map(|f| SourceFile {
                id: f.id,
                path: f.path.clone(),
                language: f.language.clone(),
            })
            .collect()
    }

    /// Every identifier occurrence in `file` (#225), for the source pane's semantic
    /// coloring. The bulk feed — one call per rendered file — so the pane never point-
    /// probes per token. Answered straight from the model's `name_refs` index; empty for
    /// a model elaborated without `--name-refs` (so the pane just renders lexically).
    pub fn name_refs(&self, file: u32) -> Vec<NameRefDto> {
        self.cross
            .design()
            .name_refs_in_file(file)
            .into_iter()
            .map(|r| NameRefDto {
                line: r.line,
                col: r.col,
                len: r.len,
                cls: r.class.as_str().to_string(),
            })
            .collect()
    }

    pub fn signal_values(&mut self, signal_ref: u32) -> Vec<ValueChange> {
        match &mut self.wave {
            Some(wave) => wave.signal_values(signal_ref),
            None => Vec::new(),
        }
    }

    /// The trace's timescale (tick → physical time), for time-axis labelling.
    pub fn trace_timescale(&self) -> Option<TraceTimescale> {
        self.wave.as_ref()?.timescale()
    }

    // -- cross-probe --------------------------------------------------------

    pub fn probe_signal(
        &mut self,
        full_name: &str,
        context: Option<&str>,
    ) -> Option<ProbeResponse> {
        self.set_context(context);
        let r = self.cross.from_signal(full_name)?;
        Some(self.response(r))
    }

    pub fn probe_node(&mut self, path: &str, context: Option<&str>) -> Option<ProbeResponse> {
        self.set_context(context);
        let r = self.cross.from_node_path(path)?;
        Some(self.response(r))
    }

    pub fn probe_source(
        &mut self,
        file: u32,
        offset: usize,
        context: Option<&str>,
    ) -> Option<ProbeResponse> {
        self.set_context(context);
        let r = self.cross.from_source(file, offset)?;
        Some(self.response(r))
    }

    // -- helpers ------------------------------------------------------------

    fn set_context(&mut self, context: Option<&str>) {
        match context.and_then(|c| self.cross.design().nodes_at_path(c).first().copied()) {
            Some(id) => self.cross.set_context(id),
            None => self.cross.clear_context(),
        }
    }

    fn node_ref(&self, id: NodeId) -> NodeRef {
        let n = self.cross.design().node(id);
        NodeRef {
            id,
            path: n.map(|n| n.path.clone()).unwrap_or_default(),
            kind: n.map(|n| format!("{:?}", n.kind)).unwrap_or_default(),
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
        let r = *self
            .cross
            .design()
            .mapped_from_gen(rtl.file, rtl.offset as usize)?;
        let path = self
            .cross
            .design()
            .doc
            .files
            .iter()
            .find(|f| f.id == r.file)
            .map(|f| f.path.clone())
            .unwrap_or_default();
        Some(SourceLoc {
            file: r.file,
            path,
            line: r.start.line,
            end_line: r.end.line,
            col: r.start.col,
            offset: r.start.offset,
            end_offset: r.end.offset,
        })
    }

    fn source_loc(&self, sel: &Selection) -> Option<SourceLoc> {
        let st = self.cross.to_source(sel);
        let r = st.def.or(st.inst)?;
        let path = self
            .cross
            .design()
            .doc
            .files
            .iter()
            .find(|f| f.id == r.file)
            .map(|f| f.path.clone())
            .unwrap_or_default();
        Some(SourceLoc {
            file: r.file,
            path,
            line: r.start.line,
            end_line: r.end.line,
            col: r.start.col,
            offset: r.start.offset,
            end_offset: r.end.offset,
        })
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
        let type_ = design.node(node)?.type_.as_deref()?;
        design.enum_for_type(type_).map(|e| e.members.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        harness_command, harness_missing_message, pick_source_path, HarnessReport, HARNESS_BIN,
    };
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

    // The message is the only guidance a user gets on the isolated machine,
    // where the failure is expected rather than exceptional. Assert the facts
    // it must carry so the text cannot silently rot into a bare error string.
    // Tested as a pure function: CI cannot provide "a machine without pyslang".
    #[test]
    fn harness_missing_message_stays_actionable() {
        let m = harness_missing_message();
        assert!(m.contains(HARNESS_BIN), "names the binary");
        assert!(m.contains("PATH"), "says where it is looked up");
        assert!(m.contains("pyslang"), "names the real dependency");
        // Both ways forward, not just "install it" — option 2 is the only one
        // available on a locked-down machine (ADR 0009 tier 1).
        assert!(m.contains("elaborate/README.md"), "how to install");
        assert!(m.contains("hierarchy.json"), "the copy-a-model workflow");
        assert!(m.contains("Load model"), "names the UI action to use");
        assert!(
            m.contains("app/README.md"),
            "where the workflow is documented"
        );
        // Multi-line, which the status pane renders (.log-row is pre-wrap).
        assert!(m.lines().count() > 4);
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
}
