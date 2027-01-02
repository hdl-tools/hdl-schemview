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

#[test]
fn signal_window_bounds_segments_and_matches_full_history() {
    use svxprobe_wave::{BitSlice, SignalQuery};

    for ext in ["fst", "vcd"] {
        let mut wave = LoadedWave::open(&trace(ext)).expect("open trace");
        let max_t = wave.max_time();
        assert!(max_t > 0, "{ext}: max_time must be > 0");

        let clk = wave
            .signals()
            .into_iter()
            .find(|v| v.full_name.ends_with(".clk"))
            .expect("clk");
        let full = wave.signal_values(clk.signal_ref).expect("full clk");
        assert!(full.times.len() > 20);

        // Zoomed-out window at 40 px must bound segment count to O(width_px).
        let win = wave
            .signal_window(clk.signal_ref, 0, max_t, 40, None)
            .expect("clk window");
        assert_eq!(win.kind, ValueKind::Bits);
        assert!(win.digital);
        assert_eq!(win.width, 1);
        assert!(win.has_samples);
        assert!(win.segments.len() <= 50, "got {} segs", win.segments.len());
        assert!(win.segments.last().unwrap().last);
        assert!(win.segments.iter().any(|s| s.merged && s.edge));

        // Binary encoding header + segment framing matches the wire spec.
        let bytes = win.to_bytes();
        assert_eq!(bytes[0], 1); // version
        assert_eq!(bytes[1], 0); // Bits
        assert_eq!(bytes[2], 0b11); // digital | has_samples
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 1);
        assert_eq!(
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            win.max_time
        );
        assert_eq!(
            u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize,
            win.segments.len()
        );

        // Zoomed-in window over the first few changes reproduces exact samples.
        let t1 = full.times[4];
        let zoomed = wave
            .signal_window(clk.signal_ref, full.times[0], t1, 1000, None)
            .expect("zoomed window");
        assert!(!zoomed.segments[0].edge);
        assert_eq!(zoomed.segments[0].t0, full.times[0]);
        assert_eq!(zoomed.segments[0].value, full.values[0]);
        assert_eq!(zoomed.segments[1].t0, full.times[1]);
        assert_eq!(zoomed.segments[1].value, full.values[1]);
        assert!(zoomed.segments[1].edge);

        // Lazy sub-bus slicing on a multi-bit signal agrees with manual slicing.
        let bus = wave
            .signals()
            .into_iter()
            .find(|v| v.full_name.ends_with(".mem_addr"))
            .expect("mem_addr");
        let bus_full = wave.signal_values(bus.signal_ref).expect("full bus");
        let slice = BitSlice { hi: 7, lo: 0 };
        let q = [
            SignalQuery {
                signal_ref: bus.signal_ref,
                slice: None,
            },
            SignalQuery {
                signal_ref: bus.signal_ref,
                slice: Some(slice),
            },
            SignalQuery {
                signal_ref: bus.signal_ref,
                slice: Some(BitSlice { hi: 0, lo: 0 }),
            },
        ];
        // Test at a transition timestamp.
        let edge_t = bus_full.times[1];
        let mv = wave.values_at(&q, Some(edge_t)).expect("values_at edge");
        assert_eq!(mv[0].value, bus_full.values[1]);
        assert_eq!(mv[0].prev.as_deref(), Some(bus_full.values[0].as_str()));
        let w = bus_full.values[1].len();
        assert_eq!(mv[1].value, &bus_full.values[1][w - 8..w]);
        assert_eq!(mv[1].prev.as_deref(), Some(&bus_full.values[0][w - 8..w]));
        assert_eq!(mv[2].value, &bus_full.values[1][w - 1..w]);

        // Unset marker (`None`) returns latest values.
        let latest = wave.values_at(&q, None).expect("values_at latest");
        assert_eq!(latest[0].value, *bus_full.values.last().unwrap());
        assert_eq!(latest[0].prev, None);

        // 1-bit slice produces digital window, 8-bit slice produces non-digital bus window.
        let bit_win = wave
            .signal_window(
                bus.signal_ref,
                0,
                max_t,
                200,
                Some(BitSlice { hi: 0, lo: 0 }),
            )
            .expect("1-bit slice window");
        assert!(bit_win.digital);
        assert_eq!(bit_win.width, 1);

        let byte_win = wave
            .signal_window(bus.signal_ref, 0, max_t, 200, Some(slice))
            .expect("8-bit slice window");
        assert!(!byte_win.digital);
        assert_eq!(byte_win.width, 8);
        assert!(byte_win.segments.iter().all(|s| s.value.len() == 8));

        // nearest_edge prefers earlier on exact tie.
        let mid = (full.times[0] + full.times[1]) / 2;
        let snapped = wave
            .nearest_edge(&[clk.signal_ref], mid)
            .expect("nearest_edge");
        if (full.times[1] - mid) == (mid - full.times[0]) {
            assert_eq!(snapped, Some(full.times[0]));
        } else {
            assert!(snapped == Some(full.times[0]) || snapped == Some(full.times[1]));
        }
    }
}

#[test]
fn signal_window_preserves_unknowns_and_exact_64bit_timestamps() {
    use svxprobe_wave::SignalQuery;

    // Timestamps well past 2^53 (Number.MAX_SAFE_INTEGER = 9_007_199_254_740_991)
    // where f64/JS Number loses single-tick precision (#423).
    let base: u64 = (1u64 << 55) + 100;
    let t0 = base;
    let t1 = base + 1;
    let t2 = base + 2;
    let t3 = base + 3;
    let t4 = base + 1000;
    let vcd = format!(
        "$timescale 1fs $end\n\
         $scope module tb $end\n\
         $var wire 1 ! clk $end\n\
         $var wire 4 \" bus $end\n\
         $upscope $end\n\
         $enddefinitions $end\n\
         #{t0}\n0!\nb0000 \"\n\
         #{t1}\n1!\nb01x0 \"\n\
         #{t2}\n0!\nb1010 \"\n\
         #{t3}\n1!\nb1111 \"\n\
         #{t4}\n0!\nb0001 \"\n"
    );
    let path = damaged("exact64.vcd", vcd.as_bytes());
    let mut wave = LoadedWave::open(&path).expect("open exact64 vcd");
    assert_eq!(wave.max_time(), t4);

    let sigs = wave.signals();
    let clk = sigs
        .iter()
        .find(|s| s.full_name == "tb.clk")
        .unwrap()
        .signal_ref;
    let bus = sigs
        .iter()
        .find(|s| s.full_name == "tb.bus")
        .unwrap()
        .signal_ref;

    // Zoomed in around [t0, t3] must separate t0, t1, t2, t3 cleanly even above 2^53!
    let zoomed = wave
        .signal_window(clk, t0, t3, 300, None)
        .expect("zoomed 64b");
    let seg_times: Vec<u64> = zoomed.segments.iter().map(|s| s.t0).collect();
    assert_eq!(seg_times, vec![t0, t1, t2, t3]);

    // Zoomed out over [t0, t4] merges t0..t3 into pixel column 0 and preserves the hidden `x`!
    let merged = wave
        .signal_window(bus, t0, t4, 100, None)
        .expect("merged unk");
    assert!(merged.segments[0].merged);
    assert!(
        merged.segments[0].unknown,
        "hidden x in merged column must set unknown flag"
    );
    assert_eq!(merged.segments[0].value, "1111");

    // values_at & nearest_edge keep exact 64-bit ticks.
    let mv = wave
        .values_at(
            &[
                SignalQuery {
                    signal_ref: clk,
                    slice: None,
                },
                SignalQuery {
                    signal_ref: bus,
                    slice: None,
                },
            ],
            Some(t2),
        )
        .expect("values_at t2");
    assert_eq!(mv[0].value, "0");
    assert_eq!(mv[0].prev.as_deref(), Some("1"));
    assert_eq!(mv[1].value, "1010");
    assert_eq!(mv[1].prev.as_deref(), Some("01x0"));

    assert_eq!(wave.nearest_edge(&[clk], t2).unwrap(), Some(t2));
    // Exact tie between t1 and t3 when querying t2 on a signal that only changes at t1/t3:
    // here clk changes at t0,t1,t2,t3, so midpoint of t3 and t4 (base+501) is closer to t3.
    assert_eq!(wave.nearest_edge(&[clk], base + 501).unwrap(), Some(t3));
    let _ = std::fs::remove_file(&path);
}
