//! Looking a trace path up in the model.
//!
//! The model writes an escaped identifier as SystemVerilog does, `\bus.valid `. A trace has
//! the bare name, `bus.valid`, and nothing in it tells the dot in a name from one between
//! two levels. So a path the model does not have as written is compared, as a whole, with
//! the model paths without their escapes (#358).

use std::collections::HashMap;

use svxprobe_model::{Design, NodeId, NodeKind};

use crate::{is_parameter_path, pick_node};

/// `path` as a trace writes it, `None` if no name in it is escaped.
pub(crate) fn unescape(path: &str) -> Option<String> {
    // The first `\` starts a name, which ends at the space. It may hold more of them.
    let (mut plain, mut rest) = (String::new(), path);
    while let Some((before, name)) = rest.split_once('\\') {
        let (name, after) = name.split_once(' ')?;
        plain.push_str(before);
        plain.push_str(name);
        rest = after;
    }
    (rest.len() < path.len()).then(|| plain + rest)
}

pub(crate) struct Names<'d> {
    design: &'d Design,
    /// Unescaped path → the model path, `None` if several have that text.
    escaped: HashMap<String, Option<&'d str>>,
}

impl<'d> Names<'d> {
    pub(crate) fn new(design: &'d Design) -> Self {
        let mut escaped: HashMap<String, Option<&str>> = HashMap::new();
        for node in design.nodes() {
            if let Some(plain) = unescape(node.path()) {
                let path = escaped.entry(plain).or_insert(Some(node.path()));
                if *path != Some(node.path()) {
                    *path = None;
                }
            }
        }
        Self { design, escaped }
    }

    /// What `accept` finds at the path as written, else at the escaped path with that text.
    fn find<T>(&self, path: &str, accept: impl Fn(&str) -> Option<T>) -> Option<T> {
        accept(path).or_else(|| accept((*self.escaped.get(path)?)?))
    }

    /// True if the model has any node at `path`.
    pub(crate) fn contains(&self, path: &str) -> bool {
        self.find(path, |p| self.design.nodes_at_path(p).first())
            .is_some()
    }

    pub(crate) fn signal(&self, path: &str) -> Option<NodeId> {
        self.find(path, |p| pick_node(self.design, p))
    }

    pub(crate) fn is_parameter(&self, path: &str) -> bool {
        self.find(path, |p| is_parameter_path(self.design, p).then_some(()))
            .is_some()
    }

    pub(crate) fn interface(&self, path: &str) -> Option<NodeId> {
        let kind = |id| self.design.node(id).map(|n| n.kind());
        self.find(path, |p| {
            let mut ids = self.design.nodes_at_path(p).iter().copied();
            ids.find(|&id| kind(id) == Some(NodeKind::Interface))
        })
    }
}
