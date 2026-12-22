//! Ingest the pyslang harness JSON into a [`svxprobe_model::Design`].
//!
//! Thin layer: deserialize the Node-model document and hand it to the model
//! crate to build indices. The JSON contract is
//! `elaborate/svxprobe_elaborate/schema/model.schema.json`.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use memmap2::Mmap;
use rkyv::rancor::Error as RkyvError;
use svxprobe_model::{Design, Document, Node, NodeKind};

/// Bumped whenever the rkyv archive layout changes incompatibly; gates a cache
/// hit alongside the JSON `schema_version` (#21, ADR 0003).
///
/// * v1 — initial rkyv cache.
/// * v2 — `Document` gained `name_refs` (#225); the archived layout changed, so a
///   v1 archive would deserialize garbage and must miss.
/// * v3 — same layout, but validation gained the node-id order check (#304). A hit
///   skips validation, so archives written before the check must miss.
/// * v4 — `Node` gained `def_name` and `bit_width` (#346).
pub const RKYV_FORMAT_VERSION: u32 = 4;

/// Hidden directory, beside the model JSON, holding derived rkyv load caches.
const CACHE_DIR: &str = ".schemview_data";

/// Parse a Node-model document from a byte slice and build a [`Design`].
pub fn from_slice(bytes: &[u8]) -> Result<Design> {
    let doc: Document = serde_json::from_slice(bytes).context("deserializing Node-model JSON")?;
    validate(&doc)?;
    Ok(Design::from_document(doc))
}

/// [`from_slice`] for a caller done with the JSON: frees it before the index build.
pub fn from_vec(bytes: Vec<u8>) -> Result<Design> {
    Ok(Design::from_document(parse_and_free(bytes)?))
}

/// Parse + validate, freeing the raw JSON in between: at 1M nodes it is hundreds of MB,
/// which must not sit under the cache write and the index build (#336).
fn parse_and_free(bytes: Vec<u8>) -> Result<Document> {
    let doc: Document = serde_json::from_slice(&bytes).context("deserializing Node-model JSON")?;
    drop(bytes);
    validate(&doc)?;
    Ok(doc)
}

/// Read and parse a Node-model document from a file path, using a derived rkyv
/// cache beside the JSON when a fresh, version-matched one exists.
///
/// Cache path: `<model dir>/.schemview_data/<file name>.rkyv`. On a hit the
/// archive is mmap'd and deserialized, skipping the JSON parse + validation. On
/// a miss, a stale source, a version mismatch, or any corruption, the JSON is
/// parsed as before and the cache is (best-effort) rewritten.
pub fn from_path(path: impl AsRef<Path>) -> Result<Design> {
    let path = path.as_ref();
    if let Some(design) = try_load_cache(path) {
        return Ok(design);
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("reading model file {}", path.display()))?;
    let doc = parse_and_free(bytes)?;
    // Best-effort: a cache-write failure (read-only dir, full disk) must not fail
    // the load — the JSON stays golden.
    let (doc, _) = write_cache(path, doc);
    Ok(Design::from_document(doc))
}

/// Parse + validate the JSON and (re)write the rkyv cache beside it, without
/// building a `Design`. Backs the `svxprobe cache` pre-warm subcommand (#21) so a
/// deploy can generate the archive ahead of a cache-less launch. Returns the
/// archive path.
pub fn build_cache(path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref();
    let bytes =
        std::fs::read(path).with_context(|| format!("reading model file {}", path.display()))?;
    let doc = parse_and_free(bytes)?;
    let (_, res) = write_cache(path, doc);
    res?;
    Ok(cache_path_for(path))
}

/// Price the archive read *without* the `deserialize` pass (#155 measurement
/// hook): mmap the cache, run the same validating `access` + header check
/// [`from_path`] runs, and return the archived `(nodes, edges)` counts read
/// straight off the archived view.
///
/// This is **not** a load path — it cannot produce a [`Design`], because the
/// indices still need an owned [`Document`]. It exists so a benchmark can price
/// the step a true zero-copy read-back (#155) would remove: the gap between
/// `from_path` (access + deserialize + index build) and this (access only).
///
/// Returns `None` on exactly the conditions [`from_path`]'s cache probe misses
/// on: absent cache, unreadable source, version mismatch, stale source, or a
/// corrupt archive.
pub fn access_cache_checked(model: &Path) -> Option<(usize, usize)> {
    let (src_len, src_mtime_ns) = source_meta(model).ok()?;
    let cache = cache_path_for(model);
    let file = File::open(&cache).ok()?;
    // SAFETY: as in `try_load_cache` — a read-only mmap of a regular file we just
    // opened, used only within this function; the validating `access` below
    // rejects a concurrently truncated mapping rather than risking UB.
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    let archived = rkyv::access::<ArchivedCacheArchive, RkyvError>(&mmap).ok()?;
    if archived.rkyv_format_version.to_native() != RKYV_FORMAT_VERSION
        || archived.schema_version.to_native() != 1
        || archived.src_len.to_native() != src_len
        || archived.src_mtime_ns.to_native() != src_mtime_ns
    {
        return None;
    }
    Some((archived.doc.nodes.len(), archived.doc.edges.len()))
}

/// As [`access_cache_checked`], but skipping rkyv's bytecheck validation, so a
/// benchmark can price *validation* separately from *deserialization* (#155).
/// A zero-copy read-back would still pay validation unless it trusts the archive.
///
/// # Safety
///
/// The caller must guarantee the archive at `<model>`'s cache path is a
/// well-formed `CacheArchive` written by **this** build (same
/// [`RKYV_FORMAT_VERSION`] and struct layout) and is not concurrently modified.
/// Unlike [`access_cache_checked`], nothing here rejects a corrupt or truncated
/// archive — reading one is undefined behaviour. Benchmark-only; never a load
/// path.
pub unsafe fn access_cache_unchecked(model: &Path) -> Option<(usize, usize)> {
    let cache = cache_path_for(model);
    let file = File::open(&cache).ok()?;
    // SAFETY: read-only mmap of a regular file we just opened, used only within
    // this function. Well-formedness of its contents is the caller's contract.
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    // SAFETY: the caller guarantees the mapping is a valid `CacheArchive` archive.
    let archived = unsafe { rkyv::access_unchecked::<ArchivedCacheArchive>(&mmap) };
    Some((archived.doc.nodes.len(), archived.doc.edges.len()))
}

/// `<model dir>/.schemview_data/<model file name>.rkyv`.
fn cache_path_for(model: &Path) -> PathBuf {
    let dir = model
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut name = model
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".rkyv");
    dir.join(CACHE_DIR).join(name)
}

/// (byte length, mtime ns since the Unix epoch) of the source JSON — the
/// staleness key. Any error (missing file, pre-epoch mtime) means "no basis to
/// trust a cache", so the caller reparses.
fn source_meta(model: &Path) -> Result<(u64, u64)> {
    let md = fs::metadata(model)?;
    let mtime = md
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|e| anyhow::anyhow!("source mtime precedes the Unix epoch: {e}"))?
        .as_nanos() as u64;
    Ok((md.len(), mtime))
}

/// Try to satisfy the load from a fresh, valid cache. Returns `None` (so the
/// caller falls back to JSON) on any miss: absent cache, unreadable source,
/// version mismatch, stale source, or a corrupt/invalid archive.
fn try_load_cache(model: &Path) -> Option<Design> {
    let (src_len, src_mtime_ns) = source_meta(model).ok()?;
    let cache = cache_path_for(model);
    let file = File::open(&cache).ok()?;
    // SAFETY: a read-only mmap of a regular file we just opened; the mapping is
    // used only within this function and dropped before it returns. A concurrent
    // truncation could yield garbage, but the validating `access` below rejects
    // it (→ `None` → JSON fallback), never UB in safe code paths.
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    let archived = rkyv::access::<ArchivedCacheArchive, RkyvError>(&mmap).ok()?;
    if archived.rkyv_format_version.to_native() != RKYV_FORMAT_VERSION
        || archived.schema_version.to_native() != 1
        || archived.src_len.to_native() != src_len
        || archived.src_mtime_ns.to_native() != src_mtime_ns
    {
        return None;
    }
    // Fresh + valid: the cache was validated when built, so skip the
    // referential-integrity pass; just materialize the doc and rebuild indices.
    let doc: Document = rkyv::deserialize::<Document, RkyvError>(&archived.doc).ok()?;
    Some(Design::from_document(doc))
}

/// Serialize `doc` (wrapped with the version + staleness header) to the cache
/// path, moving `doc` in and back out so no clone is needed. Returns `doc` plus
/// the write result (best-effort at the call site).
fn write_cache(model: &Path, doc: Document) -> (Document, Result<()>) {
    let (src_len, src_mtime_ns) = match source_meta(model) {
        Ok(m) => m,
        Err(e) => return (doc, Err(e)),
    };
    let archive = CacheArchive {
        rkyv_format_version: RKYV_FORMAT_VERSION,
        schema_version: doc.schema_version,
        src_len,
        src_mtime_ns,
        doc,
    };
    let res = serialize_and_write(&cache_path_for(model), &archive);
    (archive.doc, res)
}

fn serialize_and_write(cache: &Path, archive: &CacheArchive) -> Result<()> {
    let bytes = rkyv::to_bytes::<RkyvError>(archive).context("serializing rkyv cache")?;
    write_bytes_atomic(cache, &bytes)
}

/// Write `bytes` to `cache` via a temp file + rename, so a crash mid-write can't
/// leave a truncated archive resident (a later run would reject it, but this
/// avoids the churn). Shared by the model cache and the wave_index cache (#153).
///
/// Every write has a temp file of its own: two windows or two running apps can write the
/// same cache at once, and none of them should wait for another's slow disk (#337).
fn write_bytes_atomic(cache: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic(cache, |tmp| fs::write(tmp, bytes))
}

fn write_atomic(cache: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = cache.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating cache dir {}", dir.display()))?;
    }
    let mut tmp = cache.as_os_str().to_owned();
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    tmp.push(format!(".{}-{n}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let done = write(&tmp).and_then(|()| fs::rename(&tmp, cache));
    if done.is_err() {
        let _ = fs::remove_file(&tmp); // no later write would reuse the name
    }
    done.with_context(|| format!("writing cache {}", cache.display()))
}

/// Self-describing cache: a version + staleness header, checked on the archived
/// view before the (large) `doc` is deserialized.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct CacheArchive {
    rkyv_format_version: u32,
    schema_version: u32,
    src_len: u64,
    src_mtime_ns: u64,
    doc: Document,
}

// --- wave_index cache (#153, ADR 0003 Phase-A follow-up) ---
//
// The matcher's `wave_index` (trace signal ↔ model NodeId) is computation, not
// I/O, so the #21 model cache can't skip it. Persisting the resolved pairs makes
// that ~O(signals × path_len) pass a one-time cost. The pairs map *trace* var_refs
// to *model* NodeIds, so the cache is keyed on BOTH files' staleness plus a hash
// of the match options (a changed model can renumber node ids; changed exclusions
// change the mapping). It lives beside the model JSON, like the model cache.

/// Bumped whenever the wave_index archive layout changes incompatibly (#153), the matcher
/// links signals differently (#323, #322, #341, #358) or other pairs are kept (#321), since
/// a fresh archive would otherwise keep serving the old links; independent of [`RKYV_FORMAT_VERSION`], which
/// gates the model cache.
pub const WAVE_INDEX_FORMAT_VERSION: u32 = 5;

/// `<model dir>/.schemview_data/<model name>.<trace name>.waveidx.rkyv`. Keyed by
/// both file names so distinct model/trace pairs in one dir don't collide.
pub fn wave_index_cache_path(model: &Path, trace: &Path) -> PathBuf {
    let dir = model
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let model_name = model.file_name().unwrap_or_default().to_string_lossy();
    let trace_name = trace.file_name().unwrap_or_default().to_string_lossy();
    dir.join(CACHE_DIR)
        .join(format!("{model_name}.{trace_name}.waveidx.rkyv"))
}

/// Try to load a fresh, version-matched `wave_index` for `(model, trace, opts_hash)`.
/// Returns the persisted `(NodeId, var_ref)` pairs, or `None` on any miss: absent
/// cache, unreadable source, version mismatch, either file stale, a different
/// `opts_hash`, or a corrupt/invalid archive. `None` means "re-run the matcher".
pub fn try_load_wave_index(model: &Path, trace: &Path, opts_hash: u64) -> Option<Vec<(u32, u64)>> {
    let (model_len, model_mtime_ns) = source_meta(model).ok()?;
    let (trace_len, trace_mtime_ns) = source_meta(trace).ok()?;
    let cache = wave_index_cache_path(model, trace);
    let file = File::open(&cache).ok()?;
    // SAFETY: read-only mmap of a regular file we just opened, used only within
    // this function; the validating `access` below rejects a concurrently
    // truncated mapping (→ `None` → re-match) rather than risking UB.
    let mmap = unsafe { Mmap::map(&file) }.ok()?;
    let archived = rkyv::access::<ArchivedWaveIndexArchive, RkyvError>(&mmap).ok()?;
    if archived.wave_index_format_version.to_native() != WAVE_INDEX_FORMAT_VERSION
        || archived.model_len.to_native() != model_len
        || archived.model_mtime_ns.to_native() != model_mtime_ns
        || archived.trace_len.to_native() != trace_len
        || archived.trace_mtime_ns.to_native() != trace_mtime_ns
        || archived.opts_hash.to_native() != opts_hash
    {
        return None;
    }
    rkyv::deserialize::<Vec<(u32, u64)>, RkyvError>(&archived.pairs).ok()
}

/// Persist the resolved `wave_index` pairs for `(model, trace, opts_hash)`. Called
/// best-effort at the match site — a write failure must not fail the load.
pub fn write_wave_index(
    model: &Path,
    trace: &Path,
    opts_hash: u64,
    pairs: &[(u32, u64)],
) -> Result<()> {
    let (model_len, model_mtime_ns) = source_meta(model)?;
    let (trace_len, trace_mtime_ns) = source_meta(trace)?;
    let archive = WaveIndexArchive {
        wave_index_format_version: WAVE_INDEX_FORMAT_VERSION,
        model_len,
        model_mtime_ns,
        trace_len,
        trace_mtime_ns,
        opts_hash,
        pairs: pairs.to_vec(),
    };
    let bytes = rkyv::to_bytes::<RkyvError>(&archive).context("serializing wave_index cache")?;
    write_bytes_atomic(&wave_index_cache_path(model, trace), &bytes)
}

/// Version + dual-staleness header for the wave_index cache, checked on the
/// archived view before the `pairs` are deserialized.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct WaveIndexArchive {
    wave_index_format_version: u32,
    model_len: u64,
    model_mtime_ns: u64,
    trace_len: u64,
    trace_mtime_ns: u64,
    opts_hash: u64,
    pairs: Vec<(u32, u64)>,
}

/// Cheap referential-integrity checks beyond serde's structural parse.
fn validate(doc: &Document) -> Result<()> {
    anyhow::ensure!(
        doc.schema_version == 1,
        "unsupported schema_version {}",
        doc.schema_version
    );
    let n = doc.nodes.len() as u32;
    for (i, node) in doc.nodes.iter().enumerate() {
        // `Design::node` and `path_index` both use an id as a position (#304).
        anyhow::ensure!(
            node.id as usize == i,
            "node {} ('{}') is at position {}; ids must match document order",
            node.id,
            node.path,
            i
        );
        if let Some(p) = node.parent {
            anyhow::ensure!(p < n, "node {} has out-of-range parent {}", node.id, p);
        }
        for &c in &node.children {
            anyhow::ensure!(c < n, "node {} has out-of-range child {}", node.id, c);
        }
    }
    for e in &doc.edges {
        anyhow::ensure!(
            e.port < n && e.endpoint < n,
            "edge {} references out-of-range node",
            e.id
        );
    }
    // HLS provenance map (#159): every mapped range must reference a real file, or the
    // C↔RTL lookup would index a phantom file. A pure integrity check — the mapping
    // itself is the harness's authoritative output, never second-guessed here.
    let file_ids: std::collections::HashSet<u32> = doc.files.iter().map(|f| f.id).collect();
    for (i, m) in doc.source_map.iter().enumerate() {
        anyhow::ensure!(
            file_ids.contains(&m.generated.file) && file_ids.contains(&m.source.file),
            "source_map[{}] references an unknown file id",
            i
        );
    }
    check_name_uniqueness(doc)?;
    Ok(())
}

/// Enforce that, within a scope, a `name` identifies a single logical object.
///
/// Cross-probe and the schematic resolve names to objects, so an accidental
/// name overlap can silently resolve to the wrong node. A scope is the parent node
/// *plus* the path without its last segment: a procedural block has no node of its own,
/// so its locals are children of the module and only their path says which block
/// declares them, by its name or as `$blkN` (#322). The one legitimate same-name case is
/// the **port/backing-net dual-node pattern** — a `Port` and its same-path `Net`/`Var`,
/// i.e. the equivalence set `nodes_at_path` returns — which is whitelisted. Only real SV
/// declarations (`Instance`/`Net`/`Port`/`Var`) are checked; synthetic logic nodes
/// (`Ff`/`Comb`/`Latch`/`Assign`) and unnamed generate blocks carry generic,
/// path-distinguished labels rather than identifiers, so they are exempt.
fn check_name_uniqueness(doc: &Document) -> Result<()> {
    let is_decl = |k: NodeKind| {
        matches!(
            k,
            NodeKind::Instance | NodeKind::Net | NodeKind::Port | NodeKind::Var
        )
    };
    // (parent, declaring scope path, name) -> the declarations carrying that name.
    let mut decls: HashMap<(Option<u32>, &str, &str), Vec<&Node>> = HashMap::new();
    for node in &doc.nodes {
        if is_decl(node.kind) && !node.name.is_empty() {
            let scope = node.path.rsplit_once('.').map_or("", |(scope, _)| scope);
            decls
                .entry((node.parent, scope, node.name.as_str()))
                .or_default()
                .push(node);
        }
    }
    for ((_, scope, name), members) in &decls {
        if members.len() < 2 {
            continue;
        }
        // The dual-node pattern: every member is the same object (one path)
        // and a signal kind (Port + its backing Net/Var). Anything else — a
        // structural kind in the set, or more than one distinct path — is an
        // ambiguous name and rejected.
        let same_path = members.iter().all(|m| m.path == members[0].path);
        let all_signal = members
            .iter()
            .all(|m| matches!(m.kind, NodeKind::Port | NodeKind::Net | NodeKind::Var));
        anyhow::ensure!(
            same_path && all_signal,
            "name collision in scope '{}': '{}' maps to {} distinct objects [{}]",
            scope,
            name,
            members.len(),
            members
                .iter()
                .map(|m| format!("{:?} {}", m.kind, m.path))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [{"id": 0, "path": "t.sv"}],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1],"symbol_key":"t"},
            {"id":1,"kind":"Var","name":"a","path":"t.a","parent":0,
             "children":[],"symbol_key":"t.a","type":"logic"}
        ]
    }"#;

    #[test]
    fn parses_and_indexes() {
        let d = from_slice(DOC.as_bytes()).unwrap();
        assert_eq!(d.nodes().len(), 2);
        assert_eq!(d.nodes_at_path("t.a"), &[1]);
    }

    #[test]
    fn rejects_bad_refs() {
        let bad = DOC.replace("\"children\":[1]", "\"children\":[99]");
        assert!(from_slice(bad.as_bytes()).is_err());
    }

    #[test]
    fn rejects_node_ids_out_of_document_order() {
        // Ids are used as positions, so a swapped pair would resolve to the wrong node.
        let bad = DUAL_NODE
            .replace("\"id\":1", "\"id\":9")
            .replace("\"id\":2", "\"id\":1")
            .replace("\"id\":9", "\"id\":2");
        let err = from_slice(bad.as_bytes()).err().expect("must be rejected");
        assert!(err.to_string().contains("document order"), "{err}");
    }

    // A Port and its same-path backing Net/Var is the legitimate dual-node pattern
    // (the cross-probe equivalence set), not a collision — it must be accepted.
    const DUAL_NODE: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [{"id": 0, "path": "t.sv"}],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1,2],"symbol_key":"t"},
            {"id":1,"kind":"Port","name":"clk","path":"t.clk","parent":0,
             "children":[],"symbol_key":"t.clk","dir":"in"},
            {"id":2,"kind":"Net","name":"clk","path":"t.clk","parent":0,
             "children":[],"symbol_key":"t.clk#net"}
        ]
    }"#;

    #[test]
    fn accepts_port_backing_net_dual_node() {
        assert!(from_slice(DUAL_NODE.as_bytes()).is_ok());
    }

    // Gate-level projection (#157, ADR 0005): the harness may emit gate/mux
    // primitive nodes carrying an operator label (`op`) plus edges tagged with a
    // mux port role (`mux_port` = sel/d0/d1). Ingest must deserialize and index
    // them like any other node — they are an additive projection over the spine.
    const GATE_DOC: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [{"id": 0, "path": "t.sv"}],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1,2,3,4,5],"symbol_key":"t"},
            {"id":1,"kind":"Var","name":"y","path":"t.y","parent":0,
             "children":[],"symbol_key":"t.y"},
            {"id":2,"kind":"Assign","name":"$assign2","path":"t.$assign2","parent":0,
             "children":[3,4,5],"symbol_key":"t.$assign2"},
            {"id":3,"kind":"Mux","name":"$mux3","path":"t.$assign2.$mux3","parent":2,
             "children":[],"symbol_key":"t.$assign2.$mux3"},
            {"id":4,"kind":"And","name":"$and4","path":"t.$assign2.$and4","parent":2,
             "children":[],"symbol_key":"t.$assign2.$and4"},
            {"id":5,"kind":"Cmp","name":"$cmp5","path":"t.$assign2.$cmp5","parent":2,
             "children":[],"symbol_key":"t.$assign2.$cmp5","op":"LessThan"}
        ],
        "edges": [
            {"id":0,"port":3,"endpoint":1,"dir":"in","mux_port":"sel"}
        ]
    }"#;

    #[test]
    fn accepts_gate_level_projection() {
        // The raw document deserializes: new kinds, the `op` label, the mux role.
        let doc: Document = serde_json::from_slice(GATE_DOC.as_bytes()).unwrap();
        assert_eq!(doc.nodes[3].kind, NodeKind::Mux);
        assert_eq!(doc.nodes[4].kind, NodeKind::And);
        assert_eq!(doc.nodes[5].kind, NodeKind::Cmp);
        assert_eq!(doc.nodes[5].op.as_deref(), Some("LessThan"));
        assert_eq!(doc.edges[0].mux_port, Some(svxprobe_model::MuxPort::Sel));
        // And the whole thing passes ingest's referential-integrity build.
        assert!(from_slice(GATE_DOC.as_bytes()).is_ok());
    }

    // HLS provenance map (#159): a document may carry a source_map linking generated
    // RTL spans to C/C++ spans, with C files tagged `language`. Ingest indexes it and
    // rejects a map entry that references a non-existent file id.
    const HLS_DOC: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [
            {"id": 0, "path": "t.sv", "language": "systemverilog"},
            {"id": 1, "path": "t.cpp", "language": "cpp"}
        ],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1],"symbol_key":"t",
             "def_range":{"file":0,"start":{"line":1,"col":1,"offset":4},
                          "end":{"line":1,"col":1,"offset":8}}},
            {"id":1,"kind":"Var","name":"a","path":"t.a","parent":0,
             "children":[],"symbol_key":"t.a","type":"logic"}
        ],
        "source_map": [
            {"generated":{"file":0,"start":{"line":1,"col":1,"offset":4},
                          "end":{"line":1,"col":1,"offset":8}},
             "source":{"file":1,"start":{"line":2,"col":1,"offset":20},
                       "end":{"line":2,"col":1,"offset":24}}}
        ]
    }"#;

    #[test]
    fn accepts_and_indexes_hls_source_map() {
        let d = from_slice(HLS_DOC.as_bytes()).unwrap();
        assert_eq!(d.doc.source_map.len(), 1);
        assert_eq!(
            d.doc.files[1].language.as_deref(),
            Some("cpp"),
            "C file tagged with its language"
        );
        // The provenance indices resolve both directions: RTL offset 5 → the C file
        // (id 1); C offset 22 → the generated RTL file (id 0).
        assert_eq!(d.mapped_from_gen(0, 5).map(|r| r.file), Some(1));
        assert_eq!(d.mapped_from_src(1, 22).map(|r| r.file), Some(0));
    }

    #[test]
    fn rejects_source_map_unknown_file() {
        // The C side references file id 9, which isn't in the files table.
        let bad = HLS_DOC.replace("\"source\":{\"file\":1", "\"source\":{\"file\":9");
        assert!(from_slice(bad.as_bytes()).is_err());
    }

    #[test]
    fn rejects_same_name_distinct_objects() {
        // Two sibling Vars with the same name but different paths: the name no
        // longer identifies one object, so name-based lookups could mis-resolve.
        let bad = r#"{
            "schema_version": 1,
            "design": "t",
            "files": [{"id": 0, "path": "t.sv"}],
            "nodes": [
                {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
                 "children":[1,2],"symbol_key":"t"},
                {"id":1,"kind":"Var","name":"a","path":"t.a","parent":0,
                 "children":[],"symbol_key":"t.a"},
                {"id":2,"kind":"Var","name":"a","path":"t.a$dup","parent":0,
                 "children":[],"symbol_key":"t.a$dup"}
            ]
        }"#;
        assert!(from_slice(bad.as_bytes()).is_err());
    }

    // What the harness emits for a module with two labelled blocks: their locals hang
    // off the module node, and only the path carries the block name (#322).
    const BLOCK_LOCALS: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [{"id": 0, "path": "t.sv"}],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1,2,3,4],"symbol_key":"t"},
            {"id":1,"kind":"Var","name":"tmp","path":"t.tmp","parent":0,
             "children":[],"symbol_key":"t.tmp"},
            {"id":2,"kind":"Var","name":"i","path":"t.q_reg.i","parent":0,
             "children":[],"symbol_key":"t.q_reg.i"},
            {"id":3,"kind":"Var","name":"i","path":"t.r_reg.i","parent":0,
             "children":[],"symbol_key":"t.r_reg.i"},
            {"id":4,"kind":"Var","name":"tmp","path":"t.r_reg.tmp","parent":0,
             "children":[],"symbol_key":"t.r_reg.tmp"}
        ]
    }"#;

    #[test]
    fn accepts_same_named_locals_of_different_named_blocks() {
        // `i` in two blocks, and a `tmp` that shadows a module signal: each is its own
        // declaration in its own scope, and each path still finds exactly one of them.
        let d = from_slice(BLOCK_LOCALS.as_bytes()).unwrap();
        assert_eq!(d.nodes_at_path("t.q_reg.i"), &[2]);
        assert_eq!(d.nodes_at_path("t.r_reg.i"), &[3]);
        assert_eq!(d.nodes_at_path("t.tmp"), &[1]);
        assert_eq!(d.nodes_at_path("t.r_reg.tmp"), &[4]);
    }

    #[test]
    fn rejects_name_collision_inside_a_named_block() {
        // Comparing per scope must not become comparing per path: two objects under one
        // name in one block are still ambiguous, whether they differ in path or in kind.
        for (from, to) in [
            ("\"t.r_reg.i\"", "\"t.q_reg.i$dup\""),
            (
                "\"kind\":\"Var\",\"name\":\"i\",\"path\":\"t.r_reg.i\"",
                "\"kind\":\"Instance\",\"name\":\"i\",\"path\":\"t.q_reg.i\"",
            ),
        ] {
            let bad = BLOCK_LOCALS.replace(from, to);
            assert_ne!(bad, BLOCK_LOCALS);
            let err = from_slice(bad.as_bytes()).err().expect("must be rejected");
            assert!(
                err.to_string()
                    .contains("name collision in scope 't.q_reg'"),
                "{err}"
            );
        }
    }

    #[test]
    fn rejects_instance_vs_signal_name_collision() {
        // An Instance sharing a name with a same-scope net is a cross-kind clash:
        // the structural box and the signal would be indistinguishable by name.
        let bad = r#"{
            "schema_version": 1,
            "design": "t",
            "files": [{"id": 0, "path": "t.sv"}],
            "nodes": [
                {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
                 "children":[1,2],"symbol_key":"t"},
                {"id":1,"kind":"Instance","name":"m","path":"t.m","parent":0,
                 "children":[],"symbol_key":"t.m"},
                {"id":2,"kind":"Net","name":"m","path":"t.m","parent":0,
                 "children":[],"symbol_key":"t.m#net"}
            ]
        }"#;
        assert!(from_slice(bad.as_bytes()).is_err());
    }

    #[test]
    fn golden_modport_membership_resolves() {
        // Every Modport node in the fixture carries its membership (#95), and
        // each member resolves to a real signal in the parent interface
        // instance via `Design::modport_member_nodes` — the lookup the
        // schematic's modport rendering builds on.
        let golden = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/picorv32_soc/golden/hierarchy.json");
        let d = from_slice(&std::fs::read(golden).unwrap()).unwrap();
        let modports: Vec<_> = d
            .nodes()
            .iter()
            .filter(|n| n.kind == NodeKind::Modport)
            .collect();
        assert!(!modports.is_empty(), "fixture has modport nodes");
        for mp in modports {
            let members = mp
                .members
                .as_ref()
                .unwrap_or_else(|| panic!("modport {} carries members", mp.path));
            assert!(!members.is_empty(), "modport {} has members", mp.path);
            for m in members {
                assert!(
                    !d.modport_member_nodes(mp.id, &m.name).is_empty(),
                    "member {}.{} resolves to a signal node",
                    mp.path,
                    m.name
                );
            }
        }
    }

    #[test]
    fn hls_golden_maps_c_to_rtl_node() {
        // The committed HLS fixture (#159): its golden carries a source_map linking
        // generated-RTL spans to C spans. Loading it, a C offset must resolve through
        // the provenance map to a real RTL node (an `Assign`), not just the module —
        // the whole point of C→RTL tracing.
        use svxprobe_model::NodeKind;
        let golden = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/hls_min/golden/hierarchy.json");
        let d = from_slice(&std::fs::read(golden).unwrap()).unwrap();

        assert!(!d.doc.source_map.is_empty(), "golden carries a source_map");
        // The C file is tagged; the RTL file is systemverilog.
        let cpp = d
            .doc
            .files
            .iter()
            .find(|f| f.language.as_deref() == Some("cpp"))
            .expect("a cpp file is registered");

        // Take a real correspondence and walk it C → RTL.
        let entry = &d.doc.source_map[0];
        assert_eq!(entry.source.file, cpp.id, "map's C side is the cpp file");
        let c_off = entry.source.start.offset as usize;
        let rtl = d
            .mapped_from_src(cpp.id, c_off)
            .expect("C offset maps to an RTL span");
        // The mapped RTL span contains a synthesized Assign node (line-granular
        // provenance covers the whole assign line).
        let nodes =
            d.nodes_in_source_range(rtl.file, rtl.start.offset as usize, rtl.end.offset as usize);
        assert!(
            nodes
                .iter()
                .any(|&id| d.node(id).map(|n| n.kind) == Some(NodeKind::Assign)),
            "C line resolves to an Assign node in the generated RTL"
        );
        // And the reverse: that RTL span maps back to the C file.
        let back = d
            .mapped_from_gen(rtl.file, rtl.start.offset as usize)
            .expect("RTL span maps back to C");
        assert_eq!(back.file, cpp.id, "RTL → C round-trips to the cpp file");
    }

    #[test]
    fn golden_fixture_passes_name_uniqueness() {
        // The committed fixture exercises the dual-node pattern heavily (every port
        // has a backing net/var) plus path-distinguished synthetic logic nodes;
        // it must still load cleanly under the uniqueness check.
        let golden = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/picorv32_soc/golden/hierarchy.json");
        assert!(from_slice(&std::fs::read(golden).unwrap()).is_ok());
    }

    // --- rkyv derived cache (#21) ---

    /// A fresh, isolated scratch dir under the system temp dir for a cache test.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("svxprobe_ingest_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cache_miss_writes_archive_then_hits() {
        let dir = scratch("hit");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        let cache = dir.join(".schemview_data").join("hierarchy.json.rkyv");

        // First load misses → parses JSON and writes the archive beside it.
        let d1 = from_path(&model).unwrap();
        assert!(cache.exists(), "cache archive written on miss");
        assert_eq!(d1.nodes().len(), 2);
        assert_eq!(d1.nodes_at_path("t.a"), &[1]);

        // Second load: the archive is fresh → served from cache, identical design.
        let d2 = from_path(&model).unwrap();
        assert_eq!(d2.nodes().len(), 2);
        assert_eq!(d2.nodes_at_path("t.a"), &[1]);
    }

    // A document carrying identifier-occurrence spans (#225). One reference to `a`
    // inside the assign, plus the `a` declaration name token.
    const NAME_REFS_DOC: &str = r#"{
        "schema_version": 1,
        "design": "t",
        "files": [{"id": 0, "path": "t.sv"}],
        "nodes": [
            {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
             "children":[1],"symbol_key":"t"},
            {"id":1,"kind":"Var","name":"a","path":"t.a","parent":0,
             "children":[],"symbol_key":"t.a"}
        ],
        "name_refs": [
            {"file":0,"line":2,"col":10,"offset":9,"len":1,"class":"signal","rel":"a"},
            {"file":0,"line":3,"col":14,"offset":20,"len":1,"class":"signal","rel":"a"}
        ]
    }"#;

    #[test]
    fn accepts_and_indexes_name_refs() {
        let d = from_slice(NAME_REFS_DOC.as_bytes()).unwrap();
        assert_eq!(d.doc.name_refs.len(), 2);
        // The occurrence at offset 20 resolves to the signal ref, not a node span.
        let r = d.name_ref_at(0, 20).expect("ref at usage offset");
        assert_eq!(r.class, svxprobe_model::NameClass::Signal);
        assert_eq!(r.rel, "a");
        assert_eq!(d.name_refs_in_file(0).len(), 2);
    }

    #[test]
    fn name_refs_survive_the_rkyv_cache_round_trip() {
        // The rkyv archive layout changed when `Document` gained `name_refs` (v2), so
        // guard that a cache hit reconstructs them faithfully — a v1 archive of this
        // doc would have deserialized garbage.
        let dir = scratch("name_refs_cache");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, NAME_REFS_DOC).unwrap();

        let d1 = from_path(&model).unwrap(); // miss: parses JSON, writes archive
        let d2 = from_path(&model).unwrap(); // hit: served from the rkyv archive
        assert_eq!(d1.doc.name_refs, d2.doc.name_refs);
        assert_eq!(d2.doc.name_refs.len(), 2);
        assert_eq!(d2.name_ref_at(0, 20).map(|r| r.rel.as_str()), Some("a"));
    }

    #[test]
    fn definition_name_and_bit_width_survive_the_rkyv_cache_round_trip() {
        // The second load takes the archive (#346).
        let model = scratch("node_facts_cache").join("hierarchy.json");
        let doc = DOC
            .replace(
                "\"symbol_key\":\"t\"",
                "\"symbol_key\":\"t\",\"def_name\":\"top\"",
            )
            .replace(
                "\"type\":\"logic\"",
                "\"type\":\"s_t\",\"bit_width\":8589934592",
            );
        std::fs::write(&model, doc).unwrap();
        for _ in 0..2 {
            let d = from_path(&model).unwrap();
            assert_eq!(d.nodes()[0].def_name.as_deref(), Some("top"));
            assert_eq!(d.nodes()[1].def_name, None);
            assert_eq!(
                d.nodes()[1].bit_width,
                Some(1 << 33),
                "more than a u32 holds"
            );
        }
        assert!(
            access_cache_checked(&model).is_some(),
            "there is an archive"
        );
    }

    #[test]
    fn a_document_with_bad_refs_is_never_loaded_or_cached() {
        // A cache hit skips validation, so a bad archive would load silently.
        let bad = DOC.replace("\"children\":[1]", "\"children\":[99]");
        assert!(from_vec(bad.clone().into_bytes()).is_err());
        let model = scratch("bad_refs").join("m.json");
        std::fs::write(&model, &bad).unwrap();
        assert!(from_path(&model).is_err());
        assert!(build_cache(&model).is_err());
        assert!(!cache_path_for(&model).exists());
    }

    #[test]
    fn corrupt_cache_falls_back_to_json() {
        let dir = scratch("corrupt");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();

        // Build a valid cache, then clobber it with garbage.
        let cache = build_cache(&model).unwrap();
        std::fs::write(&cache, b"not a valid rkyv archive at all").unwrap();

        // Load still succeeds via the JSON — corruption is a miss, never an error.
        let d = from_path(&model).unwrap();
        assert_eq!(d.nodes().len(), 2);
    }

    // --- #155 measurement hooks ---

    #[test]
    fn access_hooks_agree_with_the_loaded_design() {
        let dir = scratch("access_agree");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        build_cache(&model).unwrap();

        let design = from_path(&model).unwrap();
        let expected = (design.nodes().len(), design.edges().len());

        // The whole point of the hooks is that they read the *same* archive the
        // warm load reads — a divergence here would make the #155 numbers lie.
        assert_eq!(access_cache_checked(&model), Some(expected));
        // SAFETY: the archive was written by this build, moments ago, in a
        // scratch dir owned by this test.
        assert_eq!(unsafe { access_cache_unchecked(&model) }, Some(expected));
    }

    #[test]
    fn access_checked_misses_without_a_cache() {
        let dir = scratch("access_nocache");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        // No build_cache call: nothing to access.
        assert_eq!(access_cache_checked(&model), None);
    }

    #[test]
    fn access_checked_misses_on_a_stale_source() {
        let dir = scratch("access_stale");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        build_cache(&model).unwrap();
        assert!(access_cache_checked(&model).is_some(), "fresh cache hits");

        // Same staleness key `from_path` gates on (src_len): rewrite with content
        // of a different length and the archive must stop answering, or a
        // benchmark would happily time a read of the *previous* design.
        let three = r#"{
            "schema_version": 1,
            "design": "t",
            "files": [{"id": 0, "path": "t.sv"}],
            "nodes": [
                {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
                 "children":[1,2],"symbol_key":"t"},
                {"id":1,"kind":"Var","name":"a","path":"t.a","parent":0,
                 "children":[],"symbol_key":"t.a","type":"logic"},
                {"id":2,"kind":"Var","name":"b","path":"t.b","parent":0,
                 "children":[],"symbol_key":"t.b","type":"logic"}
            ]
        }"#;
        assert_ne!(three.len(), DOC.len(), "new content differs in length");
        std::fs::write(&model, three).unwrap();
        assert_eq!(access_cache_checked(&model), None, "stale archive rejected");
    }

    #[test]
    fn access_checked_rejects_a_corrupt_archive() {
        let dir = scratch("access_corrupt");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        let cache = build_cache(&model).unwrap();

        // Truncating past the header leaves the version/staleness fields intact
        // but the body invalid — exactly what bytecheck exists to catch, and the
        // reason `access_unchecked` is unsafe.
        let bytes = std::fs::read(&cache).unwrap();
        std::fs::write(&cache, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(access_cache_checked(&model), None);
    }

    #[test]
    fn stale_source_forces_rebuild() {
        let dir = scratch("stale");
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        let d1 = from_path(&model).unwrap();
        assert_eq!(d1.nodes().len(), 2);

        // Rewrite the JSON with a different design of a different byte length; the
        // src_len mismatch invalidates the cache, so the reload reflects the new
        // content instead of the archived one.
        let three = r#"{
            "schema_version": 1,
            "design": "t",
            "files": [{"id": 0, "path": "t.sv"}],
            "nodes": [
                {"id":0,"kind":"Instance","name":"t","path":"t","parent":null,
                 "children":[1,2],"symbol_key":"t"},
                {"id":1,"kind":"Var","name":"a","path":"t.a","parent":0,
                 "children":[],"symbol_key":"t.a","type":"logic"},
                {"id":2,"kind":"Var","name":"b","path":"t.b","parent":0,
                 "children":[],"symbol_key":"t.b","type":"logic"}
            ]
        }"#;
        assert_ne!(three.len(), DOC.len(), "new content differs in length");
        std::fs::write(&model, three).unwrap();
        let d2 = from_path(&model).unwrap();
        assert_eq!(d2.nodes().len(), 3, "stale cache rebuilt from new JSON");
        assert_eq!(d2.nodes_at_path("t.b"), &[2]);
    }

    // Two windows can load the same model, or traces of the same name, at once (#337).
    #[test]
    fn a_cache_write_is_independent_of_one_still_running() {
        let dir = scratch("overlapping-writes");
        let cache = dir.join("shared.rkyv");
        let (tx, rx) = std::sync::mpsc::channel();
        let slow = cache.clone();
        std::thread::spawn(move || {
            write_atomic(&slow, |tmp| {
                fs::write(tmp, b"slow, first half")?;
                write_bytes_atomic(&slow, b"quick").unwrap();
                assert_eq!(fs::read(&slow)?, b"quick");
                let mut file = File::options().append(true).open(tmp)?;
                io::Write::write_all(&mut file, b", second half")
            })
            .unwrap();
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("neither write should fail or wait for the other");
        assert_eq!(fs::read(&cache).unwrap(), b"slow, first half, second half");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");
    }

    #[test]
    fn a_failed_cache_write_leaves_no_temp_file() {
        let dir = scratch("failed-write");
        let full = write_atomic(&dir.join("c.rkyv"), |tmp| {
            fs::write(tmp, b"half")?;
            Err(io::Error::other("disk full"))
        });
        assert!(full.is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    // --- wave_index cache (#153) ---

    /// Write a model + a stand-in trace file (the cache only stats the trace) and
    /// return their paths.
    fn model_and_trace(dir: &Path) -> (PathBuf, PathBuf) {
        let model = dir.join("hierarchy.json");
        std::fs::write(&model, DOC).unwrap();
        let trace = dir.join("dump.vcd");
        std::fs::write(&trace, b"$version fake $end").unwrap();
        (model, trace)
    }

    #[test]
    fn wave_index_cache_miss_then_hit() {
        let dir = scratch("wi_hit");
        let (model, trace) = model_and_trace(&dir);
        let pairs = vec![(1u32, 10u64), (0u32, 20u64)];

        // Fresh: nothing written yet.
        assert!(try_load_wave_index(&model, &trace, 42).is_none());

        write_wave_index(&model, &trace, 42, &pairs).unwrap();

        // Hit: identical pairs come back.
        let got = try_load_wave_index(&model, &trace, 42).expect("cache hit");
        assert_eq!(got, pairs);
    }

    #[test]
    fn wave_index_cache_stale_on_opts_change() {
        let dir = scratch("wi_opts");
        let (model, trace) = model_and_trace(&dir);
        write_wave_index(&model, &trace, 1, &[(0u32, 7u64)]).unwrap();
        // A different match-options hash must not be served the old pairs.
        assert!(try_load_wave_index(&model, &trace, 2).is_none());
    }

    #[test]
    fn wave_index_cache_stale_on_model_change() {
        let dir = scratch("wi_model");
        let (model, trace) = model_and_trace(&dir);
        write_wave_index(&model, &trace, 1, &[(0u32, 7u64)]).unwrap();

        // Rewriting the model (different length ⇒ node ids may renumber) must bust
        // the wave_index cache, since it maps var_refs to model NodeIds.
        std::fs::write(&model, format!("{DOC}   ")).unwrap();
        assert!(try_load_wave_index(&model, &trace, 1).is_none());
    }

    #[test]
    fn wave_index_cache_stale_on_trace_change() {
        let dir = scratch("wi_trace");
        let (model, trace) = model_and_trace(&dir);
        write_wave_index(&model, &trace, 1, &[(0u32, 7u64)]).unwrap();

        std::fs::write(&trace, b"$version different $end padding").unwrap();
        assert!(try_load_wave_index(&model, &trace, 1).is_none());
    }

    #[test]
    fn wave_index_cache_from_before_a_matcher_fix_is_a_miss() {
        let dir = scratch("wi_version");
        let (model, trace) = model_and_trace(&dir);
        let (model_len, model_mtime_ns) = source_meta(&model).unwrap();
        let (trace_len, trace_mtime_ns) = source_meta(&trace).unwrap();
        // Fresh in every other respect, but written by version 1, which linked
        // signals under `genblkN` to outer ones (#323).
        let archive = WaveIndexArchive {
            wave_index_format_version: 1,
            model_len,
            model_mtime_ns,
            trace_len,
            trace_mtime_ns,
            opts_hash: 1,
            pairs: vec![(0, 7)],
        };
        let bytes = rkyv::to_bytes::<RkyvError>(&archive).unwrap();
        write_bytes_atomic(&wave_index_cache_path(&model, &trace), &bytes).unwrap();
        assert!(try_load_wave_index(&model, &trace, 1).is_none());
    }

    #[test]
    fn wave_index_cache_corrupt_is_miss() {
        let dir = scratch("wi_corrupt");
        let (model, trace) = model_and_trace(&dir);
        write_wave_index(&model, &trace, 1, &[(0u32, 7u64)]).unwrap();

        let cache = wave_index_cache_path(&model, &trace);
        std::fs::write(&cache, b"garbage, not an rkyv archive").unwrap();
        // Corruption is a miss, never a panic or error.
        assert!(try_load_wave_index(&model, &trace, 1).is_none());
    }

    #[test]
    fn cache_loaded_document_matches_json_parsed() {
        // #154: a cache hit must reproduce the JSON-parsed Document field-for-field,
        // or a warm launch would silently diverge from a cold parse. Compared via
        // serde_json::Value so HashMap key ordering (e.g. `enums`) doesn't matter.
        let dir = scratch("fidelity");
        let model = dir.join("hierarchy.json");
        let golden = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/picorv32_soc/golden/hierarchy.json");
        let bytes = std::fs::read(&golden).unwrap();
        std::fs::write(&model, &bytes).unwrap();

        // Cold JSON parse vs. warm rkyv-cache load of the same source.
        let from_json = from_slice(&bytes).unwrap();
        build_cache(&model).unwrap();
        let from_cache = from_path(&model).unwrap();

        let v_json = serde_json::to_value(&from_json.doc).unwrap();
        let v_cache = serde_json::to_value(&from_cache.doc).unwrap();
        assert_eq!(
            v_json, v_cache,
            "cache-loaded Document diverges from the JSON parse"
        );
    }
}
