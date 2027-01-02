//! The cross-probe engine (roadmap Phase 2 — source ↔ waveform).
//!
//! One selection channel links two projections of the elaborated model:
//! source position ⇄ waveform signal. A source position is inherently one-to-many
//! (generate-unrolled instances share a source range), so a source resolution
//! carries an `anchor` plus `alternatives` (the picker), disambiguated against the
//! active hierarchy `context`. A waveform signal resolves to a unique node.
//!
//! The engine is headless and in-process: views call these methods and render the
//! results. It reuses the Phase 1 matcher to populate the node ↔ signal index.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use svxprobe_matcher::{match_signals, MatchOptions, MatchReport};
use svxprobe_model::{Design, NodeId, NodeKind, NodeView, Range, WaveIndex, WaveSignalRef};
use svxprobe_wave::{LoadedWave, WaveVar};

/// An equivalence set of nodes for one logical object, with the primary `anchor`.
/// (A path can carry a Port + its backing Var + a Net — the same signal.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub nodes: Vec<NodeId>,
    pub anchor: NodeId,
}

/// A resolved selection plus the picker `alternatives` (other distinct-path
/// candidates for an ambiguous source position).
#[derive(Debug, Clone)]
pub struct Resolution {
    pub selection: Selection,
    pub alternatives: Vec<NodeId>,
}

/// Where the source view should scroll for a selection's anchor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTarget {
    pub path: String,
    pub file: Option<u32>,
    pub def: Option<Range>,
    pub inst: Option<Range>,
}

/// What the waveform view should show for a selection — or that it is absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaveTarget {
    Linked {
        var_ref: u32,
        full_name: String,
    },
    /// The object exists in the design but has no signal in the loaded trace.
    NotInTrace,
}

/// A hash of the match options that affect the resulting `wave_index` (excluded
/// scopes + forced anchor). Keys the wave_index cache so a different exclusion set
/// or anchor is never served a stale mapping (#153). Stability across toolchains
/// isn't required — a hash change simply forces a (safe) cache miss + re-match.
pub fn match_opts_hash(opts: &MatchOptions) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    opts.excluded_scopes.hash(&mut h);
    opts.anchor.hash(&mut h);
    h.finish()
}

/// A trace matched against a design: everything in a [`CrossProbe`] that depends on the
/// trace. Made from a shared design, so it can be built while a `CrossProbe` keeps
/// answering for the previous trace, and then swapped in (#337). The default is that of no
/// trace at all, which links nothing (#339).
#[derive(Default)]
pub struct TraceMatch {
    wave_index: WaveIndex,
    var_by_ref: HashMap<u32, WaveVar>,
    ref_by_name: HashMap<String, u32>,
    /// The match run's diagnostics — `None` when the `wave_index` was restored
    /// from the persisted cache instead of matched (#153), which carries no report.
    report: Option<MatchReport>,
}

impl TraceMatch {
    /// Match `wave` against `design`.
    pub fn new(design: &Design, wave: &LoadedWave, opts: &MatchOptions) -> Self {
        let signals = wave.signals();
        let (wave_index, report) = match_signals(design, &signals, opts);
        Self::assemble(wave_index, signals, Some(report))
    }

    /// Like [`new`](Self::new), but reuses a persisted `wave_index` when a fresh cache
    /// exists for `(model, trace, opts)` — skipping the ~O(signals × path_len) matcher
    /// pass, the dominant per-launch cost once the model parse is cached (#21). On a miss
    /// it matches as normal and best-effort persists the result, so swapping back and
    /// forth between traces pays the matcher only once per trace. `model`/`trace` are the
    /// on-disk paths that key the cache.
    pub fn new_cached(
        design: &Design,
        wave: &LoadedWave,
        opts: &MatchOptions,
        model: &Path,
        trace: &Path,
    ) -> Self {
        let opts_hash = match_opts_hash(opts);
        if let Some(pairs) = svxprobe_ingest::try_load_wave_index(model, trace, opts_hash) {
            let wave_index =
                WaveIndex::from_pairs(pairs.into_iter().map(|(n, s)| (n, WaveSignalRef(s))));
            return Self::assemble(wave_index, wave.signals(), None);
        }
        // Miss: run the matcher, then persist the resolved pairs (best-effort — a
        // cache-write failure must not fail the load).
        let matched = Self::new(design, wave, opts);
        let pairs: Vec<(u32, u64)> = matched.wave_index.pairs().map(|(n, s)| (n, s.0)).collect();
        let _ = svxprobe_ingest::write_wave_index(model, trace, opts_hash, &pairs);
        matched
    }

    /// Add the trace's var lookup tables: var-ref → var, and full name → var-ref.
    fn assemble(wave_index: WaveIndex, signals: Vec<WaveVar>, report: Option<MatchReport>) -> Self {
        let mut var_by_ref = HashMap::with_capacity(signals.len());
        let mut ref_by_name = HashMap::with_capacity(signals.len());
        for s in signals {
            ref_by_name.insert(s.full_name.clone(), s.var_ref);
            var_by_ref.insert(s.var_ref, s);
        }
        Self {
            wave_index,
            var_by_ref,
            ref_by_name,
            report,
        }
    }
}

/// The cross-probe engine over a matched design + loaded trace.
pub struct CrossProbe {
    /// Shared, so a new trace can be matched without holding on to the engine. Its own
    /// `wave_index` is not used: `trace` holds the links.
    design: Arc<Design>,
    /// Shared so forked sessions opening the same trace reuse the matched tables
    /// without re-matching or duplicating memory (#421).
    trace: Arc<TraceMatch>,
    context: Option<NodeId>,
}

impl CrossProbe {
    /// Build the engine: match the trace, and capture its var table for name/ref lookups.
    pub fn build(design: Design, wave: &LoadedWave, opts: &MatchOptions) -> Self {
        let trace = TraceMatch::new(&design, wave, opts);
        Self::assemble(design, trace)
    }

    /// Like [`build`](Self::build), but through the `wave_index` cache of
    /// [`TraceMatch::new_cached`].
    pub fn build_cached(
        design: Design,
        wave: &LoadedWave,
        opts: &MatchOptions,
        model: &Path,
        trace: &Path,
    ) -> Self {
        let trace = TraceMatch::new_cached(&design, wave, opts, model, trace);
        Self::assemble(design, trace)
    }

    /// The engine for a design without a trace (#339): no node has a signal.
    pub fn without_trace(design: Design) -> Self {
        Self::assemble(design, TraceMatch::default())
    }

    /// Build an engine from an already-shared design and a matched trace (#420).
    pub fn from_parts(design: Arc<Design>, trace: TraceMatch) -> Self {
        Self::from_shared(design, Arc::new(trace))
    }

    /// Build an engine from already-shared design and trace-match handles (#421).
    pub fn from_shared(design: Arc<Design>, trace: Arc<TraceMatch>) -> Self {
        Self {
            design,
            trace,
            context: None,
        }
    }

    fn assemble(design: Design, trace: TraceMatch) -> Self {
        Self::from_parts(Arc::new(design), trace)
    }

    /// Switch to another trace of the same design (#176), and return the previous one.
    /// `trace` must have been matched against [`shared_design`](Self::shared_design).
    pub fn swap_trace(&mut self, trace: Arc<TraceMatch>) -> Arc<TraceMatch> {
        // `context` is a NodeId into the (unchanged) design, so it stays valid.
        std::mem::replace(&mut self.trace, trace)
    }

    pub fn design(&self) -> &Design {
        &self.design
    }

    /// The design as a handle to match another trace against, while this engine stays in
    /// use.
    pub fn shared_design(&self) -> Arc<Design> {
        Arc::clone(&self.design)
    }

    /// Shared handle to the matched trace tables for zero-copy session forking (#421).
    pub fn shared_trace(&self) -> Arc<TraceMatch> {
        Arc::clone(&self.trace)
    }

    /// The node ↔ trace signal links of the current trace.
    pub fn wave_index(&self) -> &WaveIndex {
        &self.trace.wave_index
    }

    /// The match run's diagnostics, or `None` if the `wave_index` was restored
    /// from cache (#153).
    pub fn report(&self) -> Option<&MatchReport> {
        self.trace.report.as_ref()
    }

    pub fn set_context(&mut self, ctx: NodeId) {
        self.context = Some(ctx);
    }

    pub fn clear_context(&mut self) {
        self.context = None;
    }

    pub fn context(&self) -> Option<NodeId> {
        self.context
    }

    /// The trace variable for a wellen var-ref (name + signal-ref for loading).
    pub fn wave_var(&self, var_ref: u32) -> Option<&WaveVar> {
        self.trace.var_by_ref.get(&var_ref)
    }

    fn path_of(&self, id: NodeId) -> &str {
        self.design.node(id).map(|n| n.path()).unwrap_or("")
    }

    // -- source → selection -------------------------------------------------

    /// Resolve a source byte `offset` in `file` to a selection. Keeps only the
    /// innermost (narrowest-range) nodes, so enclosing scopes drop out; ties are
    /// the genuine generate ambiguity, surfaced as `alternatives`.
    pub fn from_source(&self, file: u32, offset: usize) -> Option<Resolution> {
        self.from_source_in(file, offset, self.context)
    }

    /// Like [`from_source`](Self::from_source), using `context` for this call
    /// instead of mutating `self.context` (#420).
    pub fn from_source_in(
        &self,
        file: u32,
        offset: usize,
        context: Option<NodeId>,
    ) -> Option<Resolution> {
        // HLS C↔RTL tracing (#159): a click in a C/C++ source has no node of its own —
        // redirect through the provenance map to the generated-RTL span, then resolve
        // the node(s) that span *contains*, so a C click yields a normal node-anchored
        // selection (and the C pane inherits the schematic/waveform cross-probe for
        // free). A provenance span covers a whole RTL line, so resolve over the range
        // (a point at the line start would only ever land on the enclosing module).
        // Only fires when a provenance entry covers the offset, so RTL clicks are
        // unaffected.
        if let Some(rtl) = self.design.mapped_from_src(file, offset) {
            let (rtl_file, lo, hi) = (rtl.file, rtl.start.offset as usize, rtl.end.offset as usize);
            return self.resolve_source_range(rtl_file, lo, hi, context);
        }
        let by_span = self.resolve_source_range(file, offset, offset + 1, context);
        // A declaration click already lands on a concrete signal via its `def_range`,
        // *and* resolves generate-unrolled declarations to every lane (both share the
        // template's span), so trust it.
        if by_span
            .as_ref()
            .is_some_and(|r| self.is_leaf_signal(r.selection.anchor))
        {
            return by_span;
        }
        // Otherwise the click is inside a process / gate body, where span resolution
        // can reach no finer than the enclosing block. Resolve the identifier
        // occurrence to the *signal it names* (#225); fall back to the span result on
        // any miss (no name refs, or an offset none covers), so behavior is unchanged
        // for a model without them.
        self.resolve_name_ref(file, offset, context).or(by_span)
    }

    /// Whether `id` is a concrete leaf signal (a declared net/var/memory/port), as
    /// opposed to a process, gate, instance, or other structural node.
    fn is_leaf_signal(&self, id: NodeId) -> bool {
        matches!(
            self.design.node(id).map(|n| n.kind()),
            Some(NodeKind::Var | NodeKind::Net | NodeKind::Memory | NodeKind::Port)
        )
    }

    /// Resolve an identifier occurrence (#225) at `offset` to the node(s) it names.
    ///
    /// The ref's `rel` is a path relative to its enclosing elaborated instance, which is
    /// what lets one source span serve every instantiation: resolve `rel` against each
    /// elaborated instance of the module whose *body* contains the click (the instances
    /// whose `def_range` covers the offset), then let `resolve_candidates` pick the
    /// anchor by context and surface the other instances as `alternatives` — the same
    /// picker that handles generate-block ambiguity. A ref stored absolute (a package
    /// parameter, a cross-hierarchy reference) names one path directly. `None` on any
    /// miss, so `from_source` falls back to declaration-span resolution.
    ///
    /// One span also serves every iteration of a generate loop, but `rel` pins the index
    /// of just one of them, so each hit is widened to its copies across the loops the
    /// source leaves implied (#327).
    fn resolve_name_ref(
        &self,
        file: u32,
        offset: usize,
        context: Option<NodeId>,
    ) -> Option<Resolution> {
        let nref = self.design.name_ref_at(file, offset)?;
        let covering = self.design.nodes_in_source_range(file, offset, offset + 1);
        // Each node the ref names, with the scope its path was resolved against.
        let mut named: Vec<(NodeId, Option<NodeId>)> = Vec::new();
        if let Some(abs) = nref.absolute_path() {
            named.extend(self.design.nodes_at_path(abs).iter().map(|&id| (id, None)));
        } else {
            for &sid in &covering {
                let Some(scope) = self.design.node(sid) else {
                    continue;
                };
                if !matches!(scope.kind(), NodeKind::Instance | NodeKind::Interface) {
                    continue;
                }
                // The module-body scope, not an instantiation site whose `inst_range`
                // happens to cover a port-connection expression: `rel` was computed
                // against the enclosing module's body (its `def_range`).
                let covers_body = scope.def_range().is_some_and(|r| {
                    r.file == file
                        && (r.start.offset as usize) <= offset
                        && offset < (r.end.offset as usize)
                });
                if !covers_body {
                    continue;
                }
                let path = format!("{}.{}", scope.path(), nref.rel);
                let ids = self.design.nodes_at_path(&path);
                named.extend(ids.iter().map(|&id| (id, Some(sid))));
            }
        }

        // The span covers the whole reference, so text too short to hold even the
        // tersest spelling of the path from a loop's block down (`g_row[0].g_col[0].x`)
        // does not spell that loop's index: it is whichever iteration the reader is in.
        let implied = |spelled: &str| (nref.len as usize) < tersest_len(spelled);
        let hits = self.across_loops(&named, implied);
        if hits.is_empty() {
            return None;
        }
        let mut res = self.resolve_candidates(hits, context);

        // A spelled-out index stays as recorded. Outside every loop it is a constant,
        // but inside one it may be a genvar expression (`g_lane[i-1].x`) that the model
        // records for one iteration only — so offer the other copies there.
        if covering.iter().any(|&id| self.is_iteration(id)) {
            let anchor = self.path_of(res.selection.anchor);
            let every = self.resolve_candidates(self.across_loops(&named, |_| true), context);
            res.alternatives = std::iter::once(every.selection.anchor)
                .chain(every.alternatives)
                .filter(|&id| self.path_of(id) != anchor)
                .collect();
        }
        Some(res)
    }

    /// Whether `id` is one iteration of a generate loop that has others.
    fn is_iteration(&self, id: NodeId) -> bool {
        self.design.node(id).is_some_and(|n| {
            n.kind() == NodeKind::GenBlock
                && n.parent()
                    .and_then(|p| self.design.node(p))
                    .is_some_and(|p| self.iterations(p, n.def_range()).len() > 1)
        })
    }

    /// The iterations of a generate loop: the generate blocks directly under `parent`
    /// elaborated from the same source `range`.
    fn iterations(&self, parent: NodeView<'_>, range: Option<Range>) -> Vec<NodeId> {
        let same = |id: &NodeId| {
            self.design.node(*id).is_some_and(|n| {
                n.kind() == NodeKind::GenBlock && n.def_range().is_some() && n.def_range() == range
            })
        };
        parent.children().iter().filter(same).collect()
    }

    /// Every copy of the `named` nodes across the generate loops between each and its
    /// scope, for the loops `follow` accepts (given the path from the loop's block down).
    /// The other loops keep the index the node already has.
    fn across_loops(
        &self,
        named: &[(NodeId, Option<NodeId>)],
        follow: impl Fn(&str) -> bool,
    ) -> Vec<NodeId> {
        let mut out: Vec<NodeId> = Vec::new();
        for &(id, scope) in named {
            let path = self.path_of(id);
            let mut blocks: Vec<NodeView<'_>> = self
                .lineage(id)
                .skip(1)
                .take_while(|n| Some(n.id()) != scope)
                .filter(|n| n.kind() == NodeKind::GenBlock && n.def_range().is_some())
                .filter(|n| {
                    // An iteration (`g_row[0]`) sits under its array (`g_row`), so the
                    // scope holding the loop is the nearest one a separator follows.
                    self.lineage(n.id())
                        .find(|outer| below(n.path(), outer.path()).is_some_and(|b| !b.is_empty()))
                        .and_then(|outer| below(path, outer.path()))
                        .is_some_and(|p| follow(&p[1..]))
                })
                .collect();
            blocks.reverse(); // outermost loop first

            // Walk down the loops, re-expanding under each copy of the one above it:
            // an inner loop's bounds can differ from one outer iteration to the next.
            let mut copies = vec![String::new()];
            let mut at = "";
            for block in blocks {
                let Some(parent) = block.parent().and_then(|p| self.design.node(p)) else {
                    continue;
                };
                let step = below(parent.path(), at).unwrap_or_default();
                copies = copies
                    .iter()
                    .flat_map(|c| self.design.nodes_at_path(&format!("{c}{step}")))
                    .filter_map(|&p| self.design.node(p))
                    .flat_map(|p| self.iterations(p, block.def_range()))
                    .map(|i| self.path_of(i).to_string())
                    .collect();
                at = block.path();
            }
            let rest = below(path, at).unwrap_or_default();
            for c in &copies {
                out.extend_from_slice(self.design.nodes_at_path(&format!("{c}{rest}")));
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// `id` and its ancestors, innermost first.
    fn lineage(&self, id: NodeId) -> impl Iterator<Item = NodeView<'_>> {
        std::iter::successors(self.design.node(id), |n| self.design.node(n.parent()?))
    }

    /// Resolve the innermost node(s) whose def/inst range overlaps `[lo, hi)` in `file`.
    /// Generalizes the point resolution so a mapped provenance line-region (#159) picks
    /// the narrowest node it contains, not just the enclosing scope. A one-byte span
    /// reproduces the exact point behaviour.
    fn resolve_source_range(
        &self,
        file: u32,
        lo: usize,
        hi: usize,
        context: Option<NodeId>,
    ) -> Option<Resolution> {
        let cands = self.design.nodes_in_source_range(file, lo, hi);
        let widths: Vec<(NodeId, usize)> = cands
            .iter()
            .filter_map(|&id| self.overlapping_width(id, file, lo, hi).map(|w| (id, w)))
            .collect();
        let min_w = widths.iter().map(|&(_, w)| w).min()?;
        let mut inner: Vec<NodeId> = widths
            .into_iter()
            .filter(|&(_, w)| w == min_w)
            .map(|(id, _)| id)
            .collect();
        // All that a macro call creates has the range of the call (#345). A gate is then
        // just a part of its process, not another object the click could mean.
        let tied: HashSet<NodeId> = inner.iter().copied().collect();
        inner.retain(|&id| {
            let parent = self.lineage(id).nth(1);
            !parent.is_some_and(|p| is_process(p.kind()) && tied.contains(&p.id()))
        });
        Some(self.resolve_candidates(inner, context))
    }

    /// Resolve a node (by canonical path) to a selection — e.g. for a click in a
    /// hierarchy/schematic view.
    pub fn from_node_path(&self, path: &str) -> Option<Resolution> {
        self.from_node_path_in(path, self.context)
    }

    /// Like [`from_node_path`](Self::from_node_path), using `context` for this call
    /// instead of mutating `self.context` (#420).
    pub fn from_node_path_in(&self, path: &str, context: Option<NodeId>) -> Option<Resolution> {
        let ids = self.design.nodes_at_path(path);
        if ids.is_empty() {
            return None;
        }
        Some(self.resolve_candidates(ids.to_vec(), context))
    }

    /// Allocation-free representative + trace-presence lookup for one canonical path (#427).
    ///
    /// Returns the exact same `(anchor, in_trace)` as `from_node_path(path)` followed by
    /// `matches!(to_wave(&res.selection), WaveTarget::Linked { .. })`, without building a
    /// `BTreeMap`, `Selection`, or `full_name` string per signal in `Session::scope_signals`.
    pub fn signal_summary(&self, path: &str) -> Option<(NodeId, bool)> {
        let ids = self.design.nodes_at_path(path);
        if ids.is_empty() {
            return None;
        }
        let anchor = self.best_kind(ids);
        let in_trace = ids
            .iter()
            .any(|&nid| self.trace.wave_index.signal_of(nid).is_some());
        Some((anchor, in_trace))
    }

    // -- waveform → selection ----------------------------------------------

    /// Resolve a waveform variable (by wellen var-ref) to a selection.
    pub fn from_wave(&self, var_ref: u32) -> Option<Resolution> {
        let nid = self
            .trace
            .wave_index
            .node_of(WaveSignalRef(var_ref as u64))?;
        Some(Resolution {
            selection: self.selection_for(nid),
            alternatives: vec![],
        })
    }

    /// Resolve a waveform signal by its full (trace) name.
    pub fn from_signal(&self, full_name: &str) -> Option<Resolution> {
        let vr = *self.trace.ref_by_name.get(full_name)?;
        self.from_wave(vr)
    }

    // -- projections --------------------------------------------------------

    /// Where the source view scrolls for this selection's anchor.
    pub fn to_source(&self, sel: &Selection) -> SourceTarget {
        let n = self.design.node(sel.anchor);
        SourceTarget {
            path: n.map(|n| n.path().to_string()).unwrap_or_default(),
            file: n
                .and_then(|n| n.def_range().or(n.inst_range()))
                .map(|r| r.file),
            def: n.and_then(|n| n.def_range()),
            inst: n.and_then(|n| n.inst_range()),
        }
    }

    /// What the waveform view shows — the first linked signal in the equivalence
    /// set (anchor first), or `NotInTrace`.
    pub fn to_wave(&self, sel: &Selection) -> WaveTarget {
        let order = std::iter::once(sel.anchor)
            .chain(sel.nodes.iter().copied().filter(|&n| n != sel.anchor));
        for nid in order {
            if let Some(sig) = self.trace.wave_index.signal_of(nid) {
                let var_ref = sig.0 as u32;
                let full_name = self
                    .trace
                    .var_by_ref
                    .get(&var_ref)
                    .map(|v| v.full_name.clone())
                    .unwrap_or_default();
                return WaveTarget::Linked { var_ref, full_name };
            }
        }
        WaveTarget::NotInTrace
    }

    /// The equivalence set (all nodes sharing the node's path), anchored on `nid`.
    pub fn selection_for(&self, nid: NodeId) -> Selection {
        let path = self.path_of(nid).to_string();
        let nodes = self.design.nodes_at_path(&path).to_vec();
        Selection { anchor: nid, nodes }
    }

    // -- internals ----------------------------------------------------------

    /// Width of the narrowest def/inst range that overlaps `[lo, hi)`; degenerate
    /// zero-width points are deprioritized (treated as max). A one-byte span
    /// `[off, off+1)` reproduces the old point-covering behaviour exactly.
    fn overlapping_width(&self, id: NodeId, file: u32, lo: usize, hi: usize) -> Option<usize> {
        let n = self.design.node(id)?;
        [n.def_range(), n.inst_range()]
            .into_iter()
            .flatten()
            .filter(|r| {
                let (r_lo, r_hi) = (r.start.offset as usize, r.end.offset as usize);
                r.file == file && r_lo < hi && lo < r_hi.max(r_lo + 1)
            })
            .map(|r| {
                let w = r.end.offset.saturating_sub(r.start.offset) as usize;
                if w == 0 {
                    usize::MAX
                } else {
                    w
                }
            })
            .min()
    }

    /// Group candidates by path, pick a best-kind rep per path, choose the anchor
    /// path against `context`, and surface the other paths as `alternatives`.
    fn resolve_candidates(&self, candidates: Vec<NodeId>, context: Option<NodeId>) -> Resolution {
        let mut by_path: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
        for id in candidates {
            by_path
                .entry(self.path_of(id).to_string())
                .or_default()
                .push(id);
        }
        // Deterministic order; rep = best signal kind at each path.
        let reps: Vec<(String, NodeId)> = by_path
            .iter()
            .map(|(p, ids)| (p.clone(), self.best_kind(ids)))
            .collect();

        let anchor_idx = self.choose_anchor(&reps, context);
        let anchor_path = &reps[anchor_idx].0;
        // The full path-equivalence set (as in `selection_for`), not just the
        // candidates that led here: a source click can land on a *view* node —
        // e.g. a modport pin's declaration — and the wave/source links live on
        // its same-path siblings (the member Var), which `to_wave` walks.
        let nodes = self.design.nodes_at_path(anchor_path).to_vec();
        let anchor = reps[anchor_idx].1;
        let alternatives = reps
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != anchor_idx)
            .map(|(_, (_, n))| *n)
            .collect();
        Resolution {
            selection: Selection { anchor, nodes },
            alternatives,
        }
    }

    fn best_kind(&self, ids: &[NodeId]) -> NodeId {
        let rank = |id: NodeId| match self.design.node(id).map(|n| n.kind()) {
            Some(NodeKind::Var | NodeKind::Memory) => 0,
            Some(NodeKind::Net) => 1,
            Some(NodeKind::Port) => 2,
            Some(NodeKind::Instance) => 3,
            Some(NodeKind::GenBlock) => 4,
            _ => 5,
        };
        *ids.iter().min_by_key(|&&id| rank(id)).unwrap()
    }

    /// Pick the candidate sharing the innermost scope with the active context: one inside
    /// it, or the nearest one around it when the context is deeper (`g_lane[1].core` for a
    /// signal of the lane). On a tie or without a context, what one macro call creates is
    /// ranked (#345): a scope, then a register, then the rest. Otherwise the first in path
    /// order: a scope before one inside it, and logic (`$assign3`) before signals.
    fn choose_anchor(&self, reps: &[(String, NodeId)], context: Option<NodeId>) -> usize {
        let rank = |id: NodeId| match self.design.node(id).map(|n| n.kind()) {
            Some(NodeKind::Instance | NodeKind::GenBlock | NodeKind::Interface) => 0,
            Some(NodeKind::Ff | NodeKind::Latch) => 1,
            _ => 2,
        };
        let scopes: Vec<&str> = context
            .map(|ctx| self.lineage(ctx).map(|n| n.path()).collect())
            .unwrap_or_default();
        let distance = |id: NodeId| {
            self.lineage(id)
                .find_map(|n| scopes.iter().position(|&s| s == n.path()))
                .unwrap_or(usize::MAX)
        };
        (0..reps.len())
            .min_by_key(|&i| (distance(reps[i].1), rank(reps[i].1)))
            .unwrap_or(0)
    }
}

/// Whether nodes of `kind` are processes, whose only children are their gates.
fn is_process(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Ff | NodeKind::Comb | NodeKind::Latch | NodeKind::Assign
    )
}

/// What follows the scope path `scope` in `path`, separator included (`.bus.valid`);
/// all of `path` when `scope` is empty, `None` when `path` is not under it.
fn below<'a>(path: &'a str, scope: &str) -> Option<&'a str> {
    path.strip_prefix(scope)
        .filter(|rest| scope.is_empty() || rest.starts_with('.'))
}

/// Length of the shortest source text that can spell `path`: an index may be written as
/// any expression (`c-1`, a parameter's name), but takes at least one character.
fn tersest_len(path: &str) -> usize {
    let mut in_index = false;
    let mut len = 0;
    for ch in path.chars() {
        match ch {
            '[' => {
                in_index = true;
                len += 2;
            }
            ']' => {
                in_index = false;
                len += 1;
            }
            _ if !in_index => len += ch.len_utf8(),
            _ => {}
        }
    }
    len
}
