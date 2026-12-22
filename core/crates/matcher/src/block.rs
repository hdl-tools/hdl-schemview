//! Locals of unnamed procedural blocks (#322).
//!
//! The harness gives such a block a segment `$blkN`, Verilator one of its own
//! (`unnamedblkN`). Neither the numbers nor the nesting can be compared: Verilator counts
//! through the whole module, adds a level for a labelled `for`, and has none for a block
//! that declares only a type. What agrees is the scope, the labels of named blocks, the
//! variable names and the source order. Hence, for all locals with one name under the
//! same labels in one scope:
//!
//! - as many traced as modelled: they are the same ones, in the same order;
//! - fewer traced: the simulator left some out and nothing says which, so none is linked.
//!
//! The first needs every counted signal to be a local that the model has, and an order
//! both sides share. Where that is in doubt, none is linked either: see [`same_locals`] and
//! [`pair_locals`].

use std::collections::{HashMap, HashSet};

use svxprobe_model::{Design, NodeId, NodeKind};

use crate::genblk::{is_genblock, GenblkFallback};

/// The number of a block segment with this prefix: `unnamedblk12` → 12.
fn number(seg: &str, prefix: &str) -> Option<u64> {
    let digits = seg.strip_prefix(prefix)?;
    let numeric = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    numeric.then(|| digits.parse().ok())?
}

/// True for a block that Verilator adds itself, e.g. around a `repeat`: `unnamedblk1_3`.
/// It is numbered apart from the design's own.
fn is_added_block(seg: &str) -> bool {
    seg.strip_prefix("unnamedblk")
        .and_then(|numbers| numbers.split_once('_'))
        .is_some_and(|(step, n)| step.parse::<u64>().is_ok() && n.parse::<u64>().is_ok())
}

fn is_trace_block(seg: &str) -> bool {
    number(seg, "unnamedblk").is_some() || is_added_block(seg)
}

/// A block in the `else` clause of an assertion. Verilator numbers it before the blocks
/// of the pass clause, against the source order.
fn is_else_block(seg: &str) -> bool {
    number(seg, "$else").is_some()
}

fn is_model_block(seg: &str) -> bool {
    number(seg, "$blk").is_some() || is_else_block(seg)
}

/// True if a trace path leads through an unnamed procedural block.
pub(crate) fn in_block(path: &str) -> bool {
    path.split('.').any(is_trace_block)
}

/// The part of a trace path before its first unnamed block.
fn before_blocks(path: &str) -> &str {
    let mut end = 0;
    for seg in path.split('.') {
        if is_trace_block(seg) {
            return path[..end].trim_end_matches('.');
        }
        end += seg.len() + 1;
    }
    path
}

/// The innermost unnamed generate level around the blocks of a trace path.
pub(crate) fn generate_scope(path: &str) -> Option<&str> {
    let around = before_blocks(path);
    if around.len() == path.len() {
        return None;
    }
    scopes_outwards(around).find(|scope| is_genblock(scope.rsplit('.').next().unwrap_or(scope)))
}

/// `a.b.c`, `a.b`, `a`.
fn scopes_outwards(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(path), |p| p.rsplit_once('.').map(|(up, _)| up))
}

/// The scope that declares a local, and the path below it without unnamed blocks: the
/// labels around the local and its name.
type Key<'a> = (&'a str, String);

/// `below`, the path of a local below its scope, without unnamed blocks.
fn labels(below: &str, is_block: fn(&str) -> bool) -> String {
    let named: Vec<&str> = below.split('.').filter(|seg| !is_block(seg)).collect();
    named.join(".")
}

/// True if the traced locals of one [`Key`], sorted by their block numbers, are known to
/// be the modelled ones, which are in source order.
fn same_locals(traced: &[&str], modelled: &[&str]) -> bool {
    if traced.len() != modelled.len() {
        return false;
    }
    if traced.len() < 2 {
        return true;
    }
    let unordered = |pair: &[&str]| {
        // A block's own local comes before those of the blocks in it. One in a named
        // block may not: that can follow an unnamed one with a higher number.
        let (first, second) = (block_numbers(pair[0]), block_numbers(pair[1]));
        second.starts_with(&first) && !declared_in_unnamed(pair[0])
    };
    !modelled
        .iter()
        .any(|path| path.split('.').any(is_else_block))
        && !traced.iter().any(|path| in_added_block(path))
        && !traced.windows(2).any(unordered)
}

/// The numbers of the design's own unnamed blocks around a traced local.
fn block_numbers(path: &str) -> Vec<u64> {
    path.split('.')
        .filter_map(|seg| number(seg, "unnamedblk"))
        .collect()
}

/// True if the innermost block around a traced local is an unnamed one.
fn declared_in_unnamed(path: &str) -> bool {
    path.rsplit('.').nth(1).is_some_and(is_trace_block)
}

/// True if the innermost unnamed block around a traced local is one Verilator added.
fn in_added_block(path: &str) -> bool {
    path.rsplit('.')
        .find(|seg| is_trace_block(seg))
        .is_some_and(is_added_block)
}

/// The keys a traced local could have in the model, the one it is written with first.
fn keys<'d>(
    design: &'d Design,
    genblk: &[&'d str],
    generate_scope: Option<&str>,
    path: &str,
) -> Vec<Key<'d>> {
    let key = |around: &str, below: &str| -> Option<Key<'d>> {
        // A named block is no node, so the innermost node is the declaring scope.
        let scope = scopes_outwards(around).find_map(|p| scope_node(design, p))?;
        let rest = format!("{around}{below}");
        let rest = rest[scope.len()..].trim_start_matches('.');
        Some((scope, labels(rest, is_trace_block)))
    };
    let around = before_blocks(path);
    let mut keys: Vec<Key> = key(around, &path[around.len()..]).into_iter().collect();
    if let Some(written) = generate_scope {
        // The simulator may have added a generate level, or left one out.
        for scope in genblk {
            keys.extend(key(
                &format!("{scope}{}", &around[written.len()..]),
                &path[around.len()..],
            ));
        }
    }
    keys
}

/// The model's path of the instance, generate block or interface at `path`.
fn scope_node<'d>(design: &'d Design, path: &str) -> Option<&'d str> {
    let ids = design.nodes_at_path(path).iter();
    let mut nodes = ids.filter_map(|&id| design.node(id));
    nodes
        .find(|n| {
            matches!(
                n.kind,
                NodeKind::Instance | NodeKind::GenBlock | NodeKind::Interface
            )
        })
        .map(|n| n.path.as_str())
}

/// Trace path → the model path of the local it stands for.
///
/// `traced` holds the paths through an unnamed block that the model does not have as
/// written, `taken` the nodes that the trace names exactly.
pub(crate) fn pair_locals<'d>(
    design: &'d Design,
    traced: &HashSet<&str>,
    genblk: &GenblkFallback<'d>,
    taken: &HashSet<NodeId>,
) -> HashMap<String, &'d str> {
    if traced.is_empty() {
        return HashMap::new();
    }
    let mut scopes: HashMap<&str, Vec<&'d str>> = HashMap::new();
    let traced: Vec<(&str, Vec<Key<'d>>)> = traced
        .iter()
        .map(|&path| {
            let written = generate_scope(path);
            let others = written.map_or(&[][..], |s| {
                scopes.entry(s).or_insert_with(|| genblk.scopes(s))
            });
            (path, keys(design, others, written, path))
        })
        .collect();

    // A design with such a name of its own: its block, or a struct, would look like
    // Verilator's.
    if design.nodes().iter().any(|node| in_block(&node.path)) {
        return HashMap::new();
    }

    let scopes: HashSet<&str> = traced.iter().flat_map(|(_, k)| k).map(|k| k.0).collect();
    let mut modelled: HashMap<Key<'d>, Vec<&'d str>> = HashMap::new();
    for node in design.nodes() {
        if !matches!(
            node.kind,
            NodeKind::Var | NodeKind::Memory | NodeKind::Param
        ) {
            continue;
        }
        let Some(scope) = node.parent.and_then(|id| design.node(id)) else {
            continue;
        };
        let scope = scope.path.as_str();
        let below = node.path.strip_prefix(scope);
        let Some(below) = below.and_then(|p| p.strip_prefix('.')) else {
            continue;
        };
        // The scope's own signals are in no block.
        if below.contains('.') && scopes.contains(scope) && !taken.contains(&node.id) {
            let key = (scope, labels(below, is_model_block));
            modelled.entry(key).or_default().push(&node.path);
        }
    }

    let written: HashSet<&Key> = traced.iter().filter_map(|(_, keys)| keys.first()).collect();
    let mut found: HashMap<&Key, Vec<&str>> = HashMap::new();
    let mut doubtful: HashSet<&Key> = HashSet::new();
    for (path, keys) in &traced {
        // `s.a` can be a member of a local struct `s`, which the model does not list.
        let in_struct = keys.iter().any(|(scope, labels)| {
            let mut outer = scopes_outwards(labels).skip(1);
            outer.any(|labels| modelled.contains_key(&(*scope, labels.to_string())))
        });
        if in_struct {
            doubtful.extend(keys);
        }
        let mut hits = keys.iter().filter(|key| modelled.contains_key(*key));
        let Some(hit) = hits.next() else {
            continue;
        };
        // If the simulator added a generate level, this is the local of another scope.
        // Not if it traces those scopes' own under their own paths.
        let mut others = hits.peekable();
        let certain = others.peek().is_none() || *hit == keys[0];
        if certain && others.all(|other| written.contains(other)) {
            found.entry(hit).or_default().push(path);
        }
    }

    let mut pairs = HashMap::new();
    for (key, mut traced) in found {
        let modelled = &modelled[key];
        traced.sort_by_cached_key(|path| block_numbers(path));
        if !doubtful.contains(key) && same_locals(&traced, modelled) {
            let same = traced.iter().zip(modelled);
            pairs.extend(same.map(|(traced, modelled)| (traced.to_string(), *modelled)));
        }
    }
    pairs
}
