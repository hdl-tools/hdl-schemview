//! The canonical-path matcher (roadmap Phase 1 — the go/no-go).
//!
//! Maps every waveform signal to a NodeId by normalizing its scope path and
//! looking it up in the design's `path_index`, then reports a hit-rate. Every
//! miss is attributed to a named reason; the gate requires the hit-rate to clear
//! a threshold with zero "mystery" (uncategorized) misses.

mod anchor;
mod block;
mod genblk;
pub mod normalize;

use std::collections::{BTreeMap, HashSet};

use svxprobe_model::{Design, NodeId, NodeKind, WaveIndex, WaveSignalRef};
use svxprobe_wave::WaveVar;

use genblk::{is_genblock, GenblkFallback};

pub use anchor::detect_anchor;
pub use normalize::{classify, Classification, NormalizeConfig, Rule};

/// Options controlling a match run.
#[derive(Debug, Clone, Default)]
pub struct MatchOptions {
    /// Scope segment names marking out-of-design signals as excluded.
    pub excluded_scopes: Vec<String>,
    /// Force the DUT anchor instead of auto-detecting it.
    pub anchor: Option<Vec<String>>,
}

/// A signal that could not be matched, with the candidate path that was tried.
#[derive(Debug, Clone)]
pub struct UnmatchedSignal {
    pub full_name: String,
    pub candidate: String,
}

/// Result of a match run.
#[derive(Debug, Clone)]
pub struct MatchReport {
    pub total_signals: usize,
    /// In-design, non-parameter signals — the denominator for the gate.
    pub denominator: usize,
    pub matched_direct: usize,
    pub matched_alias: usize,
    pub unmatched: usize,
    pub excluded_scope: usize,
    pub excluded_parameter: usize,
    /// Out-of-design and not in any excluded scope — fails the gate if > 0.
    pub mystery: usize,
    pub anchor: Vec<String>,
    pub rule_counts: BTreeMap<Rule, usize>,
    pub unmatched_samples: Vec<UnmatchedSignal>,
    pub mystery_samples: Vec<String>,
}

impl MatchReport {
    pub fn matched(&self) -> usize {
        self.matched_direct + self.matched_alias
    }

    /// Fraction of design-scope signals matched (1.0 if the denominator is 0).
    pub fn hit_rate(&self) -> f64 {
        if self.denominator == 0 {
            1.0
        } else {
            self.matched() as f64 / self.denominator as f64
        }
    }

    /// The Phase 1 gate: hit-rate clears `threshold` AND no mystery misses.
    pub fn passes_gate(&self, threshold: f64) -> bool {
        self.hit_rate() >= threshold && self.mystery == 0
    }
}

/// Run the matcher and set `design.wave_index` to the matched signals.
pub fn run_match(design: &mut Design, signals: &[WaveVar], opts: &MatchOptions) -> MatchReport {
    let (index, report) = match_signals(design, signals, opts);
    design.wave_index = index;
    report
}

/// The matcher itself. It only reads the design, so a trace can be matched while the
/// design stays in use (#337).
pub fn match_signals(
    design: &Design,
    signals: &[WaveVar],
    opts: &MatchOptions,
) -> (WaveIndex, MatchReport) {
    let design_top = design.doc.design.clone();
    let anchor = opts
        .anchor
        .clone()
        .unwrap_or_else(|| detect_anchor(design, signals, &design_top));
    let cfg = NormalizeConfig {
        design_top,
        anchor: anchor.clone(),
        excluded: opts.excluded_scopes.clone(),
    };

    let mut report = MatchReport {
        total_signals: signals.len(),
        denominator: 0,
        matched_direct: 0,
        matched_alias: 0,
        unmatched: 0,
        excluded_scope: 0,
        excluded_parameter: 0,
        mystery: 0,
        anchor,
        rule_counts: BTreeMap::new(),
        unmatched_samples: Vec::new(),
        mystery_samples: Vec::new(),
    };
    // (node, var_ref, is_alias). is_alias is used to order index inserts so a
    // node's *direct* signal wins over an interface-alias view (cosmetic: a
    // node → wave lookup then returns the canonical signal name).
    let mut to_index: Vec<(NodeId, u32, bool)> = Vec::new();

    // Look every path up as written first: the genblk fallback must know which nodes
    // the trace already names before it may give one to another signal.
    let looked_up: Vec<(Classification, Option<NodeId>)> = signals
        .iter()
        .map(|s| {
            let class = classify(&cfg, &s.full_name);
            let node = match &class {
                Classification::InDesign { candidate, .. } => pick_node(design, candidate),
                _ => None,
            };
            (class, node)
        })
        .collect();
    let taken: HashSet<NodeId> = looked_up.iter().filter_map(|(_, node)| *node).collect();
    let pending: HashSet<&str> = signals
        .iter()
        .zip(&looked_up)
        .filter_map(|(s, looked_up)| match looked_up {
            (Classification::InDesign { candidate, .. }, None)
                if !s.is_parameter && !is_parameter_path(design, candidate) =>
            {
                Some(candidate.as_str())
            }
            _ => None,
        })
        .collect();
    let in_blocks: HashSet<&str> = pending
        .iter()
        .copied()
        .filter(|p| block::in_block(p))
        .collect();
    let genblk = GenblkFallback::build(design, &pending, &taken);
    let block_locals = block::pair_locals(design, &in_blocks, &genblk, &taken);

    for (s, (class, exact)) in signals.iter().zip(looked_up) {
        match class {
            Classification::InDesign {
                candidate,
                mut trail,
            } => {
                let across_genblk = genblk.leaf(&candidate);
                let block_local = block_locals.get(&candidate).copied();
                let paired = across_genblk.or(block_local);
                let direct_signal = exact.or_else(|| paired.and_then(|p| pick_node(design, p)));
                // Resolve via the interface-alias fallback (drop a holder
                // segment) when the direct path has no node.
                let alias = if direct_signal.is_some() {
                    None
                } else {
                    alias_path(design, &candidate).or_else(|| {
                        let (view, member) = candidate.rsplit_once('.')?;
                        alias_path(design, &format!("{}.{member}", genblk.interface(view)?))
                    })
                };
                let alias_signal = alias.as_deref().and_then(|p| pick_node(design, p));

                if let Some(nid) = direct_signal {
                    if across_genblk.is_some() {
                        trail.push(Rule::GenBlockFlatten);
                    } else if block_local.is_some() {
                        trail.push(Rule::UnnamedBlock);
                    }
                    report.matched_direct += 1;
                    record_rules(&mut report.rule_counts, &trail);
                    to_index.push((nid, s.var_ref, false));
                } else if let Some(nid) = alias_signal {
                    trail.push(Rule::InterfaceAlias);
                    report.matched_alias += 1;
                    record_rules(&mut report.rule_counts, &trail);
                    to_index.push((nid, s.var_ref, true));
                } else if s.is_parameter
                    || is_parameter_path(design, paired.unwrap_or(&candidate))
                    || alias
                        .as_deref()
                        .is_some_and(|p| is_parameter_path(design, p))
                {
                    // A simulator-dumped parameter, not a real signal (possibly
                    // viewed through an interface modport). The golden is
                    // authoritative; the trace's own flag is a fallback.
                    report.excluded_parameter += 1;
                } else {
                    report.unmatched += 1;
                    if report.unmatched_samples.len() < 100 {
                        report.unmatched_samples.push(UnmatchedSignal {
                            full_name: s.full_name.clone(),
                            candidate,
                        });
                    }
                }
            }
            Classification::Excluded => report.excluded_scope += 1,
            Classification::OutOfDesign => {
                report.mystery += 1;
                if report.mystery_samples.len() < 100 {
                    report.mystery_samples.push(s.full_name.clone());
                }
            }
        }
    }

    // Denominator = in-design signals that are not parameters.
    report.denominator = report.matched() + report.unmatched;

    // Insert aliases first so a node's direct signal wins the by-node mapping.
    to_index.sort_by_key(|&(_, _, is_alias)| !is_alias);
    let index = WaveIndex::from_pairs(
        to_index
            .into_iter()
            .map(|(nid, var_ref, _)| (nid, WaveSignalRef(var_ref as u64))),
    );
    (index, report)
}

/// Pick the best *signal* node at a path: prefer Var/Memory > Net > Port. Returns
/// `None` if the path has no signal node (e.g. only a Param/Instance/GenBlock). A
/// `Memory` (#112) is a signal-bearing array whose per-element trace signals
/// (`ram.[N]`) match to the array node exactly as they did when it was a `Var`,
/// so it ranks alongside `Var` — the re-kind must not drop it from the matcher.
fn pick_node(design: &Design, path: &str) -> Option<NodeId> {
    let rank = |id: NodeId| match design.node(id).map(|n| n.kind) {
        Some(NodeKind::Var) | Some(NodeKind::Memory) => 0,
        Some(NodeKind::Net) => 1,
        Some(NodeKind::Port) => 2,
        _ => 99,
    };
    design
        .nodes_at_path(path)
        .iter()
        .copied()
        .map(|id| (rank(id), id))
        .filter(|&(r, _)| r < 99)
        .min()
        .map(|(_, id)| id)
}

/// True if a node of this kind stands at `path`.
fn has_kind(design: &Design, path: &str, kind: NodeKind) -> bool {
    design
        .nodes_at_path(path)
        .iter()
        .any(|&id| design.node(id).is_some_and(|n| n.kind == kind))
}

/// True if `path` resolves to a parameter node (and no signal node).
fn is_parameter_path(design: &Design, path: &str) -> bool {
    let ids = design.nodes_at_path(path);
    !ids.is_empty()
        && ids
            .iter()
            .all(|&id| design.node(id).map(|n| n.kind) == Some(NodeKind::Param))
}

/// Interface-alias fallback: an interface modport-port view (e.g.
/// `…memory.bus.clk`) aliases the interface instance (`…bus.clk`). Try dropping
/// each interior segment; return the path only if exactly one variant resolves
/// to a node (signal or parameter). Refuses to guess when ambiguous.
///
/// A generate level is no holder, so it is never dropped alone: that would link a
/// block's signal to an outer one of the same name. It goes along with a holder it
/// encloses (`….genblk1.memory.bus.clk`) when the model has an interface there.
///
/// Nothing inside an unnamed procedural block is such a view; dropping its segment would
/// link a local to a signal of the scope around it (#322).
fn alias_path(design: &Design, candidate: &str) -> Option<String> {
    let segs: Vec<&str> = candidate.split('.').collect();
    if segs.len() < 3 || block::in_block(candidate) {
        return None;
    }
    let is_view = candidate
        .rsplit_once('.')
        .is_some_and(|(view, _)| has_kind(design, view, NodeKind::Interface));
    // The segment before the member is then the interface itself, not a holder: without
    // it the path would name the holder's own signal (`….memory.clk`).
    let holders = 1..segs.len() - if is_view { 2 } else { 1 };
    let mut hit: Option<String> = None;
    for holder in holders {
        if is_genblock(segs[holder]) {
            continue;
        }
        let mut start = holder;
        loop {
            let path = [&segs[..start], &segs[holder + 1..]].concat().join(".");
            if !design.nodes_at_path(&path).is_empty() {
                if hit.is_some() {
                    return None; // ambiguous — refuse to guess
                }
                hit = Some(path);
            }
            if !is_view || start == 1 || !is_genblock(segs[start - 1]) {
                break;
            }
            start -= 1;
        }
    }
    hit
}

fn record_rules(counts: &mut BTreeMap<Rule, usize>, trail: &[Rule]) {
    for &r in trail {
        *counts.entry(r).or_default() += 1;
    }
}
