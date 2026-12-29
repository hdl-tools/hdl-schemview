//! Realistic synthetic elaborated-model generator (#419).
//!
//! Unlike the uniform tree in `crate::generate`, this profile models the
//! structural shapes that drive real-world SoC performance cliffs:
//!
//! 1. **Dense structural crossbar (`soc_top.u_xbar`)**: many boundary ports,
//!    hundreds of child instances (`xbar_port`) each with internal logic, and a
//!    high-fanout constant tie-off net — exercising `scope_graph_with`'s
//!    `boundary_of`, `cand` seeding, and `net_tie`.
//! 2. **Dense `--gate-level` leaf (`soc_top.u_alu`)**: `Comb`/`Assign` blocks
//!    dissolved into thousands of gate/mux/const/concat primitives plus a
//!    `Memory` with typed `MemPort` edges — exercising `Projection::GateLevel`.
//! 3. **Heavily reused `GenBlock` tile array (`soc_top.u_tiles`)**: hundreds of
//!    instances sharing identical `(file, def_range)` spans in `tile_unit.sv` —
//!    exercising `src_index` interval pile-up and `CrossProbe::from_source`.
//! 4. **Multi-file `--name-refs` and realistic subsystem paths**: 16 source
//!    files, realistic dotted paths, `def_name`/`type_`/`bit_width`, and sorted
//!    `NameRef` records across all files.

use crate::rng::SplitMix64;
use svxprobe_model::{
    Dir, Document, Edge, FileEntry, Generator, Location, MemPort, MuxPort, NameClass, NameRef,
    Node, NodeId, NodeKind, Range,
};

/// Knobs for the realistic profile. Deterministic for a given `seed`.
#[derive(Debug, Clone, Copy)]
pub struct RealisticConfig {
    pub xbar_boundary_ports: usize,
    pub xbar_instances: usize,
    pub xbar_internal_vars: usize,
    pub alu_comb_blocks: usize,
    pub alu_gates_per_block: usize,
    pub tile_copies: usize,
    pub tile_gates: usize,
    pub subsystems: usize,
    pub sub_clusters: usize,
    pub sub_leaf_vars: usize,
    pub name_refs_per_file: usize,
    pub seed: u64,
}

impl RealisticConfig {
    /// Small config for fast `cargo test --all` guardrails (<100 ms).
    pub fn small() -> Self {
        Self {
            xbar_boundary_ports: 16,
            xbar_instances: 12,
            xbar_internal_vars: 8,
            alu_comb_blocks: 4,
            alu_gates_per_block: 16,
            tile_copies: 16,
            tile_gates: 8,
            subsystems: 2,
            sub_clusters: 2,
            sub_leaf_vars: 8,
            name_refs_per_file: 64,
            seed: 0x50C0_0419,
        }
    }

    /// Default benchmark scale (~90K–110K nodes, ~160K+ edges, ~128K name_refs).
    pub fn default_scale() -> Self {
        Self {
            xbar_boundary_ports: 128,
            xbar_instances: 200,
            xbar_internal_vars: 32,
            alu_comb_blocks: 64,
            alu_gates_per_block: 80,
            tile_copies: 256,
            tile_gates: 32,
            subsystems: 12,
            sub_clusters: 16,
            sub_leaf_vars: 24,
            name_refs_per_file: 8_000,
            seed: 0x50C0_0419,
        }
    }
}

/// Generated realistic document plus handles for targeted tests and scenarios.
pub struct Realistic {
    pub doc: Document,
    pub dense_struct_scope: String,
    pub dense_gate_scope: String,
    pub reused_probe_source: (u32, usize),
    pub clock_net: NodeId,
    pub clock_fanout: usize,
}

struct RBuilder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    name_refs: Vec<NameRef>,
    rng: SplitMix64,
    file_off: Vec<u32>,
}

impl RBuilder {
    fn new(seed: u64, num_files: usize) -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            name_refs: Vec::new(),
            rng: SplitMix64::new(seed),
            file_off: vec![16; num_files],
        }
    }

    fn alloc_range(&mut self, file: u32, len: u32) -> Range {
        let lo = self.file_off[file as usize];
        self.file_off[file as usize] = lo + len + 4;
        make_range(file, lo, lo + len)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_raw(
        &mut self,
        kind: NodeKind,
        name: &str,
        path: String,
        parent: Option<NodeId>,
        dir: Option<Dir>,
        def_name: Option<&str>,
        type_: Option<&str>,
        bit_width: Option<u64>,
        def_range: Option<Range>,
    ) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(Node {
            id,
            kind,
            name: name.to_string(),
            path: path.clone(),
            parent,
            children: Vec::new(),
            symbol_key: path,
            def_name: def_name.map(str::to_string),
            def_range,
            inst_range: None,
            type_: type_.map(str::to_string),
            bit_width,
            dir,
            const_value: None,
            modport: None,
            members: None,
            reset: None,
            enable: None,
            mem_depth: None,
            init_source: None,
            op: None,
            drivers: Vec::new(),
            loads: Vec::new(),
        });
        if let Some(p) = parent {
            self.nodes[p as usize].children.push(id);
        }
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn push_port_pair(
        &mut self,
        parent: NodeId,
        base: &str,
        name: &str,
        dir: Dir,
        type_: &str,
        bit_width: Option<u64>,
        range: Range,
    ) -> (NodeId, NodeId) {
        let path = format!("{base}.{name}");
        let port = self.push_raw(
            NodeKind::Port,
            name,
            path.clone(),
            Some(parent),
            Some(dir),
            None,
            Some(type_),
            bit_width,
            Some(range),
        );
        let net = self.push_raw(
            NodeKind::Net,
            name,
            path,
            Some(parent),
            None,
            None,
            Some(type_),
            bit_width,
            Some(range),
        );
        (port, net)
    }

    fn edge(&mut self, port: NodeId, endpoint: NodeId, dir: Dir) {
        let id = self.edges.len() as u32;
        self.edges.push(Edge {
            id,
            port,
            endpoint,
            dir,
            select: None,
            mem_port: None,
            mux_port: None,
        });
    }

    fn edge_mux(&mut self, port: NodeId, endpoint: NodeId, dir: Dir, mux_port: MuxPort) {
        let id = self.edges.len() as u32;
        self.edges.push(Edge {
            id,
            port,
            endpoint,
            dir,
            select: None,
            mem_port: None,
            mux_port: Some(mux_port),
        });
    }

    fn edge_mem(&mut self, port: NodeId, endpoint: NodeId, dir: Dir, mem_port: MemPort) {
        let id = self.edges.len() as u32;
        self.edges.push(Edge {
            id,
            port,
            endpoint,
            dir,
            select: None,
            mem_port: Some(mem_port),
            mux_port: None,
        });
    }
}

fn make_range(file: u32, lo: u32, hi: u32) -> Range {
    let line = (lo / 64) + 1;
    let col = (lo % 64) + 1;
    let end_line = (hi / 64) + 1;
    let end_col = (hi % 64) + 1;
    Range {
        file,
        start: Location {
            line,
            col,
            offset: lo,
        },
        end: Location {
            line: end_line,
            col: end_col,
            offset: hi,
        },
    }
}

/// Emit a chain of gate primitives inside a `Comb` block, reading from `inputs`
/// and driving `out_sig`.
#[allow(clippy::too_many_arguments)]
fn emit_gate_chain(
    b: &mut RBuilder,
    comb_id: NodeId,
    comb_path: &str,
    inputs: &[NodeId],
    out_sig: NodeId,
    gate_count: usize,
    file: u32,
    shared_ranges: Option<&[Range]>,
) {
    if gate_count == 0 || inputs.is_empty() {
        return;
    }
    let mut prev = inputs[0];
    let mut const_emitted = false;
    for g in 0..gate_count {
        let gname = format!("$g{g}");
        let gpath = format!("{comb_path}.{gname}");
        let range = match shared_ranges {
            Some(rs) => rs[g % rs.len()],
            None => b.alloc_range(file, 16),
        };
        let other = inputs[(g + 1) % inputs.len()];
        let sel = inputs[(g + 2) % inputs.len()];
        let kind = match g % 7 {
            0 => NodeKind::And,
            1 => NodeKind::Or,
            2 => NodeKind::Xor,
            3 => NodeKind::Mux,
            4 => NodeKind::Add,
            5 => NodeKind::Cmp,
            _ => NodeKind::Nand,
        };
        let gid = b.push_raw(
            kind,
            &gname,
            gpath.clone(),
            Some(comb_id),
            None,
            None,
            Some("logic[31:0]"),
            Some(32),
            Some(range),
        );
        match kind {
            NodeKind::Add => b.nodes[gid as usize].op = Some("Add".to_string()),
            NodeKind::Cmp => b.nodes[gid as usize].op = Some("LessThan".to_string()),
            _ => {}
        }
        if kind == NodeKind::Mux {
            b.edge_mux(gid, sel, Dir::In, MuxPort::Sel);
            b.edge_mux(gid, prev, Dir::In, MuxPort::D0);
            if !const_emitted && g % 14 == 3 {
                const_emitted = true;
                let cname = format!("$c{g}");
                let cid = b.push_raw(
                    NodeKind::Const,
                    &cname,
                    format!("{comb_path}.{cname}"),
                    Some(comb_id),
                    None,
                    None,
                    Some("logic[31:0]"),
                    Some(32),
                    Some(range),
                );
                b.nodes[cid as usize].const_value = Some("32'h0000_0001".to_string());
                b.edge_mux(gid, cid, Dir::In, MuxPort::D1);
            } else {
                b.edge_mux(gid, other, Dir::In, MuxPort::D1);
            }
        } else {
            b.edge(gid, prev, Dir::In);
            b.edge(gid, other, Dir::In);
        }
        prev = gid;
    }
    b.edge(prev, out_sig, Dir::Out);
}

/// Generate a valid realistic synthetic [`Document`] with `--gate-level` and
/// `--name-refs` populated.
pub fn generate_realistic(cfg: &RealisticConfig) -> Realistic {
    // 0: soc_top, 1: axi_crossbar, 2: alu_datapath, 3: tile_unit, 4..: subsystems.
    let num_files = 4 + cfg.subsystems.max(1);
    let mut files = Vec::with_capacity(num_files);
    files.push(FileEntry {
        id: 0,
        path: "rtl/soc/soc_top.sv".to_string(),
        language: Some("systemverilog".to_string()),
    });
    files.push(FileEntry {
        id: 1,
        path: "rtl/xbar/axi_crossbar.sv".to_string(),
        language: Some("systemverilog".to_string()),
    });
    files.push(FileEntry {
        id: 2,
        path: "rtl/core/alu_datapath.sv".to_string(),
        language: Some("systemverilog".to_string()),
    });
    files.push(FileEntry {
        id: 3,
        path: "rtl/tile/tile_unit.sv".to_string(),
        language: Some("systemverilog".to_string()),
    });
    for s in 0..cfg.subsystems.max(1) {
        files.push(FileEntry {
            id: (4 + s) as u32,
            path: format!("rtl/sub/subsystem_{s:02}.sv"),
            language: Some("systemverilog".to_string()),
        });
    }

    let mut b = RBuilder::new(cfg.seed, num_files);

    let root_range = b.alloc_range(0, 200);
    let root = b.push_raw(
        NodeKind::Instance,
        "soc_top",
        "soc_top".to_string(),
        None,
        None,
        Some("soc_top"),
        None,
        None,
        Some(root_range),
    );
    let clk_range = b.alloc_range(0, 12);
    let clock_net = b.push_raw(
        NodeKind::Net,
        "clk",
        "soc_top.clk".to_string(),
        Some(root),
        None,
        None,
        Some("logic"),
        None,
        Some(clk_range),
    );
    let rst_range = b.alloc_range(0, 12);
    let rst_net = b.push_raw(
        NodeKind::Net,
        "rst_n",
        "soc_top.rst_n".to_string(),
        Some(root),
        None,
        None,
        Some("logic"),
        None,
        Some(rst_range),
    );

    // -------------------------------------------------------------------------
    // 1. Dense structural crossbar: soc_top.u_xbar (file 1)
    // -------------------------------------------------------------------------
    let xbar_path = "soc_top.u_xbar".to_string();
    let xbar_range = b.alloc_range(1, 256);
    let xbar = b.push_raw(
        NodeKind::Instance,
        "u_xbar",
        xbar_path.clone(),
        Some(root),
        None,
        Some("axi_crossbar"),
        None,
        None,
        Some(xbar_range),
    );
    let mut xbar_bus_nets = Vec::with_capacity(cfg.xbar_boundary_ports);
    for p in 0..cfg.xbar_boundary_ports {
        let dir = if p % 2 == 0 { Dir::In } else { Dir::Out };
        let r = b.alloc_range(1, 16);
        let (_, backing_net) = b.push_port_pair(
            xbar,
            &xbar_path,
            &format!("axi_port_{p:03}"),
            dir,
            "logic[31:0]",
            Some(32),
            r,
        );
        xbar_bus_nets.push(backing_net);
    }
    let tie_net_range = b.alloc_range(1, 16);
    let tie_net = b.push_raw(
        NodeKind::Net,
        "tie_zero",
        format!("{xbar_path}.tie_zero"),
        Some(xbar),
        None,
        None,
        Some("logic[31:0]"),
        Some(32),
        Some(tie_net_range),
    );
    let tie_assign_range = b.alloc_range(1, 20);
    let tie_assign = b.push_raw(
        NodeKind::Assign,
        "assign_tie_zero",
        format!("{xbar_path}.assign_tie_zero"),
        Some(xbar),
        None,
        None,
        None,
        None,
        Some(tie_assign_range),
    );
    b.nodes[tie_assign as usize].const_value = Some("32'd0".to_string());
    b.edge(tie_assign, tie_net, Dir::Out);

    for i in 0..cfg.xbar_instances {
        let iname = format!("u_port_{i:03}");
        let ipath = format!("{xbar_path}.{iname}");
        let irange = b.alloc_range(1, 48);
        let inst = b.push_raw(
            NodeKind::Instance,
            &iname,
            ipath.clone(),
            Some(xbar),
            None,
            Some("xbar_port"),
            None,
            None,
            Some(irange),
        );
        // External ports wired to xbar nets + clk + tie_zero.
        let r_clk = b.alloc_range(1, 8);
        let (p_clk, n_clk) = b.push_port_pair(inst, &ipath, "clk", Dir::In, "logic", None, r_clk);
        b.edge(p_clk, clock_net, Dir::In);

        let r_in = b.alloc_range(1, 8);
        let (p_in, n_in) = b.push_port_pair(
            inst,
            &ipath,
            "req_data",
            Dir::In,
            "logic[31:0]",
            Some(32),
            r_in,
        );
        let src_net = xbar_bus_nets[i % xbar_bus_nets.len()];
        b.edge(p_in, src_net, Dir::In);

        let r_tie = b.alloc_range(1, 8);
        let (p_tie, _) = b.push_port_pair(
            inst,
            &ipath,
            "cfg_tie",
            Dir::In,
            "logic[31:0]",
            Some(32),
            r_tie,
        );
        b.edge(p_tie, tie_net, Dir::In);

        let r_out = b.alloc_range(1, 8);
        let (p_out, n_out) = b.push_port_pair(
            inst,
            &ipath,
            "rsp_data",
            Dir::Out,
            "logic[31:0]",
            Some(32),
            r_out,
        );
        let dst_net = xbar_bus_nets[(i + 1) % xbar_bus_nets.len()];
        b.edge(p_out, dst_net, Dir::Out);

        // Internal nodes + internal edges inside each child instance (stresses
        // `cand` seeding when inspecting `u_xbar`).
        let mut prev_var = n_in;
        for v in 0..cfg.xbar_internal_vars {
            let vname = format!("stage_reg_{v:02}");
            let vr = b.alloc_range(1, 10);
            let vid = b.push_raw(
                NodeKind::Var,
                &vname,
                format!("{ipath}.{vname}"),
                Some(inst),
                None,
                None,
                Some("logic[31:0]"),
                Some(32),
                Some(vr),
            );
            let fr = b.alloc_range(1, 12);
            let ff = b.push_raw(
                NodeKind::Ff,
                &format!("ff_{v:02}"),
                format!("{ipath}.ff_{v:02}"),
                Some(inst),
                None,
                None,
                Some("clk"),
                None,
                Some(fr),
            );
            b.edge(ff, n_clk, Dir::In);
            b.edge(ff, prev_var, Dir::In);
            b.edge(ff, vid, Dir::Out);
            prev_var = vid;
        }
        let ar = b.alloc_range(1, 12);
        let asg = b.push_raw(
            NodeKind::Assign,
            "assign_rsp",
            format!("{ipath}.assign_rsp"),
            Some(inst),
            None,
            None,
            None,
            None,
            Some(ar),
        );
        b.edge(asg, prev_var, Dir::In);
        b.edge(asg, n_out, Dir::Out);
    }

    // -------------------------------------------------------------------------
    // 2. Dense gate-level leaf: soc_top.u_alu (file 2)
    // -------------------------------------------------------------------------
    let alu_path = "soc_top.u_alu".to_string();
    let alu_range = b.alloc_range(2, 256);
    let alu = b.push_raw(
        NodeKind::Instance,
        "u_alu",
        alu_path.clone(),
        Some(root),
        None,
        Some("alu_datapath"),
        None,
        None,
        Some(alu_range),
    );
    let mut alu_sigs = Vec::new();
    for p in 0..16 {
        let dir = if p < 12 { Dir::In } else { Dir::Out };
        let r = b.alloc_range(2, 12);
        let (_, net) = b.push_port_pair(
            alu,
            &alu_path,
            &format!("op_bus_{p:02}"),
            dir,
            "logic[31:0]",
            Some(32),
            r,
        );
        alu_sigs.push(net);
    }
    for v in 0..cfg.alu_comb_blocks {
        let r = b.alloc_range(2, 12);
        let vid = b.push_raw(
            NodeKind::Var,
            &format!("pipe_wire_{v:03}"),
            format!("{alu_path}.pipe_wire_{v:03}"),
            Some(alu),
            None,
            None,
            Some("logic[31:0]"),
            Some(32),
            Some(r),
        );
        alu_sigs.push(vid);
    }
    // Memory glyph with typed MemPort edges.
    let mem_range = b.alloc_range(2, 24);
    let mem = b.push_raw(
        NodeKind::Memory,
        "rf_ram",
        format!("{alu_path}.rf_ram"),
        Some(alu),
        None,
        None,
        Some("logic[31:0]$[0:255]"),
        Some(32),
        Some(mem_range),
    );
    b.nodes[mem as usize].mem_depth = Some(256);
    b.edge_mem(mem, alu_sigs[0], Dir::In, MemPort::Addr);
    b.edge_mem(mem, alu_sigs[1], Dir::In, MemPort::Din);
    b.edge_mem(mem, alu_sigs[2], Dir::Out, MemPort::Dout);

    for c in 0..cfg.alu_comb_blocks {
        let cname = format!("comb_stage_{c:03}");
        let cpath = format!("{alu_path}.{cname}");
        let cr = b.alloc_range(2, 32);
        let comb = b.push_raw(
            NodeKind::Comb,
            &cname,
            cpath.clone(),
            Some(alu),
            None,
            None,
            None,
            None,
            Some(cr),
        );
        let out_sig = alu_sigs[16 + c];
        let in0 = alu_sigs[c % 16];
        let in1 = alu_sigs[(c + 1) % 16];
        let in2 = alu_sigs[(c + 2) % 16];
        b.edge(comb, in0, Dir::In);
        b.edge(comb, in1, Dir::In);
        b.edge(comb, in2, Dir::In);
        b.edge(comb, out_sig, Dir::Out);
        emit_gate_chain(
            &mut b,
            comb,
            &cpath,
            &[in0, in1, in2],
            out_sig,
            cfg.alu_gates_per_block,
            2,
            None,
        );
    }

    // -------------------------------------------------------------------------
    // 3. Reused GenBlock tile array: soc_top.u_tiles.g_tile[0..N].u_tile (file 3)
    // -------------------------------------------------------------------------
    let tiles_path = "soc_top.u_tiles".to_string();
    let tiles_range = b.alloc_range(3, 64);
    let tiles = b.push_raw(
        NodeKind::Instance,
        "u_tiles",
        tiles_path.clone(),
        Some(root),
        None,
        Some("tile_array"),
        None,
        None,
        Some(tiles_range),
    );
    // Shared template source spans in file 3 — every tile copy reuses these
    // exact spans so `src_index` exhibits real module-reuse overlap.
    let tpl_gen_range = make_range(3, 128, 384);
    let tpl_inst_range = make_range(3, 140, 360);
    let tpl_data_range = make_range(3, 160, 176);
    let tpl_comb_range = make_range(3, 200, 320);
    let tpl_ff_range = make_range(3, 330, 355);
    let tpl_gate_ranges: Vec<Range> = (0..8)
        .map(|g| make_range(3, 210 + (g as u32) * 12, 220 + (g as u32) * 12))
        .collect();
    // Place a NameRef inside `tpl_comb_range` (outside any gate range, at 202..211)
    // pointing to `tile_data` so `CrossProbe::from_source(3, 203)` hits `resolve_name_ref`
    // across all `tile_copies` instances.
    let reused_probe_offset = 203usize;
    b.name_refs.push(NameRef {
        file: 3,
        line: 4,
        col: 11,
        offset: 202,
        len: 9,
        class: NameClass::Signal,
        rel: "tile_data".to_string(),
    });

    for t in 0..cfg.tile_copies {
        let gname = format!("g_tile[{t}]");
        let gpath = format!("{tiles_path}.{gname}");
        let gb = b.push_raw(
            NodeKind::GenBlock,
            &gname,
            gpath.clone(),
            Some(tiles),
            None,
            None,
            None,
            None,
            Some(tpl_gen_range),
        );
        let tpath = format!("{gpath}.u_tile");
        let tile = b.push_raw(
            NodeKind::Instance,
            "u_tile",
            tpath.clone(),
            Some(gb),
            None,
            Some("tile_unit"),
            None,
            None,
            Some(tpl_inst_range),
        );
        let (p_clk, n_clk) = b.push_port_pair(
            tile,
            &tpath,
            "clk",
            Dir::In,
            "logic",
            None,
            make_range(3, 144, 150),
        );
        b.edge(p_clk, clock_net, Dir::In);

        let td = b.push_raw(
            NodeKind::Var,
            "tile_data",
            format!("{tpath}.tile_data"),
            Some(tile),
            None,
            None,
            Some("logic[31:0]"),
            Some(32),
            Some(tpl_data_range),
        );
        let tq = b.push_raw(
            NodeKind::Var,
            "tile_q",
            format!("{tpath}.tile_q"),
            Some(tile),
            None,
            None,
            Some("logic[31:0]"),
            Some(32),
            Some(make_range(3, 180, 192)),
        );
        let comb_path = format!("{tpath}.comb_tile");
        let comb = b.push_raw(
            NodeKind::Comb,
            "comb_tile",
            comb_path.clone(),
            Some(tile),
            None,
            None,
            None,
            None,
            Some(tpl_comb_range),
        );
        b.edge(comb, td, Dir::In);
        b.edge(comb, tq, Dir::Out);
        emit_gate_chain(
            &mut b,
            comb,
            &comb_path,
            &[td, tq],
            tq,
            cfg.tile_gates,
            3,
            Some(&tpl_gate_ranges),
        );
        let ff = b.push_raw(
            NodeKind::Ff,
            "tile_ff",
            format!("{tpath}.tile_ff"),
            Some(tile),
            None,
            None,
            Some("clk"),
            None,
            Some(tpl_ff_range),
        );
        b.edge(ff, n_clk, Dir::In);
        b.edge(ff, td, Dir::In);
        b.edge(ff, tq, Dir::Out);
    }

    // -------------------------------------------------------------------------
    // 4. Bulk subsystems with realistic long paths + multi-file NameRefs
    // -------------------------------------------------------------------------
    for s in 0..cfg.subsystems {
        let file = (4 + s) as u32;
        let spath = format!("soc_top.u_subsys_{s:02}");
        let sr = b.alloc_range(file, 128);
        let sub = b.push_raw(
            NodeKind::Instance,
            &format!("u_subsys_{s:02}"),
            spath.clone(),
            Some(root),
            None,
            Some("soc_subsystem"),
            None,
            None,
            Some(sr),
        );
        for c in 0..cfg.sub_clusters {
            let cpath = format!("{spath}.u_cluster_{c:02}");
            let cr = b.alloc_range(file, 64);
            let cluster = b.push_raw(
                NodeKind::Instance,
                &format!("u_cluster_{c:02}"),
                cpath.clone(),
                Some(sub),
                None,
                Some("pipe_cluster"),
                None,
                None,
                Some(cr),
            );
            let mut vars = Vec::with_capacity(cfg.sub_leaf_vars);
            for v in 0..cfg.sub_leaf_vars {
                let vname = format!("pipe_stage_bus_{v:02}");
                let vr = b.alloc_range(file, 12);
                let vid = b.push_raw(
                    NodeKind::Var,
                    &vname,
                    format!("{cpath}.{vname}"),
                    Some(cluster),
                    None,
                    None,
                    Some("logic[31:0]"),
                    Some(32),
                    Some(vr),
                );
                vars.push(vid);
            }
            let ff_r = b.alloc_range(file, 20);
            let ff = b.push_raw(
                NodeKind::Ff,
                "cluster_ff",
                format!("{cpath}.cluster_ff"),
                Some(cluster),
                None,
                None,
                Some("clk"),
                None,
                Some(ff_r),
            );
            b.nodes[ff as usize].reset = Some("soc_top.rst_n".to_string());
            b.edge(ff, clock_net, Dir::In);
            b.edge(ff, rst_net, Dir::In);
            for w in vars.windows(2) {
                let dir = if b.rng.next_u64() & 1 == 0 {
                    Dir::Out
                } else {
                    Dir::In
                };
                b.edge(w[0], w[1], dir);
            }
        }
    }

    // Populate realistic NameRefs across every file, sorted by `(file, offset)`.
    let classes = [
        NameClass::Signal,
        NameClass::Port,
        NameClass::Instance,
        NameClass::Param,
        NameClass::Type,
    ];
    for f in 0..num_files as u32 {
        let mut off = 1_024u32;
        for r in 0..cfg.name_refs_per_file {
            let cls = classes[r % classes.len()];
            let rel = match cls {
                NameClass::Signal => format!("pipe_stage_bus_{:02}", r % 24),
                NameClass::Port => format!("axi_port_{:03}", r % 64),
                NameClass::Instance => format!("u_cluster_{:02}", r % 16),
                NameClass::Param => "DATA_WIDTH".to_string(),
                NameClass::Type => "axi_pkg::req_t".to_string(),
                _ => "sig".to_string(),
            };
            b.name_refs.push(NameRef {
                file: f,
                line: (off / 64) + 1,
                col: (off % 64) + 1,
                offset: off,
                len: rel.len() as u32,
                class: cls,
                rel,
            });
            off += 18;
        }
    }
    b.name_refs.sort_by_key(|r| (r.file, r.offset));

    let clock_fanout = b
        .edges
        .iter()
        .filter(|e| e.port == clock_net || e.endpoint == clock_net)
        .count();

    let doc = Document {
        schema_version: 1,
        design: "soc_top".to_string(),
        generator: Generator {
            tool: "scale-bench-realistic".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        files,
        nodes: b.nodes,
        edges: b.edges,
        enums: std::collections::HashMap::new(),
        source_map: Vec::new(),
        name_refs: b.name_refs,
    };

    Realistic {
        doc,
        dense_struct_scope: xbar_path,
        dense_gate_scope: alu_path,
        reused_probe_source: (3, reused_probe_offset),
        clock_net,
        clock_fanout,
    }
}
