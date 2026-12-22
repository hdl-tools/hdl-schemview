//! A design hands out views into an archive (#237). They must say what the JSON says.

use std::collections::BTreeSet;
use std::path::PathBuf;

use svxprobe_model::{Design, Document, Edge, FileEntry, NameRef, Node};

#[test]
fn views_say_what_the_model_document_says() {
    let mut present = BTreeSet::new();
    let mut note = |field, is_some: bool| {
        if is_some {
            present.insert(field);
        }
    };
    for fixture in ["gen_loops", "hls_min", "macro_calls", "picorv32_soc"] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures")
            .join(fixture)
            .join("golden/hierarchy.json");
        let bytes = std::fs::read(path).unwrap();
        let mut doc: Document = serde_json::from_slice(&bytes).unwrap();
        doc.nodes[0].enable = Some("no fixture has a latch".into());
        let design = Design::from_document(doc.clone());

        assert_eq!(design.top(), doc.design);
        assert_eq!(design.nodes().len(), doc.nodes.len());
        assert_eq!(design.edges().len(), doc.edges.len());
        assert_eq!(design.files().len(), doc.files.len());

        // Every field is named, so that a new one can't be forgotten here.
        for (view, node) in design.nodes().zip(&doc.nodes) {
            #[rustfmt::skip]
            let Node {
                id, kind, name, path, parent, children, def_name, def_range, inst_range,
                type_, bit_width, const_value, dir, modport, members, reset, enable,
                mem_depth, init_source, op,
                symbol_key: _, drivers: _, loads: _, // not in the archive
            } = node;
            assert_eq!(view.id(), *id);
            assert_eq!(view.kind(), *kind, "{path}");
            assert_eq!(view.name(), name);
            assert_eq!(view.path(), path);
            assert_eq!(view.parent(), *parent, "{path}");
            assert!(view.children().iter().eq(children.iter().copied()));
            assert_eq!(view.children().len(), children.len());
            assert_eq!(view.children().is_empty(), children.is_empty());
            assert_eq!(view.def_range(), *def_range, "{path}");
            assert_eq!(view.inst_range(), *inst_range, "{path}");
            assert_eq!(view.bit_width(), *bit_width, "{path}");
            assert_eq!(view.dir(), *dir, "{path}");
            assert_eq!(view.mem_depth(), *mem_depth, "{path}");
            let of_node = members.iter().flatten().map(|m| (m.name.as_str(), m.dir));
            let of_view = view.members().map(|m| (m.name, m.dir));
            assert!(of_view.eq(of_node), "{path}");
            for (field, view, text) in [
                ("def_name", view.def_name(), def_name),
                ("type", view.type_(), type_),
                ("const_value", view.const_value(), const_value),
                ("modport", view.modport(), modport),
                ("reset", view.reset(), reset),
                ("enable", view.enable(), enable),
                ("init_source", view.init_source(), init_source),
                ("op", view.op(), op),
            ] {
                assert_eq!(view, text.as_deref(), "{field} of {path}");
                note(field, text.is_some());
            }
            note("parent", parent.is_some());
            note("def_range", def_range.is_some());
            note("inst_range", inst_range.is_some());
            note("bit_width", bit_width.is_some());
            note("dir", dir.is_some());
            note("mem_depth", mem_depth.is_some());
            note("members", members.is_some());
        }
        for (view, edge) in design.edges().zip(&doc.edges) {
            #[rustfmt::skip]
            let Edge { id, port, endpoint, dir, select, mem_port, mux_port } = edge;
            assert_eq!(
                (view.id, view.port, view.endpoint, view.dir, view.select),
                (*id, *port, *endpoint, *dir, select.as_deref())
            );
            assert_eq!((view.mem_port, view.mux_port), (*mem_port, *mux_port));
            note("select", select.is_some());
            note("mem_port", mem_port.is_some());
            note("mux_port", mux_port.is_some());
        }
        for (view, file) in design.files().zip(&doc.files) {
            let FileEntry { id, path, language } = file;
            assert_eq!((view.id, view.path), (*id, path.as_str()));
            assert_eq!(view.language, language.as_deref());
            note("language", language.is_some());
        }
        for file in &doc.files {
            let of_file = doc.name_refs.iter().filter(|r| r.file == file.id);
            let mut views = design.name_refs_in_file(file.id);
            for r in of_file {
                #[rustfmt::skip]
                let NameRef { file, line, col, offset, len, class, rel } = r;
                let view = views.next().expect("as many views as spans");
                assert_eq!(
                    (view.file, view.line, view.col, view.offset, view.len),
                    (*file, *line, *col, *offset, *len)
                );
                assert_eq!((view.class, view.rel), (*class, rel.as_str()));
                note("name_refs", true);
            }
            assert_eq!(views.next(), None);
        }
        for (type_, table) in &doc.enums {
            let view = design.enum_for_type(type_).expect("an enum table");
            assert_eq!(format!("{view:?}"), format!("{table:?}"));
            note("enums", true);
        }
        for m in &doc.source_map {
            let at = |r: svxprobe_model::Range| (r.file, r.start.offset as usize);
            let (file, offset) = at(m.generated);
            assert_eq!(design.mapped_from_gen(file, offset), Some(m.source));
            note("source_map", true);
        }
    }
    // What no fixture has would have been compared as `None` only.
    #[rustfmt::skip]
    let all = BTreeSet::from([
        "bit_width", "const_value", "def_name", "def_range", "dir", "enable", "enums",
        "init_source", "inst_range", "language", "mem_depth", "mem_port", "members",
        "modport", "mux_port", "name_refs", "op", "parent", "reset", "select",
        "source_map", "type",
    ]);
    assert_eq!(present, all);
}
