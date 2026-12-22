//! Anchor auto-detection.
//!
//! The trace names the DUT by its *instance* name (e.g. `dut`), not the design
//! module name (`picorv32_soc`), and wraps it in a testbench + simulator top
//! (`TOP.tb.dut`). We can't hard-code that prefix, so we detect it: count, for every
//! candidate scope prefix, the signals that resolve to a real canonical path when it
//! is rebased to the design top, and pick the prefix with the most.

use std::collections::HashMap;

use svxprobe_model::Design;
use svxprobe_wave::WaveVar;

use crate::block::in_block;
use crate::names::Names;

/// Maximum anchor depth to consider (TB wrappers are rarely deeper).
const MAX_ANCHOR_DEPTH: usize = 6;

/// A candidate anchor: the first `depth` segments of the trace path `name`.
struct Prefix<'a> {
    name: &'a str,
    depth: usize,
    score: usize,
}

/// Detect the DUT anchor (leading trace scope segments) maximizing matches.
///
/// Returns the segments to strip, e.g. `["TOP","tb","dut"]`. Falls back to an
/// empty anchor (design at trace root) if nothing scores better.
pub fn detect_anchor(design: &Design, signals: &[WaveVar], design_top: &str) -> Vec<String> {
    detect(&Names::new(design), signals, design_top)
}

pub(crate) fn detect(names: &Names, signals: &[WaveVar], design_top: &str) -> Vec<String> {
    // The candidates in the order the trace first names them, and the tree they form:
    // (parent, segment) → child. One walk down the tree per signal finds every
    // candidate it counts for, so the cost does not grow with signals times scopes.
    let mut prefixes = vec![Prefix {
        name: "",
        depth: 0,
        score: 0,
    }];
    let mut children: HashMap<(usize, &str), usize> = HashMap::new();
    let mut path = String::new();
    for s in signals {
        let mut at = 0;
        let mut below = s.full_name.as_str();
        loop {
            if !s.is_parameter && resolves(names, design_top, below, &mut path) {
                prefixes[at].score += 1;
            }
            let depth = prefixes[at].depth + 1;
            // A signal needs at least one segment beyond the anchor (the var name).
            let Some((seg, rest)) = below.split_once('.') else {
                break;
            };
            // The DUT is a module instance, so it is never inside a procedural block. Its
            // locals resolve under no prefix, and an array of them could outvote the DUT.
            if depth > MAX_ANCHOR_DEPTH || in_block(seg) {
                break;
            }
            at = *children.entry((at, seg)).or_insert_with(|| {
                prefixes.push(Prefix {
                    name: &s.full_name,
                    depth,
                    score: 0,
                });
                prefixes.len() - 1
            });
            below = rest;
        }
    }

    // Prefer a higher score; tie-break on the longer (more specific) prefix, then on the
    // one seen first. Never iterate `children` for this: its order is random.
    let mut best = &prefixes[0];
    for p in &prefixes {
        if p.score > 0 && (p.score, p.depth) > (best.score, best.depth) {
            best = p;
        }
    }
    let segs = best.name.split('.').take(best.depth);
    segs.map(str::to_string).collect()
}

/// True if a trace path `below` some prefix is a real canonical path once rebased to the
/// design top. A signal seen through an interface port does not count. `path` is a buffer
/// to reuse.
fn resolves(names: &Names, design_top: &str, below: &str, path: &mut String) -> bool {
    path.clear();
    path.push_str(design_top);
    for seg in below.split('.') {
        // Skip pure array-element segments so the array node still matches.
        if seg.starts_with('[') && seg.ends_with(']') {
            continue;
        }
        path.push('.');
        path.push_str(seg);
    }
    names.contains(path)
}
