//! Waveform access via [wellen](https://github.com/ekiwi/wellen).
//!
//! Phase 0 scope: open a trace (VCD/FST/GHW, auto-detected) and walk its scope
//! hierarchy so the matcher (Phase 1) can map scope paths to NodeIds. Signal
//! values are decoded one signal at a time, but opening a VCD or GHW reads the
//! whole file; only FST leaves the value data on disk.

use std::panic::{catch_unwind, AssertUnwindSafe};

use anyhow::{anyhow, Context, Result};
use wellen::simple::Waveform;
use wellen::{Hierarchy, LoadOptions, SignalEncoding, SignalRef, SignalValueRef, VarType};

/// What the values of a signal are. A trace gives a signal one encoding, so it has one kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueKind {
    /// Binary digits, most significant first, or x, z and the other VHDL states.
    #[default]
    Bits,
    Real,
    String,
    /// Something that happens and has no value, so each of its values is empty.
    Event,
}

/// All value changes of a signal, in time order: `values[i]` holds from `times[i]` on.
/// Two arrays and not one of pairs: a busy signal has millions of changes, and an object for
/// each would take the frontend up to three times the memory (#360).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SignalValues {
    pub kind: ValueKind,
    pub times: Vec<u64>,
    pub values: Vec<String>,
}

fn value_text(value: SignalValueRef) -> String {
    match value {
        SignalValueRef::Event => String::new(),
        // `Display` writes 1e-12 with all its zeros, and `Debug` writes 3 as 3.0.
        SignalValueRef::Real(r) => {
            let text = format!("{r:?}");
            text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
        }
        v => v.to_string(),
    }
}

/// The trace's timescale: each raw tick of `SignalValues::times` equals `factor` of
/// `unit`. `unit` is a normalized short string (`"fs"`, `"ps"`, `"ns"`, `"us"`,
/// `"ms"`, `"s"`, …; `""` when unknown) so the frontend can scale time labels.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TraceTimescale {
    pub factor: u32,
    pub unit: String,
}

fn unit_str(u: wellen::TimescaleUnit) -> &'static str {
    use wellen::TimescaleUnit::*;
    match u {
        ZeptoSeconds => "zs",
        AttoSeconds => "as",
        FemtoSeconds => "fs",
        PicoSeconds => "ps",
        NanoSeconds => "ns",
        MicroSeconds => "us",
        MilliSeconds => "ms",
        Seconds => "s",
        Unknown => "",
    }
}

/// An open trace: the hierarchy, plus the source that signal values are loaded from.
///
/// Open a trace once and keep it: for VCD and GHW that source is the whole trace in
/// memory, so a second open costs as much as the first.
pub struct LoadedWave {
    path: String,
    wave: Waveform,
}

/// Summary of a trace's hierarchy — the Phase 0 smoke output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveSummary {
    pub scopes: usize,
    pub vars: usize,
    pub file_format: String,
}

/// One waveform variable, flattened for the matcher.
///
/// `var_ref` is wellen's stable per-variable handle (as a small int); it is the
/// key the matcher uses for the node ↔ signal index. `signal_ref` is the handle
/// for lazily loading values later (Phase 2+). Multiple vars can alias one
/// `signal_ref`, so the matcher keys on `var_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveVar {
    pub var_ref: u32,
    pub signal_ref: u32,
    pub full_name: String,
    pub is_parameter: bool,
}

fn is_parameter(t: VarType) -> bool {
    matches!(
        t,
        VarType::Parameter | VarType::RealParameter | VarType::EventParameter
    )
}

/// Call into wellen. It panics on some damaged traces, such as a VCD that ends right after
/// its header (#357), where the caller needs an error that names the file.
fn guarded<T>(path: &str, call: impl FnOnce() -> T) -> Result<T> {
    // What a panic leaves half done is wellen's cache of loaded signals, and a signal gets
    // there only once it is complete.
    catch_unwind(AssertUnwindSafe(call)).map_err(|panic| {
        let text = panic.downcast_ref::<String>().map(String::as_str);
        let text = text.or(panic.downcast_ref::<&str>().copied());
        let reason = text.unwrap_or("unknown reason");
        anyhow!("cannot read trace '{path}', it may be damaged: {reason}")
    })
}

impl LoadedWave {
    /// Open a waveform file, auto-detecting the format from its contents.
    pub fn open(path: &str) -> Result<Self> {
        // Validate the path up front: wellen panics (expect) on a file it
        // cannot open, so a missing/unreadable trace must be caught here.
        let meta =
            std::fs::metadata(path).with_context(|| format!("cannot open trace '{path}'"))?;
        if !meta.is_file() {
            anyhow::bail!("trace path '{path}' is not a file");
        }
        let read = || wellen::simple::read_with_options(path, &LoadOptions::default());
        let wave = guarded(path, read)?
            .map_err(|e| anyhow!("{e:?}"))
            .with_context(|| format!("opening waveform {path}"))?;
        let path = path.to_string();
        Ok(Self { path, wave })
    }

    /// Number of scopes (modules/blocks/interfaces) in the hierarchy, recursively.
    pub fn scope_count(&self) -> usize {
        let h = self.wave.hierarchy();
        h.scopes().map(|sr| 1 + h[sr].all_scopes(h).count()).sum()
    }

    /// Number of variables (signals) in the hierarchy, recursively.
    pub fn var_count(&self) -> usize {
        self.wave.hierarchy().all_vars().count()
    }

    /// Fully-qualified hierarchical names of every variable in the trace.
    /// These are the scope paths the Phase 1 matcher normalizes and maps.
    pub fn var_full_names(&self) -> Vec<String> {
        let h = self.wave.hierarchy();
        h.all_vars().map(|vr| h[vr].full_name(h)).collect()
    }

    /// Every variable flattened to a [`WaveVar`] — the matcher's input.
    pub fn signals(&self) -> Vec<WaveVar> {
        let h = self.wave.hierarchy();
        h.all_vars()
            .map(|vr| {
                let v = &h[vr];
                WaveVar {
                    var_ref: vr.index() as u32,
                    signal_ref: v.signal_ref().index() as u32,
                    full_name: v.full_name(h),
                    is_parameter: is_parameter(v.var_type()),
                }
            })
            .collect()
    }

    /// Direct access to the wellen hierarchy (for callers that need more).
    pub fn hierarchy(&self) -> &Hierarchy {
        self.wave.hierarchy()
    }

    /// The trace's timescale (tick → physical time), if the format declares one.
    pub fn timescale(&self) -> Option<TraceTimescale> {
        self.wave.hierarchy().timescale().map(|ts| TraceTimescale {
            factor: ts.factor,
            unit: unit_str(ts.unit).to_string(),
        })
    }

    /// Load a signal (by its wellen signal-ref index) and return its value changes over
    /// the whole trace. Lazy: only the requested signal is materialized.
    pub fn signal_values(&mut self, signal_ref: u32) -> Result<SignalValues> {
        let Some(sr) = (signal_ref < u32::MAX)
            .then(|| SignalRef::from_index(signal_ref as usize))
            .flatten()
        else {
            return Ok(SignalValues::default());
        };
        guarded(&self.path, || self.wave.load_signals(&[sr]))?;
        let Some(signal) = self.wave.get_signal(sr) else {
            return Ok(SignalValues::default());
        };
        let kind = match self.wave.hierarchy().get_signal_tpe(sr) {
            Some(SignalEncoding::BitVector(0)) => ValueKind::Event,
            Some(SignalEncoding::Real) => ValueKind::Real,
            Some(SignalEncoding::String) => ValueKind::String,
            Some(SignalEncoding::BitVector(_)) | None => ValueKind::Bits,
        };
        let time_table = self.wave.time_table();
        let (times, values) = signal
            .iter_changes()
            .filter_map(|(idx, val)| Some((*time_table.get(idx as usize)?, value_text(val))))
            .unzip();
        Ok(SignalValues {
            kind,
            times,
            values,
        })
    }

    /// Release decoded change buffers held by wellen for `signal_refs` (#426).
    /// Safe for already-unloaded or out-of-range refs; a later `signal_values`
    /// call transparently reloads the signal.
    pub fn unload_signals(&mut self, signal_refs: &[u32]) {
        let refs: Vec<SignalRef> = signal_refs
            .iter()
            .filter(|&&r| r < u32::MAX)
            .filter_map(|&r| SignalRef::from_index(r as usize))
            .filter(|&sr| self.wave.get_signal(sr).is_some())
            .collect();
        if !refs.is_empty() {
            self.wave.unload_signals(&refs);
        }
    }

    pub fn summary(&self) -> WaveSummary {
        WaveSummary {
            scopes: self.scope_count(),
            vars: self.var_count(),
            file_format: format!("{:?}", self.wave.hierarchy().file_format()),
        }
    }
}
