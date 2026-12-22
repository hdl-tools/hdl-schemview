//! Signals seen through an interface port (#341).
//!
//! A trace repeats the members of an interface under every port it is connected to, by the
//! port's name: `u.b.valid` for `ifs.valid` after `cons u(.b(ifs))`. The model has the
//! members once, in the interface instance, and an edge from each port to that instance. A
//! port without such an edge leads nowhere, and its signals stay unmatched.

use std::borrow::Cow;
use std::collections::HashMap;

use svxprobe_model::{Design, NodeId, NodeKind};

use crate::names::{unescape, Names};

/// Interface port → the path, as a trace writes it, of the interface it is connected to.
pub(crate) struct InterfacePorts<'d>(HashMap<NodeId, Cow<'d, str>>);

impl<'d> InterfacePorts<'d> {
    pub(crate) fn new(design: &'d Design) -> Self {
        let interface = |id| {
            let node = design.node(id)?;
            (node.kind == NodeKind::Interface).then_some(node)
        };
        let ports = design.edges().iter().filter_map(|e| {
            let (port, end) = (interface(e.port)?, interface(e.endpoint)?);
            let path = unescape(&end.path).map_or(Cow::Borrowed(&*end.path), Cow::Owned);
            Some((port.id, path))
        });
        Self(ports.collect())
    }

    /// `path` with every interface port on it replaced by its interface, `None` if there is
    /// no port on it.
    pub(crate) fn follow(&self, names: &Names, path: &str) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let mut path = Cow::Borrowed(path);
        let mut from = 0;
        while let Some(dot) = path[from..].find('.') {
            let mut end = from + dot;
            let port = names.interface(&path[..end]);
            if let Some(target) = port.and_then(|id| self.0.get(&id)) {
                path = Cow::Owned(format!("{target}{}", &path[end..]));
                end = target.len();
            }
            from = end + 1;
        }
        match path {
            Cow::Owned(path) => Some(path),
            Cow::Borrowed(_) => None,
        }
    }
}
