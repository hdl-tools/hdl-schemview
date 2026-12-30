//! Load the committed tier-1 traces (both FST and VCD) via wellen.

use std::collections::BTreeSet;
use std::path::PathBuf;

use svxprobe_wave::{LoadedWave, SignalValues, ValueKind};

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

/// The values of the signal `name` in the trace at `path`.
fn values(path: &str, name: &str) -> SignalValues {
    let mut w = LoadedWave::open(path).expect("open trace");
    let var = w.signals().into_iter().find(|v| v.full_name == name);
    let var = var.unwrap_or_else(|| panic!("no {name} in {path}"));
    w.signal_values(var.signal_ref).unwrap()
}

fn changes(kind: ValueKind, pairs: &[(u64, &str)]) -> SignalValues {
    SignalValues {
        kind,
        times: pairs.iter().map(|p| p.0).collect(),
        values: pairs.iter().map(|p| p.1.to_string()).collect(),
    }
}

#[test]
fn verilator_traces_say_what_kind_of_value_a_signal_has() {
    for ext in ["vcd", "fst"] {
        let path = format!(
            "{}/../../../fixtures/value_kinds/traces/value_kinds.{ext}",
            env!("CARGO_MANIFEST_DIR")
        );
        let read = |name: &str| values(&path, &format!("value_kinds.{name}"));
        let volts = [
            (0, "0"),
            (1, "1"),
            (2, "1.5"),
            (3, "3"),
            (4, "-1.25e-12"),
            (5, "1e30"),
        ];
        assert_eq!(read("volts"), changes(ValueKind::Real, &volts), "{ext}");
        let stamp = [(0, "0"), (3, "3")];
        assert_eq!(read("stamp"), changes(ValueKind::Real, &stamp), "{ext}");
        let done = [(2, ""), (4, "")];
        assert_eq!(read("done"), changes(ValueKind::Event, &done), "{ext}");
        let code = [(0, "0000"), (1, "0001"), (4, "1001")];
        assert_eq!(read("code"), changes(ValueKind::Bits, &code), "{ext}");
        let flag = [(0, "0"), (1, "1")];
        assert_eq!(read("flag"), changes(ValueKind::Bits, &flag), "{ext}");
    }
}

// Verilator traces no strings, so this trace is written by hand.
#[test]
fn a_string_is_told_from_bits_even_when_it_looks_like_them() {
    let path = std::env::temp_dir().join(format!("svxprobe-wave-kinds-{}.vcd", std::process::id()));
    let vcd = "$timescale 1ns $end\n$scope module t $end\n\
               $var string 1 ! s $end\n$var real 64 \" r $end\n\
               $var wire 4 # b $end\n$var wire 1 % quiet $end\n\
               $upscope $end\n$enddefinitions $end\n\
               #0\ns101 !\nrnan \"\nb1x #\n#5\ns !\nr-inf \"\nbz #\n\
               #9\nstwo\\x20words !\nr0.10000000000000001 \"\n";
    std::fs::write(&path, vcd).unwrap();
    let path = path.to_str().unwrap();
    let text = [(0, "101"), (5, ""), (9, "two words")];
    assert_eq!(values(path, "t.s"), changes(ValueKind::String, &text));
    let real = [(0, "NaN"), (5, "-inf"), (9, "0.1")];
    assert_eq!(values(path, "t.r"), changes(ValueKind::Real, &real));
    let bits = [(0, "001x"), (5, "zzzz")];
    assert_eq!(values(path, "t.b"), changes(ValueKind::Bits, &bits));
    assert_eq!(values(path, "t.quiet"), changes(ValueKind::Bits, &[]));
    std::fs::remove_file(path).unwrap();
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
    assert!(good.into_iter().all(|v| !v.unwrap().times.is_empty()));
}

#[test]
fn unloaded_signals_release_and_reload_cleanly() {
    for ext in ["fst", "vcd"] {
        let mut wave = LoadedWave::open(&trace(ext)).expect("open trace");
        let sig = wave
            .signals()
            .into_iter()
            .find(|v| v.full_name.ends_with(".clk"))
            .expect("clk signal");
        let first = wave.signal_values(sig.signal_ref).expect("initial load");
        assert!(!first.times.is_empty());

        // Unloading frees the decoded buffer; repeating or passing out-of-range refs is a no-op.
        wave.unload_signals(&[sig.signal_ref, u32::MAX]);
        wave.unload_signals(&[sig.signal_ref]);

        // Reloading afterwards returns identical values.
        let reloaded = wave.signal_values(sig.signal_ref).expect("reload");
        assert_eq!(reloaded, first, "{ext}");
    }
}
