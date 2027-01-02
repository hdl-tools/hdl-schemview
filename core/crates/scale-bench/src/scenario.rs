//! One measured scenario per process, for the #22 / #155 scalability report.
//!
//! Criterion (`cargo bench`) stays the statistical source of truth for *latency*
//! at sizes it can afford to repeat. This module covers what criterion cannot:
//!
//! * **Peak RSS** — attributable only if the process does exactly one thing, so
//!   each invocation runs a single mode at a single basis and exits. This is the
//!   axis #22 turns on ("too large to materialize") and that of reading the archive in place (#237).
//! * **The 1M point** — one shot instead of ~100 criterion samples.
//! * **Opening the archive vs building the indices** — `access_checked` and
//!   `access_unchecked` price the first, and the validation in it (#155).
//! * **Scripted navigation** — sustained working set + per-op latency spread
//!   over many scopes, not one op on one scope (#24's "working-set RSS under a
//!   scripted navigation").
//!
//! ```text
//! scenario --basis <665|100K|1M|golden|real> --mode <mode> [--signals N]
//!          [--nav-scopes N] [--nav-iters N]
//! ```
//!
//! Modes: `prepare` (materialize the JSON + build the rkyv cache — run first),
//! `from_slice` (cold: parse + validate + archive + index), `cache_hit` (warm:
//! mmap + access + index), `access_checked`, `access_unchecked`, `nav`, `match`.
//!
//! The logic lives here rather than in `src/bin/scenario.rs` (#240) because a
//! `[[bin]]` target cannot be imported: on an isolated machine there is no
//! separate `scenario` binary to spawn, only the packaged app running its hidden
//! `--bench-scenario` arm. The bin is now a shim over [`main_with`], so the two
//! entry points cannot drift apart. [`run`] **returns** the JSON line instead of
//! printing it, which is what lets [`crate::collect`] treat a scenario as a
//! value; only [`main_with`] writes to stdout.

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Instant;

use crate::{derive_handles, mem, signals_from_design, RealHandles};
use svxprobe_matcher::{run_match, MatchOptions};
use svxprobe_model::{Design, Dir, NodeId, NodeKind};

const CONE_DEPTH: usize = 6;

/// Navigation defaults. Named constants rather than literals because
/// `docs/benchmarking.md` states a hand-run with other values is not comparable
/// to a collected one — the collector relies on these defaults instead of
/// passing them, so this is the single place the two agree.
pub const NAV_SCOPES: usize = 32;
pub const NAV_ITERS: usize = 3;
/// Default toggle count for the standalone `wave_load` scenario (#419).
pub const WAVE_TOGGLES: usize = 1_000_000;

// --- argument parsing -------------------------------------------------------

/// One scenario invocation's arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioArgs {
    pub basis: String,
    pub mode: String,
    pub signals: Option<usize>,
    pub toggles: Option<usize>,
    pub nav_scopes: usize,
    pub nav_iters: usize,
}

/// Parse a scenario command line (the iterator must exclude the program name).
///
/// Takes an iterator rather than reading `std::env::args()` so the app's
/// `--bench-scenario` arm can feed it a forwarded tail — the flags, the error
/// strings and the exit codes are then identical on both paths by construction.
pub fn parse_args(argv: impl IntoIterator<Item = String>) -> Result<ScenarioArgs, String> {
    let mut basis = None;
    let mut mode = None;
    let mut signals = None;
    let mut toggles = None;
    let mut nav_scopes = NAV_SCOPES;
    let mut nav_iters = NAV_ITERS;

    let mut it = argv.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--basis" => basis = Some(it.next().ok_or("--basis needs a value")?),
            "--mode" => mode = Some(it.next().ok_or("--mode needs a value")?),
            "--signals" => {
                signals = Some(
                    it.next()
                        .ok_or("--signals needs a value")?
                        .parse()
                        .map_err(|e| format!("--signals: {e}"))?,
                )
            }
            "--toggles" => {
                toggles = Some(
                    it.next()
                        .ok_or("--toggles needs a value")?
                        .parse()
                        .map_err(|e| format!("--toggles: {e}"))?,
                )
            }
            "--nav-scopes" => {
                nav_scopes = it
                    .next()
                    .ok_or("--nav-scopes needs a value")?
                    .parse()
                    .map_err(|e| format!("--nav-scopes: {e}"))?
            }
            "--nav-iters" => {
                nav_iters = it
                    .next()
                    .ok_or("--nav-iters needs a value")?
                    .parse()
                    .map_err(|e| format!("--nav-iters: {e}"))?
            }
            "-h" | "--help" => return Err("help requested".into()),
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    Ok(ScenarioArgs {
        basis: basis.ok_or("--basis is required")?,
        mode: mode.ok_or("--mode is required")?,
        signals,
        toggles,
        nav_scopes: nav_scopes.max(1),
        nav_iters: nav_iters.max(1),
    })
}

// --- result record ----------------------------------------------------------

/// A flat key/value record rendered as one JSON object. Flat on purpose: the
/// collector pastes these into a markdown table without walking a tree.
///
/// Hand-rolled rather than `serde_json` because the *rendering* is the contract:
/// `num` always emits 4 decimals and `int` a bare integer, and the collector's
/// number formatting keys off exactly that float-vs-integer split when it reads
/// the line back.
#[derive(Default)]
struct Record {
    fields: Vec<(String, String)>,
}

impl Record {
    fn str(&mut self, key: &str, value: &str) -> &mut Self {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        self.fields.push((key.into(), format!("\"{escaped}\"")));
        self
    }

    fn num(&mut self, key: &str, value: f64) -> &mut Self {
        // JSON has no NaN/Infinity: emit null rather than a document the
        // collector cannot parse.
        let rendered = if value.is_finite() {
            format!("{value:.4}")
        } else {
            "null".into()
        };
        self.fields.push((key.into(), rendered));
        self
    }

    fn int(&mut self, key: &str, value: u64) -> &mut Self {
        self.fields.push((key.into(), value.to_string()));
        self
    }

    fn opt_mb(&mut self, key: &str, bytes: Option<u64>) -> &mut Self {
        match bytes {
            Some(b) => self.num(key, mem::mb(b)),
            None => {
                self.fields.push((key.into(), "null".into()));
                self
            }
        }
    }

    fn render(&self) -> String {
        let body = self
            .fields
            .iter()
            .map(|(k, v)| format!("\"{k}\":{v}"))
            .collect::<Vec<_>>()
            .join(",");
        format!("{{{body}}}")
    }
}

/// Every record carries the run's identity plus its memory high-water mark, so a
/// row is self-describing even when pasted out of context.
fn finish(mut rec: Record, args: &ScenarioArgs, wall_s: f64) -> String {
    rec.num("wall_ms", wall_s * 1e3);
    rec.opt_mb("peak_rss_mb", mem::peak_rss_bytes());
    rec.opt_mb("end_rss_mb", mem::current_rss_bytes());
    rec.opt_mb("end_own_mb", mem::own_bytes());
    rec.str("basis", &args.basis);
    rec.str("mode", &args.mode);
    rec.render()
}

// --- basis materialization --------------------------------------------------

/// Per-basis scratch dir. The model JSON is **copied** here rather than read in
/// place, because `from_path` writes `.schemview_data/` beside the model — a
/// committed fixture (or the user's own design dir) must not grow a cache dir as
/// a side effect of benchmarking.
pub fn workdir(basis: &str) -> PathBuf {
    std::env::temp_dir()
        .join("scale_bench_scenarios")
        .join(basis)
}

fn model_path(basis: &str) -> PathBuf {
    workdir(basis).join("hierarchy.json")
}

#[cfg(feature = "synth")]
fn synth_config(basis: &str) -> Option<crate::SynthConfig> {
    match basis {
        "665" => Some(crate::SynthConfig::baseline()),
        "100K" => Some(crate::SynthConfig::mid()),
        "1M" => Some(crate::SynthConfig::large()),
        _ => None,
    }
}

/// Whether a basis is one of the generated synthetic sizes.
///
/// This decides the direction the **legacy** `cone` is walked in `nav`. The
/// generator wires each flop as a *load* of `clk` (the flop receives the clock,
/// so the edge's `dir` — which is relative to `e.port`, the flop — is `In`), and
/// the legacy filter is side-blind, so it needs `Dir::In` to traverse that star.
/// A golden or real model encodes directions normally and keeps `Dir::Out`.
///
/// Both walk the same edge set at the same cost as before the fixture was
/// corrected, so the ADR 0003 fan-out baseline is preserved on every basis.
/// `cone_with`'s corrected filter needs no such split — `Dir::Out` is the true
/// fan-out on both.
///
/// Without the `synth` feature no synthetic basis can be materialized at all
/// (`source_bytes` rejects it), so `false` is the right answer there.
#[cfg(feature = "synth")]
fn is_synthetic_basis(basis: &str) -> bool {
    synth_config(basis).is_some()
}

#[cfg(not(feature = "synth"))]
fn is_synthetic_basis(_basis: &str) -> bool {
    false
}

/// Produce the model JSON bytes for a basis: generated for a synthetic size,
/// embedded for `golden`, read from disk for `real`.
///
/// `Cow` so the embedded golden (2.1 MB) is passed by reference — it already
/// sits in the binary's read-only data, and copying it would add to the
/// measurement's own footprint for no reason.
fn source_bytes(basis: &str) -> Result<Cow<'static, [u8]>, String> {
    #[cfg(feature = "synth")]
    if basis == "realistic" {
        let cfg = crate::realistic::RealisticConfig::default_scale();
        eprintln!("generating synthetic basis realistic (--gate-level --name-refs profile)");
        return Ok(Cow::Owned(crate::to_json(
            &crate::realistic::generate_realistic(&cfg).doc,
        )));
    }
    #[cfg(feature = "synth")]
    if let Some(cfg) = synth_config(basis) {
        eprintln!(
            "generating synthetic basis {basis} (~{} nodes)",
            cfg.node_count
        );
        return Ok(Cow::Owned(crate::to_json(&crate::generate(&cfg).doc)));
    }
    match basis {
        "golden" => crate::golden::golden_bytes().ok_or_else(|| {
            "basis 'golden' needs the `golden` cargo feature (the fixture is embedded at \
             compile time)"
                .to_string()
        }),
        "real" => {
            let src = std::env::var_os("SCALE_BENCH_MODEL")
                .map(PathBuf::from)
                .ok_or("basis 'real' needs SCALE_BENCH_MODEL=<elaborated hierarchy.json>")?;
            std::fs::read(&src)
                .map(Cow::Owned)
                .map_err(|e| format!("reading {}: {e}", src.display()))
        }
        other => Err(format!("unknown basis '{other}'")),
    }
}

/// `prepare`: materialize the JSON and build the rkyv cache, timing the cache
/// build — the Phase-A analogue of #24's "DB build / ingest time" axis, and the
/// cost any Phase-B store would have to beat.
fn run_prepare(args: &ScenarioArgs) -> Result<String, String> {
    let dir = workdir(&args.basis);
    let model = model_path(&args.basis);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // Drop a stale cache first: `build_cache` would rewrite it anyway, but a
    // leftover archive from an older RKYV_FORMAT_VERSION makes the timing lie.
    let _ = std::fs::remove_dir_all(dir.join(".schemview_data"));

    let bytes = source_bytes(&args.basis)?;
    std::fs::write(&model, &bytes).map_err(|e| format!("writing {}: {e}", model.display()))?;
    // Release the JSON before `build_cache` re-reads it: at 1M this buffer is
    // ~600 MB, and holding it across the cache build would stack two copies of
    // the model in RAM for no reason.
    let json_mb = bytes.len() as f64 / 1e6;
    drop(bytes);

    let t = Instant::now();
    let cache = svxprobe_ingest::build_cache(&model).map_err(|e| format!("build_cache: {e:#}"))?;
    let wall = t.elapsed().as_secs_f64();

    // Counts off the archive rather than a second full parse — same numbers, no
    // extra `Document`.
    let (nodes, edges) = svxprobe_ingest::access_cache_checked(&model)
        .ok_or("cache built but not readable back — version or staleness mismatch")?;
    let cache_bytes = std::fs::metadata(&cache).map(|m| m.len()).unwrap_or(0);

    let mut rec = Record::default();
    rec.int("nodes", nodes as u64)
        .int("edges", edges as u64)
        .num("json_mb", json_mb)
        .num("cache_mb", cache_bytes as f64 / 1e6)
        .str("model", &model.display().to_string());
    Ok(finish(rec, args, wall))
}

/// The model JSON a measured mode operates on and its size; `prepare` must have run.
/// Reading it here would add it to the memory of a mode that never does.
fn prepared(basis: &str) -> Result<(PathBuf, f64), String> {
    let model = model_path(basis);
    let len = std::fs::metadata(&model).map(|m| m.len()).map_err(|e| {
        format!(
            "reading {} ({e}) — run `--basis {basis} --mode prepare` first",
            model.display()
        )
    })?;
    Ok((model, len as f64 / 1e6))
}

// --- measured modes ---------------------------------------------------------

/// Cold path: JSON parse + referential-integrity validation + index build, as for a design
/// just elaborated. The JSON is freed once parsed.
fn run_from_slice(args: &ScenarioArgs) -> Result<String, String> {
    let (model, json_mb) = prepared(&args.basis)?;
    let bytes = std::fs::read(model).map_err(|e| format!("reading the model: {e}"))?;
    let t = Instant::now();
    let design = svxprobe_ingest::from_vec(bytes).map_err(|e| format!("from_vec: {e:#}"))?;
    let wall = t.elapsed().as_secs_f64();

    let mut rec = Record::default();
    rec.int("nodes", design.nodes().len() as u64)
        .int("edges", design.edges().len() as u64)
        .num("json_mb", json_mb);
    let line = finish(rec, args, wall);
    // Keep the design alive across the RSS read above; dropping it earlier would
    // still show the peak (it is monotonic) but not the end-of-run resident set.
    drop(design);
    Ok(line)
}

/// Warm path (#21): mmap + validating access + index build.
fn run_cache_hit(args: &ScenarioArgs) -> Result<String, String> {
    let (model, json_mb) = prepared(&args.basis)?;
    // A miss here would silently measure the JSON path instead; refuse rather
    // than report a mislabelled number.
    if svxprobe_ingest::access_cache_checked(&model).is_none() {
        return Err(format!(
            "no fresh rkyv cache beside {} — run `--mode prepare` first",
            model.display()
        ));
    }
    let t = Instant::now();
    let design = svxprobe_ingest::from_path(&model).map_err(|e| format!("from_path: {e:#}"))?;
    let wall = t.elapsed().as_secs_f64();

    let mut rec = Record::default();
    rec.int("nodes", design.nodes().len() as u64)
        .int("edges", design.edges().len() as u64)
        .num("json_mb", json_mb);
    let line = finish(rec, args, wall);
    drop(design);
    Ok(line)
}

/// #155 probe: mmap + bytecheck validation + header check, no indices.
fn run_access(args: &ScenarioArgs, checked: bool) -> Result<String, String> {
    let (model, _) = prepared(&args.basis)?;
    let t = Instant::now();
    let counts = if checked {
        svxprobe_ingest::access_cache_checked(&model)
    } else {
        // SAFETY: `prepare` wrote this archive with the running build moments
        // ago, in a scratch dir this process owns, and nothing else touches it.
        unsafe { svxprobe_ingest::access_cache_unchecked(&model) }
    };
    let wall = t.elapsed().as_secs_f64();
    let (nodes, edges) = counts.ok_or_else(|| {
        format!(
            "no fresh rkyv cache beside {} — run `--mode prepare` first",
            model.display()
        )
    })?;

    let mut rec = Record::default();
    rec.int("nodes", nodes as u64).int("edges", edges as u64);
    Ok(finish(rec, args, wall))
}

/// Instance nodes spread evenly across the hierarchy — a stand-in for a user
/// clicking through the tree, rather than hammering one hot scope.
fn nav_targets(design: &Design, count: usize) -> Vec<(String, NodeId)> {
    let instances: Vec<(String, NodeId)> = design
        .nodes()
        .filter(|n| n.kind() == NodeKind::Instance)
        .map(|n| (n.path().to_string(), n.id()))
        .collect();
    if instances.is_empty() {
        return Vec::new();
    }
    let stride = (instances.len() / count).max(1);
    instances.into_iter().step_by(stride).take(count).collect()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx]
}

fn summarize(rec: &mut Record, name: &str, mut samples: Vec<f64>) {
    if samples.is_empty() {
        rec.num(&format!("{name}_mean_us"), f64::NAN);
        return;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mean = samples.iter().sum::<f64>() / samples.len() as f64;
    let max = *samples.last().unwrap_or(&f64::NAN);
    rec.num(&format!("{name}_mean_us"), mean)
        .num(&format!("{name}_p50_us"), percentile(&samples, 0.50))
        .num(&format!("{name}_p95_us"), percentile(&samples, 0.95))
        .num(&format!("{name}_max_us"), max);
}

/// Scripted navigation: load once, then walk many scopes the way the GUI would
/// (tree click → schematic → drill → source probe), plus one high-fan-out cone.
/// Reports the latency spread *and* the sustained working set — the pair #22
/// needs, since a fast query that only works because everything is resident is
/// exactly what Phase B would change.
fn run_nav(args: &ScenarioArgs) -> Result<String, String> {
    let (model, _) = prepared(&args.basis)?;
    let t_load = Instant::now();
    let design = svxprobe_ingest::from_path(&model).map_err(|e| format!("from_path: {e:#}"))?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1e3;
    let rss_after_load = mem::current_rss_bytes();
    let own_after_load = mem::own_bytes();

    let targets = nav_targets(&design, args.nav_scopes);
    if targets.is_empty() {
        return Err("no Instance nodes to navigate".into());
    }
    let handles: RealHandles = derive_handles(&design);

    let mut scope_us = Vec::new();
    let mut expand_us = Vec::new();
    let mut path_us = Vec::new();
    let mut src_us = Vec::new();

    let t = Instant::now();
    for _ in 0..args.nav_iters {
        for (path, id) in &targets {
            let t0 = Instant::now();
            std::hint::black_box(svxprobe_schematic::scope_graph(&design, path));
            scope_us.push(t0.elapsed().as_secs_f64() * 1e6);

            let t0 = Instant::now();
            std::hint::black_box(svxprobe_schematic::expand(&design, *id));
            expand_us.push(t0.elapsed().as_secs_f64() * 1e6);

            let t0 = Instant::now();
            std::hint::black_box(design.nodes_at_path(path));
            path_us.push(t0.elapsed().as_secs_f64() * 1e6);

            let (file, off) = handles.probe_source;
            let t0 = Instant::now();
            std::hint::black_box(design.nodes_at_source(file, off));
            src_us.push(t0.elapsed().as_secs_f64() * 1e6);
        }
    }
    // See `is_synthetic_basis`: the legacy filter is side-blind, so the synthetic
    // clock star is traversed from `Dir::In` and a real/golden model from
    // `Dir::Out`. Either way this is the uncapped baseline ADR 0003's fan-out
    // finding is measured against, walking the same edges at the same cost.
    let legacy_dir = if is_synthetic_basis(&args.basis) {
        Dir::In
    } else {
        Dir::Out
    };
    let t_cone = Instant::now();
    let cone = svxprobe_schematic::cone(&design, handles.hot_net, legacy_dir, CONE_DEPTH);
    let cone_ms = t_cone.elapsed().as_secs_f64() * 1e3;
    // The capped rebuild (#244) on the same seed, so the fan-out cliff and the
    // level-of-detail answer to it sit in one row. `cone` above stays the
    // uncapped baseline ADR 0003's 190.8 ms finding is measured against.
    let t_cw = Instant::now();
    let cone_w = svxprobe_schematic::cone_with(
        &design,
        handles.hot_net,
        Dir::Out,
        svxprobe_schematic::ConeLimits::depth(CONE_DEPTH),
        svxprobe_schematic::Projection::ProcessLevel,
    );
    let cone_with_ms = t_cw.elapsed().as_secs_f64() * 1e3;
    let wall = t.elapsed().as_secs_f64();

    let mut rec = Record::default();
    rec.int("nodes", design.nodes().len() as u64)
        .int("edges", design.edges().len() as u64)
        .num("load_ms", load_ms)
        .opt_mb("rss_after_load_mb", rss_after_load)
        .opt_mb("own_after_load_mb", own_after_load)
        .int("nav_scopes", targets.len() as u64)
        .int("nav_iters", args.nav_iters as u64)
        .num("cone_ms", cone_ms)
        .int("cone_nodes", cone.nodes.len() as u64)
        .num("cone_with_ms", cone_with_ms)
        .int("cone_with_nodes", cone_w.nodes.len() as u64)
        .int("cone_with_truncated", u64::from(cone_w.truncated))
        .int("hot_fanout", handles.hot_fanout as u64);
    summarize(&mut rec, "scope_graph", scope_us);
    summarize(&mut rec, "expand", expand_us);
    summarize(&mut rec, "nodes_at_path", path_us);
    summarize(&mut rec, "nodes_at_source", src_us);
    let line = finish(rec, args, wall);
    drop(design);
    Ok(line)
}

/// Matcher wall-time + peak RSS vs **trace signal count** (#24's axis). Signals
/// are synthesized from the design's own paths, so the hit rate is ~100% and the
/// number reflects the join, not a miss-handling path.
fn run_match_mode(args: &ScenarioArgs) -> Result<String, String> {
    let (model, _) = prepared(&args.basis)?;
    let mut design = svxprobe_ingest::from_path(&model).map_err(|e| format!("from_path: {e:#}"))?;
    let want = args.signals.unwrap_or(20_000);
    let signals = signals_from_design(&design, want);
    let opts = MatchOptions {
        excluded_scopes: vec![],
        anchor: Some(vec![design.top().to_string()]),
    };

    let t = Instant::now();
    let report = run_match(&mut design, &signals, &opts);
    let wall = t.elapsed().as_secs_f64();

    let matched = report.matched_direct + report.matched_alias;
    let hit_rate = if report.denominator == 0 {
        f64::NAN
    } else {
        100.0 * matched as f64 / report.denominator as f64
    };
    let mut rec = Record::default();
    rec.int("nodes", design.nodes().len() as u64)
        .int("signals_requested", want as u64)
        .int("signals", signals.len() as u64)
        .int("matched", matched as u64)
        .int("unmatched", report.unmatched as u64)
        .num("hit_rate_pct", hit_rate);
    Ok(finish(rec, args, wall))
}

/// Whether a node kind is a `--gate-level` primitive (ADR 0005).
fn is_gate_kind(k: NodeKind) -> bool {
    matches!(
        k,
        NodeKind::And
            | NodeKind::Or
            | NodeKind::Xor
            | NodeKind::Xnor
            | NodeKind::Nand
            | NodeKind::Nor
            | NodeKind::Not
            | NodeKind::Buf
            | NodeKind::Add
            | NodeKind::Sub
            | NodeKind::Mul
            | NodeKind::Cmp
            | NodeKind::Shift
            | NodeKind::Mux
            | NodeKind::Const
            | NodeKind::Concat
    )
}

/// Dense-scope extraction benchmark (#419): measures `scope_graph_with` on the
/// densest structural scope (most child instances) and the densest gate-level
/// leaf (most descendant gate primitives / logic blocks), plus `cone_with`
/// under `Projection::GateLevel` and JSON serialization size (IPC cost).
fn run_scope_dense(args: &ScenarioArgs) -> Result<String, String> {
    let (model, _) = prepared(&args.basis)?;
    let design = svxprobe_ingest::from_path(&model).map_err(|e| format!("from_path: {e:#}"))?;

    // Pick densest structural scope (most direct child instances) and densest
    // gate/logic scope (most gate primitives under its child Comb/Assign/Latch
    // blocks, falling back to most logic blocks).
    let mut best_struct: Option<(usize, String, NodeId)> = None;
    let mut best_leaf: Option<((usize, usize), String, NodeId)> = None;

    for n in design.nodes() {
        if n.kind() != NodeKind::Instance {
            continue;
        }
        let mut child_insts = 0usize;
        let mut logic_blocks = 0usize;
        let mut gate_count = 0usize;
        for cid in n.children().iter() {
            if let Some(c) = design.node(cid) {
                match c.kind() {
                    NodeKind::Instance => child_insts += 1,
                    NodeKind::Comb | NodeKind::Assign | NodeKind::Latch => {
                        logic_blocks += 1;
                        for gcid in c.children().iter() {
                            if design.node(gcid).is_some_and(|g| is_gate_kind(g.kind())) {
                                gate_count += 1;
                            }
                        }
                    }
                    NodeKind::Ff | NodeKind::Memory => logic_blocks += 1,
                    _ => {}
                }
            }
        }
        let is_better_struct = best_struct
            .as_ref()
            .is_none_or(|(cnt, _, _)| child_insts > *cnt);
        if is_better_struct {
            best_struct = Some((child_insts, n.path().to_string(), n.id()));
        }
        let leaf_score = (gate_count, logic_blocks);
        let is_better_leaf = best_leaf.as_ref().is_none_or(|(sc, _, _)| leaf_score > *sc);
        if is_better_leaf {
            best_leaf = Some((leaf_score, n.path().to_string(), n.id()));
        }
    }

    let struct_scope = best_struct
        .map(|(_, p, _)| p)
        .unwrap_or_else(|| design.top().to_string());
    let (leaf_scope, leaf_id) = best_leaf
        .map(|(_, p, id)| (p, id))
        .unwrap_or_else(|| (struct_scope.clone(), 0));

    let t_total = Instant::now();

    let t0 = Instant::now();
    let g_struct = svxprobe_schematic::scope_graph_with(
        &design,
        &struct_scope,
        svxprobe_schematic::Projection::ProcessLevel,
    )
    .ok_or_else(|| format!("dense structural scope '{struct_scope}' returned None"))?;
    let struct_ms = t0.elapsed().as_secs_f64() * 1e3;
    let struct_json_kb = serde_json::to_vec(&g_struct)
        .map(|v| v.len() as f64 / 1e3)
        .unwrap_or(0.0);

    let t0 = Instant::now();
    let g_proc = svxprobe_schematic::scope_graph_with(
        &design,
        &leaf_scope,
        svxprobe_schematic::Projection::ProcessLevel,
    )
    .ok_or_else(|| format!("dense leaf scope '{leaf_scope}' returned None"))?;
    let leaf_proc_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let g_gate = svxprobe_schematic::scope_graph_with(
        &design,
        &leaf_scope,
        svxprobe_schematic::Projection::GateLevel,
    )
    .ok_or_else(|| format!("dense gate scope '{leaf_scope}' returned None"))?;
    let leaf_gate_ms = t0.elapsed().as_secs_f64() * 1e3;
    let leaf_gate_json_kb = serde_json::to_vec(&g_gate)
        .map(|v| v.len() as f64 / 1e3)
        .unwrap_or(0.0);

    // Pick the highest-degree signal inside the dense leaf for a GateLevel trace.
    let seed = design
        .node(leaf_id)
        .and_then(|n| {
            n.children()
                .iter()
                .filter(|&cid| {
                    design.node(cid).is_some_and(|c| {
                        matches!(c.kind(), NodeKind::Net | NodeKind::Var | NodeKind::Port)
                    })
                })
                .max_by_key(|&cid| design.edge_indices_of(cid).len())
        })
        .unwrap_or_else(|| derive_handles(&design).hot_net);

    let t0 = Instant::now();
    let g_struct_lod = svxprobe_schematic::scope_graph_lod(
        &design,
        &struct_scope,
        svxprobe_schematic::Projection::ProcessLevel,
        &svxprobe_schematic::ScopeLod::default(),
    )
    .ok_or_else(|| format!("dense structural scope '{struct_scope}' LoD returned None"))?;
    let struct_lod_ms = t0.elapsed().as_secs_f64() * 1e3;
    let struct_lod_json_kb = serde_json::to_vec(&g_struct_lod)
        .map(|v| v.len() as f64 / 1e3)
        .unwrap_or(0.0);

    // Also measure generate-array folding when a `u_tiles` / GenBlock-heavy scope exists.
    let tiles_scope = design
        .nodes()
        .find(|n| n.kind() == NodeKind::Instance && n.name() == "u_tiles")
        .map(|n| n.path().to_string());
    let (tiles_raw_nodes, tiles_raw_edges, tiles_lod_nodes, tiles_lod_edges) =
        if let Some(ref tp) = tiles_scope {
            let raw = svxprobe_schematic::scope_graph_with(
                &design,
                tp,
                svxprobe_schematic::Projection::ProcessLevel,
            );
            let lod = svxprobe_schematic::scope_graph_lod(
                &design,
                tp,
                svxprobe_schematic::Projection::ProcessLevel,
                &svxprobe_schematic::ScopeLod::default(),
            );
            (
                raw.as_ref().map_or(0, |g| g.nodes.len()),
                raw.as_ref().map_or(0, |g| g.edges.len()),
                lod.as_ref().map_or(0, |g| g.nodes.len()),
                lod.as_ref().map_or(0, |g| g.edges.len()),
            )
        } else {
            (0, 0, 0, 0)
        };

    let t0 = Instant::now();
    let g_gate_lod = svxprobe_schematic::scope_graph_lod(
        &design,
        &leaf_scope,
        svxprobe_schematic::Projection::GateLevel,
        &svxprobe_schematic::ScopeLod::default(),
    )
    .ok_or_else(|| format!("dense gate scope '{leaf_scope}' LoD returned None"))?;
    let leaf_gate_lod_ms = t0.elapsed().as_secs_f64() * 1e3;
    let leaf_gate_lod_json_kb = serde_json::to_vec(&g_gate_lod)
        .map(|v| v.len() as f64 / 1e3)
        .unwrap_or(0.0);

    let t0 = Instant::now();
    let gate_trace = svxprobe_schematic::cone_with(
        &design,
        seed,
        Dir::Out,
        svxprobe_schematic::ConeLimits::default(),
        svxprobe_schematic::Projection::GateLevel,
    );
    let gate_trace_ms = t0.elapsed().as_secs_f64() * 1e3;
    let wall = t_total.elapsed().as_secs_f64();

    let mut rec = Record::default();
    rec.str("struct_scope", &struct_scope)
        .num("struct_ms", struct_ms)
        .int("struct_nodes", g_struct.nodes.len() as u64)
        .int("struct_edges", g_struct.edges.len() as u64)
        .num("struct_json_kb", struct_json_kb)
        .num("struct_lod_ms", struct_lod_ms)
        .int("struct_lod_nodes", g_struct_lod.nodes.len() as u64)
        .int("struct_lod_edges", g_struct_lod.edges.len() as u64)
        .num("struct_lod_json_kb", struct_lod_json_kb)
        .int("tiles_raw_nodes", tiles_raw_nodes as u64)
        .int("tiles_raw_edges", tiles_raw_edges as u64)
        .int("tiles_lod_nodes", tiles_lod_nodes as u64)
        .int("tiles_lod_edges", tiles_lod_edges as u64)
        .str("leaf_scope", &leaf_scope)
        .num("leaf_proc_ms", leaf_proc_ms)
        .int("leaf_proc_nodes", g_proc.nodes.len() as u64)
        .num("leaf_gate_ms", leaf_gate_ms)
        .int("leaf_gate_nodes", g_gate.nodes.len() as u64)
        .int("leaf_gate_edges", g_gate.edges.len() as u64)
        .num("leaf_gate_json_kb", leaf_gate_json_kb)
        .num("leaf_gate_lod_ms", leaf_gate_lod_ms)
        .int("leaf_gate_lod_nodes", g_gate_lod.nodes.len() as u64)
        .int("leaf_gate_lod_edges", g_gate_lod.edges.len() as u64)
        .num("leaf_gate_lod_json_kb", leaf_gate_lod_json_kb)
        .num("gate_trace_ms", gate_trace_ms)
        .int("gate_trace_nodes", gate_trace.nodes.len() as u64)
        .int("gate_trace_truncated", u64::from(gate_trace.truncated));
    let line = finish(rec, args, wall);
    drop(design);
    Ok(line)
}

/// Source-open & reused-module cross-probe benchmark (#419): measures
/// `Design::name_refs_in_file` (currently a full-design linear scan) and
/// `CrossProbe::from_source` on the most-reused `(file, offset)` span.
fn run_source_open(args: &ScenarioArgs) -> Result<String, String> {
    let (model, _) = prepared(&args.basis)?;
    let design = svxprobe_ingest::from_path(&model).map_err(|e| format!("from_path: {e:#}"))?;

    // Count total name_refs across all files (outside timed section).
    let mut total_name_refs = 0usize;
    let mut busiest_nr_file = 0u32;
    let mut busiest_nr_count = 0usize;
    for f in design.files() {
        let cnt = design.name_refs_in_file(f.id).count();
        total_name_refs += cnt;
        if cnt > busiest_nr_count {
            busiest_nr_count = cnt;
            busiest_nr_file = f.id;
        }
    }

    // Find the `(file, start, end)` def_range with highest reuse multiplicity
    // (preferring Comb/Assign/Ff blocks on ties so a NameRef inside it triggers
    // usage-level resolution via `resolve_name_ref`).
    let mut span_counts: std::collections::HashMap<(u32, u32, u32), (usize, bool)> =
        std::collections::HashMap::new();
    for n in design.nodes() {
        if let Some(r) = n.def_range() {
            let is_block = matches!(n.kind(), NodeKind::Comb | NodeKind::Assign | NodeKind::Ff);
            let entry = span_counts
                .entry((r.file, r.start.offset, r.end.offset))
                .or_insert((0, false));
            entry.0 += 1;
            entry.1 |= is_block;
        }
    }
    let best_span = span_counts
        .into_iter()
        .max_by_key(|(_, (cnt, is_block))| (*cnt, *is_block));

    let (target_file, probe_off) = match best_span {
        Some(((file, lo, hi), (cnt, _))) if cnt > 1 => {
            // If a NameRef sits inside this reused range, click on it to
            // exercise usage-level `resolve_name_ref` across all copies.
            let nr_off = design
                .name_refs_in_file(file)
                .find(|nr| nr.offset >= lo && nr.offset < hi)
                .map(|nr| nr.offset as usize + 1);
            (file, nr_off.unwrap_or(lo as usize + 1))
        }
        _ => {
            let handles = derive_handles(&design);
            let file = if busiest_nr_count > 0 {
                busiest_nr_file
            } else {
                handles.probe_source.0
            };
            let off = design
                .name_refs_in_file(file)
                .next()
                .map(|nr| nr.offset as usize + 1)
                .unwrap_or(handles.probe_source.1);
            (file, off)
        }
    };

    let t_total = Instant::now();

    let t_nr = Instant::now();
    let file_refs: Vec<_> = design.name_refs_in_file(target_file).collect();
    let name_refs_ms = t_nr.elapsed().as_secs_f64() * 1e3;
    let file_name_refs = file_refs.len();
    std::hint::black_box(&file_refs);
    drop(file_refs);

    let t_src = Instant::now();
    let hits = design.nodes_at_source(target_file, probe_off);
    let nodes_at_source_us = t_src.elapsed().as_secs_f64() * 1e6;
    let src_hits = hits.len();

    let cross = svxprobe_xprobe::CrossProbe::without_trace(design);
    let t_probe = Instant::now();
    let res = cross.from_source(target_file, probe_off);
    let probe_source_ms = t_probe.elapsed().as_secs_f64() * 1e3;
    let probe_alternatives = res.as_ref().map(|r| r.alternatives.len()).unwrap_or(0);
    let wall = t_total.elapsed().as_secs_f64();

    let mut rec = Record::default();
    rec.int("file", target_file as u64)
        .int("total_name_refs", total_name_refs as u64)
        .int("file_name_refs", file_name_refs as u64)
        .num("name_refs_ms", name_refs_ms)
        .num("nodes_at_source_us", nodes_at_source_us)
        .int("src_hits", src_hits as u64)
        .num("probe_source_ms", probe_source_ms)
        .int("probe_alternatives", probe_alternatives as u64);
    let line = finish(rec, args, wall);
    drop(cross);
    Ok(line)
}

/// High-toggle waveform `signal_values` + JSON IPC benchmark (#419).
///
/// Opens either `SCALE_BENCH_TRACE` or a deterministically generated synthetic
/// VCD with `--toggles N` (default 1M) clock toggles and `N/5` 32-bit bus
/// toggles, then prices `LoadedWave::open`, `signal_values`, JSON serialization,
/// and per-process peak RSS.
fn run_wave_load(args: &ScenarioArgs) -> Result<String, String> {
    let trace_path = if let Some(p) = std::env::var_os("SCALE_BENCH_TRACE") {
        PathBuf::from(p)
    } else {
        #[cfg(feature = "synth")]
        {
            let toggles = args.toggles.unwrap_or(WAVE_TOGGLES);
            let dir = workdir(&format!("wave_synth_{toggles}"));
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("creating {}: {e}", dir.display()))?;
            let p = dir.join("trace.vcd");
            if !p.is_file() {
                eprintln!("generating synthetic VCD ({toggles} clk toggles)");
                crate::synth_vcd::write_synth_vcd(&p, toggles)?;
            }
            p
        }
        #[cfg(not(feature = "synth"))]
        {
            return Err(
                "wave_load without the `synth` feature needs SCALE_BENCH_TRACE=<path>".into(),
            );
        }
    };

    let trace_mb = std::fs::metadata(&trace_path)
        .map(|m| m.len() as f64 / 1e6)
        .map_err(|e| format!("stat {}: {e}", trace_path.display()))?;
    let path_str = trace_path.to_str().ok_or("trace path is not valid UTF-8")?;

    let t_total = Instant::now();
    let t_open = Instant::now();
    let mut wave = svxprobe_wave::LoadedWave::open(path_str)
        .map_err(|e| format!("LoadedWave::open: {e:#}"))?;
    let open_ms = t_open.elapsed().as_secs_f64() * 1e3;

    let sigs = wave.signals();
    let clk_ref = sigs
        .iter()
        .find(|s| s.full_name.ends_with(".clk"))
        .or_else(|| sigs.first())
        .map(|s| s.signal_ref)
        .ok_or("trace contains no signals")?;
    let bus_ref = sigs
        .iter()
        .find(|s| s.full_name.ends_with(".data_bus"))
        .or_else(|| sigs.get(1))
        .unwrap_or(&sigs[0])
        .signal_ref;

    let t_cv = Instant::now();
    let clk_vals = wave
        .signal_values(clk_ref)
        .map_err(|e| format!("signal_values(clk): {e:#}"))?;
    let clk_values_ms = t_cv.elapsed().as_secs_f64() * 1e3;
    let clk_changes = clk_vals.times.len();

    let t_cj = Instant::now();
    let clk_json =
        serde_json::to_vec(&clk_vals).map_err(|e| format!("serialize clk signal_values: {e}"))?;
    let clk_json_ms = t_cj.elapsed().as_secs_f64() * 1e3;
    let clk_json_mb = clk_json.len() as f64 / 1e6;
    drop(clk_json);
    drop(clk_vals);

    let t_bv = Instant::now();
    let bus_vals = wave
        .signal_values(bus_ref)
        .map_err(|e| format!("signal_values(bus): {e:#}"))?;
    let bus_values_ms = t_bv.elapsed().as_secs_f64() * 1e3;
    let bus_changes = bus_vals.times.len();

    let t_bj = Instant::now();
    let bus_json =
        serde_json::to_vec(&bus_vals).map_err(|e| format!("serialize bus signal_values: {e}"))?;
    let bus_json_ms = t_bj.elapsed().as_secs_f64() * 1e3;
    let bus_json_mb = bus_json.len() as f64 / 1e6;
    drop(bus_json);
    drop(bus_vals);

    let max_t = wave.max_time();
    let t_cw = Instant::now();
    let clk_win = wave
        .signal_window(clk_ref, 0, max_t, 1200, None)
        .map_err(|e| format!("signal_window(clk): {e:#}"))?;
    let clk_win_bytes = clk_win.to_bytes();
    let clk_window_ms = t_cw.elapsed().as_secs_f64() * 1e3;
    let clk_window_kb = clk_win_bytes.len() as f64 / 1e3;
    let clk_window_segs = clk_win.segments.len();
    drop(clk_win_bytes);
    drop(clk_win);

    let t_bw = Instant::now();
    let bus_win = wave
        .signal_window(bus_ref, 0, max_t, 1200, None)
        .map_err(|e| format!("signal_window(bus): {e:#}"))?;
    let bus_win_bytes = bus_win.to_bytes();
    let bus_window_ms = t_bw.elapsed().as_secs_f64() * 1e3;
    let bus_window_kb = bus_win_bytes.len() as f64 / 1e3;
    let bus_window_segs = bus_win.segments.len();
    drop(bus_win_bytes);
    drop(bus_win);

    let t_sw = Instant::now();
    let slice_win = wave
        .signal_window(
            bus_ref,
            0,
            max_t,
            1200,
            Some(svxprobe_wave::BitSlice { hi: 7, lo: 0 }),
        )
        .map_err(|e| format!("signal_window(bus[7:0]): {e:#}"))?;
    let slice_win_bytes = slice_win.to_bytes();
    let slice_window_ms = t_sw.elapsed().as_secs_f64() * 1e3;
    drop(slice_win_bytes);
    drop(slice_win);

    let wall = t_total.elapsed().as_secs_f64();

    let mut rec = Record::default();
    rec.num("trace_mb", trace_mb)
        .num("open_ms", open_ms)
        .int("clk_changes", clk_changes as u64)
        .num("clk_values_ms", clk_values_ms)
        .num("clk_json_ms", clk_json_ms)
        .num("clk_json_mb", clk_json_mb)
        .num("clk_window_ms", clk_window_ms)
        .num("clk_window_kb", clk_window_kb)
        .int("clk_window_segs", clk_window_segs as u64)
        .int("bus_changes", bus_changes as u64)
        .num("bus_values_ms", bus_values_ms)
        .num("bus_json_ms", bus_json_ms)
        .num("bus_json_mb", bus_json_mb)
        .num("bus_window_ms", bus_window_ms)
        .num("bus_window_kb", bus_window_kb)
        .int("bus_window_segs", bus_window_segs as u64)
        .num("slice_window_ms", slice_window_ms);
    let line = finish(rec, args, wall);
    drop(wave);
    Ok(line)
}

// --- entry points -----------------------------------------------------------

/// Usage text — the canonical scenario argument contract.
pub const USAGE: &str = "usage: scenario --basis <665|100K|realistic|1M|golden|real|wave> \
--mode <prepare|from_slice|cache_hit|access_checked|access_unchecked|nav|match|scope_dense|source_open|wave_load> \
[--signals N] [--toggles N] [--nav-scopes N] [--nav-iters N]";

/// The load/memory modes, in the order a basis runs them. `prepare` is first
/// because every later mode reads what it materialized.
pub const LOAD_MODES: [&str; 5] = [
    "prepare",
    "from_slice",
    "cache_hit",
    "access_checked",
    "access_unchecked",
];

/// Run one scenario and **return** its JSON line rather than printing it, so a
/// caller can collect scenarios as values. Progress still goes to stderr.
pub fn run(args: &ScenarioArgs) -> Result<String, String> {
    match args.mode.as_str() {
        "prepare" => run_prepare(args),
        "from_slice" => run_from_slice(args),
        "cache_hit" => run_cache_hit(args),
        "access_checked" => run_access(args, true),
        "access_unchecked" => run_access(args, false),
        "nav" => run_nav(args),
        "match" => run_match_mode(args),
        "scope_dense" => run_scope_dense(args),
        "source_open" => run_source_open(args),
        "wave_load" => run_wave_load(args),
        other => Err(format!("unknown mode '{other}'\n{USAGE}")),
    }
}

/// The scenario CLI contract, verbatim: one JSON line on stdout, progress and
/// errors on stderr, exit 2 on a bad command line and 1 on a failed run.
///
/// Both `src/bin/scenario.rs` and the app's `--bench-scenario` arm are thin
/// wrappers over this, so neither can drift from the documented contract.
pub fn main_with(argv: impl IntoIterator<Item = String>) -> i32 {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return 2;
        }
    };
    eprintln!("scenario: basis={} mode={}", args.basis, args.mode);

    match run(&args) {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(e) => {
            // Stderr + a non-zero exit, so the collector records the failure as
            // a row instead of silently dropping the scenario. A 1M OOM *is* a
            // result.
            eprintln!("scenario failed: {e}");
            1
        }
    }
}
