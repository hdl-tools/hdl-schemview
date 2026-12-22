//! The raw model JSON must be freed as soon as it is parsed (#336). It is the largest
//! single buffer of a cold load, and holding it on top of the archive and the indices
//! is what set the peak.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// Counts the bytes allocated after a block of `WATCHED` bytes has been freed.
struct Watch;

static WATCHED: AtomicUsize = AtomicUsize::new(usize::MAX);
static FREED: AtomicBool = AtomicBool::new(false);
static SINCE_FREE: AtomicUsize = AtomicUsize::new(0);

/// Run `f` and return its result with the count, 0 if no such block was freed.
fn allocated_after_free<T>(f: impl FnOnce() -> T) -> (T, usize) {
    FREED.store(false, Relaxed);
    SINCE_FREE.store(0, Relaxed);
    let out = f();
    (out, SINCE_FREE.load(Relaxed))
}

// SAFETY: every call is forwarded unchanged to `System`; the counters do not allocate.
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if FREED.load(Relaxed) {
            SINCE_FREE.fetch_add(layout.size(), Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() == WATCHED.load(Relaxed) {
            FREED.store(true, Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Watch = Watch;

// One test, so nothing else in this binary allocates while it measures.
#[test]
fn the_json_buffer_is_freed_before_the_rest_of_the_load() {
    let golden = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/picorv32_soc/golden/hierarchy.json");
    let dir = std::env::temp_dir().join(format!("svxprobe-json-buffer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let model = dir.join("hierarchy.json");
    std::fs::copy(golden, &model).unwrap();
    let json_len = std::fs::metadata(&model).unwrap().len() as usize;
    WATCHED.store(json_len, Relaxed);

    // Archiving needs scratch space for every node, and comes after parsing.
    let (cache, after) = allocated_after_free(|| svxprobe_ingest::build_cache(&model).unwrap());
    let (nodes, _) = svxprobe_ingest::access_cache_checked(&model).unwrap();
    let floor = nodes * std::mem::size_of::<u32>();
    assert!(after >= floor, "build_cache: {after} bytes");
    // The archive goes straight to the file (#237), never into a buffer of its size.
    let archive_len = std::fs::metadata(&cache).unwrap().len() as usize;
    assert!(after < archive_len, "build_cache: {after} bytes");

    std::fs::remove_file(&cache).unwrap();
    let (_, after) = allocated_after_free(|| svxprobe_ingest::from_path(&model).unwrap());
    assert!(after >= floor, "from_path: {after} bytes");

    // No file here: what follows the parse is the archive in memory and the indices.
    let bytes = std::fs::read(&model).unwrap();
    let (_, after) = allocated_after_free(|| svxprobe_ingest::from_vec(bytes).unwrap());
    assert!(after >= floor, "from_vec: {after} bytes");
}
