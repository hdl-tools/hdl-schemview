//! Load the committed tier-1 traces (both FST and VCD) via wellen.

use std::collections::BTreeSet;
use std::path::PathBuf;

use svxprobe_wave::LoadedWave;

fn trace(ext: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!(
            "../../../fixtures/picorv32_soc/traces/picorv32_soc.{ext}"
        ))
        .to_string_lossy()
        .into_owned()
}

#[test]
fn loads_fst() {
    let w = LoadedWave::open(&trace("fst")).expect("open fst");
    let s = w.summary();
    assert!(s.scopes > 0 && s.vars > 0, "fst summary empty: {s:?}");
    // The generate-array scope naming the matcher must handle is present.
    assert!(
        w.var_full_names().iter().any(|n| n.contains("g_lane")),
        "no g_lane signals in fst"
    );
}

#[test]
fn loads_vcd() {
    let w = LoadedWave::open(&trace("vcd")).expect("open vcd");
    let s = w.summary();
    assert!(s.scopes > 0 && s.vars > 0, "vcd summary empty: {s:?}");
}

#[test]
fn missing_trace_is_a_clean_error() {
    // wellen panics (expect) on a file it cannot open; open() must catch the
    // bad path first and return an error naming it (issue #132).
    let Err(err) = LoadedWave::open("no/such/file.vcd") else {
        panic!("missing trace must not open");
    };
    assert!(
        format!("{err:#}").contains("no/such/file.vcd"),
        "error should name the path: {err:#}"
    );
}

#[test]
fn directory_trace_is_a_clean_error() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let Err(err) = LoadedWave::open(dir) else {
        panic!("a directory must not open as a trace");
    };
    assert!(
        format!("{err:#}").contains("not a file"),
        "error should say it's not a file: {err:#}"
    );
}

#[test]
fn fst_and_vcd_agree() {
    // The two traces come from the same deterministic run, so their hierarchies
    // must match in size.
    let fst = LoadedWave::open(&trace("fst")).expect("open fst");
    let vcd = LoadedWave::open(&trace("vcd")).expect("open vcd");
    assert_eq!(
        fst.var_count(),
        vcd.var_count(),
        "var count differs across formats"
    );
    assert_eq!(
        fst.scope_count(),
        vcd.scope_count(),
        "scope count differs across formats"
    );
}

/// Write `bytes` to a temporary trace of this name and return its path.
fn damaged(name: &str, bytes: &[u8]) -> String {
    let path = std::env::temp_dir().join(format!("svxprobe-{}-{name}", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn a_vcd_that_ends_after_its_header_is_a_clean_error() {
    // What is left of a simulation killed before its first time step (#357).
    let path = damaged(
        "header.vcd",
        b"$scope module tb $end\n$var wire 1 ! clk $end\n$upscope $end\n$enddefinitions $end",
    );
    let Err(err) = LoadedWave::open(&path) else {
        panic!("a trace without its body must not open");
    };
    assert!(format!("{err:#}").contains(&path), "{err:#}");
}

#[test]
fn a_damaged_signal_is_a_clean_error_and_the_others_load() {
    let mut bytes = std::fs::read(trace("fst")).unwrap();
    bytes[10695] ^= 0xff; // in the values of a few signals
    let path = damaged("values.fst", &bytes);
    let mut wave = LoadedWave::open(&path).expect("the header is intact");
    let refs: BTreeSet<u32> = wave.signals().iter().map(|s| s.signal_ref).collect();
    let (good, bad): (Vec<_>, Vec<_>) = (refs.iter())
        .map(|&r| wave.signal_values(r))
        .partition(Result::is_ok);
    assert!(!bad.is_empty() && good.len() > 100 * bad.len());
    for err in bad.into_iter().map(Result::unwrap_err) {
        assert!(format!("{err:#}").contains(&path), "{err:#}");
    }
    assert!(good.into_iter().all(|v| !v.unwrap().is_empty()));
}
