//! Unnamed generate levels (`genblkN`) that the trace and the model disagree on.
//!
//! The model keeps every such level, and so does Verilator 5.040, so a trace path is
//! looked up as written first. This module covers the rest: a simulator that drops
//! the level, and the level Verilator adds for the inner block of a directly nested
//! `if (A) if (B) begin … end`, which is no level of its own (IEEE 1800-2017 §27.5).
//! A path is paired with a model path that differs from it in `genblkN` levels only,
//! and only when there is exactly one.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use svxprobe_model::{Design, NodeId, NodeKind};

use crate::{block, has_kind, is_parameter_path, pick_node};

/// True for an unnamed generate segment like `genblk1` (digits after `genblk`).
pub(crate) fn is_genblock(seg: &str) -> bool {
    seg.strip_prefix("genblk")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// `path` without its unnamed generate segments.
fn flatten(path: &str) -> Cow<'_, str> {
    if !path.split('.').any(is_genblock) {
        return Cow::Borrowed(path);
    }
    let kept: Vec<&str> = path.split('.').filter(|s| !is_genblock(s)).collect();
    Cow::Owned(kept.join("."))
}

/// True if every segment of `short` occurs in `long`, in order.
fn is_subpath(short: &str, long: &str) -> bool {
    let mut long = long.split('.');
    short.split('.').all(|s| long.any(|l| l == s))
}

/// `path` without the generate levels that may be the trace's alone. A level the model
/// has stays, except inside another unnamed level: there the names no longer tell a
/// nested block from the level Verilator adds.
fn required_levels(design: &Design, path: &str) -> String {
    let mut prefix = String::new();
    let mut kept: Vec<&str> = Vec::new();
    let mut nested = false;
    for seg in path.split('.') {
        if !prefix.is_empty() {
            prefix.push('.');
        }
        prefix.push_str(seg);
        let genblock = is_genblock(seg);
        if !genblock || (!nested && has_kind(design, &prefix, NodeKind::GenBlock)) {
            kept.push(seg);
        }
        nested = genblock;
    }
    kept.join(".")
}

/// The model paths that the given trace paths could mean once `genblkN` levels are
/// disregarded, from one pass over the nodes.
pub(crate) struct GenblkFallback<'d> {
    design: &'d Design,
    by_flat: HashMap<Cow<'d, str>, Vec<&'d str>>,
    /// Trace path → the signal or parameter path it stands for.
    leaves: HashMap<String, &'d str>,
}

impl<'d> GenblkFallback<'d> {
    /// `pending` are the trace paths that name nothing in the model; `taken` are the
    /// nodes that another trace signal names exactly, which are never given away.
    pub(crate) fn build(
        design: &'d Design,
        pending: &HashSet<&str>,
        taken: &HashSet<NodeId>,
    ) -> Self {
        let mut fallback = Self {
            design,
            by_flat: HashMap::new(),
            leaves: HashMap::new(),
        };
        if pending.is_empty() {
            return fallback;
        }
        // Their scopes are wanted too, for `interface` and `scopes`.
        let wanted: HashSet<Cow<str>> = pending
            .iter()
            .flat_map(|p| {
                let parent = p.rsplit_once('.').map(|(scope, _)| scope);
                [Some(*p), parent, block::generate_scope(p)]
            })
            .flatten()
            .map(flatten)
            .collect();
        for node in design.nodes() {
            let flat = flatten(&node.path);
            if wanted.contains(&flat) {
                let paths = fallback.by_flat.entry(flat).or_default();
                if !paths.contains(&node.path.as_str()) {
                    paths.push(&node.path);
                }
            }
        }

        // Two trace paths cannot both be one node, whichever comes first.
        let mut claims: HashMap<&str, Vec<&str>> = HashMap::new();
        for path in pending {
            let leaf = |p: &str| pick_node(design, p).is_some() || is_parameter_path(design, p);
            if let Some(target) = fallback.resolve(path, leaf) {
                claims.entry(target).or_default().push(path);
            }
        }
        for (target, paths) in claims {
            let free = pick_node(design, target).is_none_or(|id| !taken.contains(&id));
            if let ([path], true) = (paths.as_slice(), free) {
                fallback.leaves.insert(path.to_string(), target);
            }
        }
        fallback
    }

    /// The signal or parameter that a trace path stands for.
    pub(crate) fn leaf(&self, path: &str) -> Option<&'d str> {
        self.leaves.get(path).copied()
    }

    /// The interface port or instance that a trace scope stands for.
    pub(crate) fn interface(&self, scope: &str) -> Option<&'d str> {
        self.resolve(scope, |p| has_kind(self.design, p, NodeKind::Interface))
    }

    /// The model's generate blocks that a trace scope could be, the levels the simulator
    /// may have added left out. The scope as written is one of them if the model has it.
    pub(crate) fn scopes(&self, scope: &str) -> Vec<&'d str> {
        self.candidates(scope, |p| has_kind(self.design, p, NodeKind::GenBlock))
            .collect()
    }

    /// The only accepted model path that has levels `path` lacks, or lacks levels only
    /// `path` has. Not both: `genblk1.x` and `genblk2.x` are different signals.
    fn resolve(&self, path: &str, accept: impl Fn(&str) -> bool) -> Option<&'d str> {
        let mut hits = self.candidates(path, accept);
        let hit = hits.next()?;
        hits.next().is_none().then_some(hit)
    }

    /// The accepted model paths that `path` could be, by the rule of `resolve`.
    fn candidates<'a>(
        &'a self,
        path: &'a str,
        accept: impl Fn(&str) -> bool + 'a,
    ) -> impl Iterator<Item = &'d str> + 'a {
        let required = required_levels(self.design, path);
        self.by_flat
            .get(&flatten(path))
            .into_iter()
            .flatten()
            .copied()
            .filter(move |p| accept(p))
            .filter(move |p| {
                is_subpath(path, p) || (is_subpath(p, path) && is_subpath(&required, p))
            })
    }
}
