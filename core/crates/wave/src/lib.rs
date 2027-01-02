//! Waveform access via [wellen](https://github.com/ekiwi/wellen).
//!
//! Phase 0 scope: open a trace (VCD/FST/GHW, auto-detected) and walk its scope
//! hierarchy so the matcher (Phase 1) can map scope paths to NodeIds. Signal
//! values are decoded one signal at a time, but opening a VCD or GHW reads the
//! whole file; only FST leaves the value data on disk.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};

use anyhow::{anyhow, Context, Result};
use wellen::simple::Waveform;
use wellen::{
    Hierarchy, LoadOptions, Signal, SignalEncoding, SignalRef, SignalValueRef, States, VarType,
};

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

impl ValueKind {
    fn to_wire_u8(self) -> u8 {
        match self {
            Self::Bits => 0,
            Self::Real => 1,
            Self::String => 2,
            Self::Event => 3,
        }
    }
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

/// Inclusive Verilog bit range `[hi:lo]` (LSB = 0) for lazy Rust-side sub-bus slicing (#423).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BitSlice {
    pub hi: u32,
    pub lo: u32,
}

/// One pixel-decimated waveform segment matching `app/src/wave.ts` `Segment` (#423).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WindowSegment {
    pub t0: u64,
    pub t1: u64,
    pub value: String,
    pub merged: bool,
    pub last: bool,
    pub edge: bool,
    pub unknown: bool,
}

/// Pixel-decimated window of one signal (or sub-bus slice), bounded to O(width_px) segments (#423).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SignalWindow {
    pub kind: ValueKind,
    pub digital: bool,
    pub width: u32,
    pub has_samples: bool,
    pub max_time: u64,
    pub segments: Vec<WindowSegment>,
}

impl SignalWindow {
    /// Encode into the compact little-endian binary wire format for `tauri::ipc::Response` (#423).
    ///
    /// Layout:
    /// - Header (20 bytes):
    ///   - `[0]` version (`1`)
    ///   - `[1]` kind (`0=Bits, 1=Real, 2=String, 3=Event`)
    ///   - `[2]` flags (`bit0 = digital`, `bit1 = has_samples`)
    ///   - `[3]` reserved (`0`)
    ///   - `[4..8]` `width: u32` LE
    ///   - `[8..16]` `max_time: u64` LE
    ///   - `[16..20]` `seg_count: u32` LE
    /// - Repeated `seg_count` times:
    ///   - `t0: u64` LE, `t1: u64` LE, `flags: u8` (`bit0=merged, bit1=last, bit2=edge, bit3=unknown`),
    ///     `val_len: u32` LE, `val_utf8: [u8; val_len]`
    pub fn to_bytes(&self) -> Vec<u8> {
        let cap = 20
            + self
                .segments
                .iter()
                .map(|s| 21 + s.value.len())
                .sum::<usize>();
        let mut out = Vec::with_capacity(cap);
        out.push(1u8);
        out.push(self.kind.to_wire_u8());
        let hdr_flags = (u8::from(self.digital)) | (u8::from(self.has_samples) << 1);
        out.push(hdr_flags);
        out.push(0u8);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.max_time.to_le_bytes());
        out.extend_from_slice(&(self.segments.len() as u32).to_le_bytes());
        for seg in &self.segments {
            out.extend_from_slice(&seg.t0.to_le_bytes());
            out.extend_from_slice(&seg.t1.to_le_bytes());
            let sf = u8::from(seg.merged)
                | (u8::from(seg.last) << 1)
                | (u8::from(seg.edge) << 2)
                | (u8::from(seg.unknown) << 3);
            out.push(sf);
            out.extend_from_slice(&(seg.value.len() as u32).to_le_bytes());
            out.extend_from_slice(seg.value.as_bytes());
        }
        out
    }
}

/// Marker readout for one signal at exact 64-bit tick `t` (#423).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct MarkerValue {
    pub kind: ValueKind,
    /// Value held at `t` (or the post-transition value when `t` sits on a change).
    pub value: String,
    /// Pre-transition value when `t` lands exactly on a change after the first sample.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
}

/// One lane request inside a batched `values_at` query (#423).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalQuery {
    pub signal_ref: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice: Option<BitSlice>,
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

/// Format a value at change offset `idx`, applying an optional Verilog `[hi:lo]` slice
/// directly over `BitVecRef` bits without allocating the full-width string (#423).
fn sliced_value_text(value: SignalValueRef, slice: Option<BitSlice>) -> String {
    let Some(BitSlice { hi, lo }) = slice else {
        return value_text(value);
    };
    match value {
        SignalValueRef::BitVec(bv) => {
            let w = bv.width();
            if w == 0 {
                return String::new();
            }
            let h = hi.min(w - 1);
            if h < lo {
                return String::new();
            }
            let mut out = String::with_capacity((h - lo + 1) as usize);
            for bit in (lo..=h).rev() {
                out.push(bv.get_bit(bit).as_ascii());
            }
            out
        }
        _ => String::new(),
    }
}

/// Matches `app/src/wave.ts` unknown rules: for digital (1-bit) any non-0/1 state; for
/// multi-bit vectors any x/z/u/w state.
#[inline]
fn is_unknown_char(c: char, digital: bool) -> bool {
    if digital {
        c != '0' && c != '1'
    } else {
        matches!(c, 'x' | 'X' | 'z' | 'Z' | 'u' | 'U' | 'w' | 'W')
    }
}

#[inline]
fn value_has_unknown(value: SignalValueRef, digital: bool, slice: Option<BitSlice>) -> bool {
    let SignalValueRef::BitVec(bv) = value else {
        return false;
    };
    if bv.states() == States::Two {
        return false;
    }
    let w = bv.width();
    if w == 0 {
        return false;
    }
    let (lo, h) = match slice {
        Some(BitSlice { hi, lo }) => {
            let h = hi.min(w - 1);
            if h < lo {
                return false;
            }
            (lo, h)
        }
        None => (0, w - 1),
    };
    (lo..=h).any(|bit| is_unknown_char(bv.get_bit(bit).as_ascii(), digital))
}

#[inline]
fn digital_bit_at(value: SignalValueRef, slice: Option<BitSlice>) -> Option<char> {
    let SignalValueRef::BitVec(bv) = value else {
        return None;
    };
    let w = bv.width();
    if w == 0 {
        return None;
    }
    let bit = match slice {
        Some(BitSlice { hi, lo }) => {
            let h = hi.min(w - 1);
            if h < lo {
                return None;
            }
            lo
        }
        None => 0,
    };
    Some(bv.get_bit(bit).as_ascii())
}

/// Sparse index of change indices carrying unknown bits for one loaded signal (#423).
/// Avoids O(N) re-scans on zoomed-out windows while taking O(1) memory for 2-state
/// signals (most clocks/buses after reset).
enum UnknownIndex {
    None,
    All,
    Sparse(Vec<u32>),
}

impl UnknownIndex {
    fn build(signal: &Signal, kind: ValueKind, digital: bool) -> Self {
        if kind != ValueKind::Bits || signal.max_states() == Some(States::Two) {
            return Self::None;
        }
        let n = signal.time_indices().len();
        if n == 0 {
            return Self::None;
        }
        let data = signal.data();
        let mut indices = Vec::new();
        for i in 0..n {
            if value_has_unknown(data.get_value_at(i), digital, None) {
                indices.push(i as u32);
            }
        }
        if indices.is_empty() {
            Self::None
        } else if indices.len() == n {
            Self::All
        } else {
            Self::Sparse(indices)
        }
    }

    #[inline]
    fn any_in(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        match self {
            Self::None => false,
            Self::All => true,
            Self::Sparse(v) => {
                let pos = v.partition_point(|&idx| (idx as usize) < start);
                pos < v.len() && (v[pos] as usize) < end
            }
        }
    }
}

/// Half-width (px) of a bus transition's crossover + stroke width, matching `wave.ts` `REACH`.
const REACH: f64 = 4.0;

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
    /// Per-signal sparse unknown-sample index, built lazily on first `signal_window`
    /// and evicted alongside the signal in `unload_signals` (#423).
    unknown_cache: HashMap<u32, UnknownIndex>,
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

fn signal_kind_and_width(h: &Hierarchy, sr: SignalRef) -> (ValueKind, u32) {
    match h.get_signal_tpe(sr) {
        Some(SignalEncoding::BitVector(0)) => (ValueKind::Event, 0),
        Some(SignalEncoding::Real) => (ValueKind::Real, 0),
        Some(SignalEncoding::String) => (ValueKind::String, 0),
        Some(SignalEncoding::BitVector(w)) => (ValueKind::Bits, w),
        None => (ValueKind::Bits, 1),
    }
}

fn resolve_signal_ref(signal_ref: u32) -> Option<SignalRef> {
    (signal_ref < u32::MAX)
        .then(|| SignalRef::from_index(signal_ref as usize))
        .flatten()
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
        Ok(Self {
            path,
            wave,
            unknown_cache: HashMap::new(),
        })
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

    /// The largest raw timestamp in the trace's time table, or 0 for an empty trace (#423).
    pub fn max_time(&self) -> u64 {
        self.wave.time_table().last().copied().unwrap_or(0)
    }

    /// Ensure `sr` is loaded into wellen's signal store (no-op if already loaded).
    fn ensure_loaded(&mut self, sr: SignalRef) -> Result<()> {
        if self.wave.get_signal(sr).is_none() {
            guarded(&self.path, || self.wave.load_signals(&[sr]))?;
        }
        Ok(())
    }

    /// Load a signal (by its wellen signal-ref index) and return its value changes over
    /// the whole trace. Lazy: only the requested signal is materialized.
    pub fn signal_values(&mut self, signal_ref: u32) -> Result<SignalValues> {
        let Some(sr) = resolve_signal_ref(signal_ref) else {
            return Ok(SignalValues::default());
        };
        self.ensure_loaded(sr)?;
        let Some(signal) = self.wave.get_signal(sr) else {
            return Ok(SignalValues::default());
        };
        let (kind, _) = signal_kind_and_width(self.wave.hierarchy(), sr);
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

    /// Return a pixel-decimated window of `signal_ref` over `[t0, t1]` at `width_px` (#423).
    ///
    /// Produces at most `O(width_px)` segments while preserving `wave.ts` `#333` fidelity
    /// (transition edges, multi-change merged columns, hidden x/z detection, and lazy
    /// Verilog `[hi:lo]` sub-bus slicing). Uses exact 64-bit delta arithmetic so timestamps
    /// above `2^53` never lose tick precision.
    pub fn signal_window(
        &mut self,
        signal_ref: u32,
        t0: u64,
        t1: u64,
        width_px: u32,
        slice: Option<BitSlice>,
    ) -> Result<SignalWindow> {
        let max_time = self.max_time();
        let Some(sr) = resolve_signal_ref(signal_ref) else {
            return Ok(SignalWindow {
                max_time,
                ..SignalWindow::default()
            });
        };
        self.ensure_loaded(sr)?;
        let (kind, raw_width) = signal_kind_and_width(self.wave.hierarchy(), sr);
        // Sub-bus slice is only valid on bit vectors; non-bits return empty.
        if slice.is_some() && kind != ValueKind::Bits {
            return Ok(SignalWindow {
                kind,
                digital: false,
                width: 0,
                has_samples: false,
                max_time,
                segments: Vec::new(),
            });
        }
        let width = match slice {
            Some(BitSlice { hi, lo }) => {
                if raw_width == 0 {
                    0
                } else {
                    let h = hi.min(raw_width - 1);
                    if h < lo {
                        0
                    } else {
                        h - lo + 1
                    }
                }
            }
            None => raw_width,
        };
        let digital = kind == ValueKind::Bits && width <= 1;

        if slice.is_none() && !self.unknown_cache.contains_key(&signal_ref) {
            if let Some(signal) = self.wave.get_signal(sr) {
                let idx = UnknownIndex::build(signal, kind, digital);
                self.unknown_cache.insert(signal_ref, idx);
            }
        }

        let Some(signal) = self.wave.get_signal(sr) else {
            return Ok(SignalWindow {
                kind,
                digital,
                width,
                has_samples: false,
                max_time,
                segments: Vec::new(),
            });
        };
        let time_table = self.wave.time_table();
        let time_indices = signal.time_indices();
        let n = time_indices.len();
        let sig_max = time_indices
            .last()
            .and_then(|&ti| time_table.get(ti as usize).copied())
            .unwrap_or(0);
        let max_time = max_time.max(sig_max);
        if n == 0 {
            return Ok(SignalWindow {
                kind,
                digital,
                width,
                has_samples: false,
                max_time,
                segments: Vec::new(),
            });
        }

        // Exact delta math avoids precision loss when t0, t1 > 2^53.
        let w = width_px.max(1) as f64;
        let span = t1.saturating_sub(t0) as f64;
        let x_of = |t: u64| -> f64 {
            if span > 0.0 {
                ((t as i128 - t0 as i128) as f64 / span) * w
            } else {
                0.0
            }
        };
        let time_at = |k: usize| -> u64 { time_table[time_indices[k] as usize] };

        let end = time_indices.partition_point(|&ti| x_of(time_table[ti as usize]) <= w + REACH);
        let left =
            time_indices[..end].partition_point(|&ti| x_of(time_table[ti as usize]) <= -REACH);
        let mut i = left.saturating_sub(1);

        let data = signal.data();
        let unk_index = slice
            .is_none()
            .then(|| self.unknown_cache.get(&signal_ref))
            .flatten();
        let is_two_state = signal.max_states() == Some(States::Two);

        let mut segments = Vec::with_capacity((width_px as usize).min(n) + 8);
        while i < end {
            let seg_t0 = time_at(i);
            let next_col = x_of(seg_t0).floor() + 1.0;
            let hi = if end < n && x_of(time_at(end)) >= next_col {
                end
            } else {
                n
            };
            let j = i
                + 1
                + time_indices[i + 1..hi]
                    .partition_point(|&ti| x_of(time_table[ti as usize]) < next_col);
            let last = j == n;
            let seg_t1 = if last { t1.max(seg_t0) } else { time_at(j) };
            let merged = j - i > 1;
            let value = sliced_value_text(data.get_value_at(j - 1), slice);

            let edge = if digital {
                let mut flipped = false;
                let start_k = i.max(1);
                if start_k < j {
                    let mut prev_bit = digital_bit_at(data.get_value_at(start_k - 1), slice);
                    for k in start_k..j {
                        let cur_bit = digital_bit_at(data.get_value_at(k), slice);
                        if let (Some(pb), Some(cb)) = (prev_bit, cur_bit) {
                            if cb != pb && !is_unknown_char(pb, true) && !is_unknown_char(cb, true)
                            {
                                flipped = true;
                                break;
                            }
                        }
                        prev_bit = cur_bit;
                    }
                }
                flipped
            } else {
                // Non-digital: every change after index 0 draws a crossover, matching `wave.ts`.
                j > 1
            };

            let has_unk = if kind != ValueKind::Bits || is_two_state {
                false
            } else if let Some(idx) = unk_index {
                idx.any_in(i, j)
            } else {
                (i..j).any(|k| value_has_unknown(data.get_value_at(k), digital, slice))
            };
            let unknown = has_unk && (merged || x_of(seg_t1) - x_of(seg_t0) < 1.0);

            segments.push(WindowSegment {
                t0: seg_t0,
                t1: seg_t1,
                value,
                merged,
                last,
                edge,
                unknown,
            });
            i = j;
        }

        Ok(SignalWindow {
            kind,
            digital,
            width,
            has_samples: true,
            max_time,
            segments,
        })
    }

    /// Batch marker readout for `queries` at exact 64-bit tick `t` (or latest value when
    /// `t == None`, matching `valueAtMarker` in `wave.ts`) (#423).
    pub fn values_at(
        &mut self,
        queries: &[SignalQuery],
        t: Option<u64>,
    ) -> Result<Vec<MarkerValue>> {
        let mut to_load = Vec::new();
        for q in queries {
            if let Some(sr) = resolve_signal_ref(q.signal_ref) {
                if self.wave.get_signal(sr).is_none() && !to_load.contains(&sr) {
                    to_load.push(sr);
                }
            }
        }
        if !to_load.is_empty() {
            guarded(&self.path, || self.wave.load_signals(&to_load))?;
        }
        let time_table = self.wave.time_table();
        let mut out = Vec::with_capacity(queries.len());
        for q in queries {
            let Some(sr) = resolve_signal_ref(q.signal_ref) else {
                out.push(MarkerValue::default());
                continue;
            };
            let (kind, _) = signal_kind_and_width(self.wave.hierarchy(), sr);
            if q.slice.is_some() && kind != ValueKind::Bits {
                out.push(MarkerValue {
                    kind,
                    value: String::new(),
                    prev: None,
                });
                continue;
            }
            let Some(signal) = self.wave.get_signal(sr) else {
                out.push(MarkerValue {
                    kind,
                    value: String::new(),
                    prev: None,
                });
                continue;
            };
            let time_indices = signal.time_indices();
            let n = time_indices.len();
            if n == 0 {
                out.push(MarkerValue {
                    kind,
                    value: String::new(),
                    prev: None,
                });
                continue;
            }
            let data = signal.data();
            let Some(target) = t else {
                // Unset marker A → show the latest value in the trace.
                out.push(MarkerValue {
                    kind,
                    value: sliced_value_text(data.get_value_at(n - 1), q.slice),
                    prev: None,
                });
                continue;
            };
            let i = time_indices.partition_point(|&ti| time_table[ti as usize] < target);
            let on_edge = i < n && time_table[time_indices[i] as usize] == target;
            if on_edge && i > 0 {
                out.push(MarkerValue {
                    kind,
                    value: sliced_value_text(data.get_value_at(i), q.slice),
                    prev: Some(sliced_value_text(data.get_value_at(i - 1), q.slice)),
                });
            } else if on_edge {
                out.push(MarkerValue {
                    kind,
                    value: sliced_value_text(data.get_value_at(0), q.slice),
                    prev: None,
                });
            } else if i > 0 {
                out.push(MarkerValue {
                    kind,
                    value: sliced_value_text(data.get_value_at(i - 1), q.slice),
                    prev: None,
                });
            } else {
                out.push(MarkerValue {
                    kind,
                    value: String::new(),
                    prev: None,
                });
            }
        }
        Ok(out)
    }

    /// Closest value-change timestamp to `t` across `signal_refs` (ties prefer the earlier
    /// timestamp, matching `wave.ts` `nearestEdge`) (#423).
    pub fn nearest_edge(&mut self, signal_refs: &[u32], t: u64) -> Result<Option<u64>> {
        let mut to_load = Vec::new();
        for &r in signal_refs {
            if let Some(sr) = resolve_signal_ref(r) {
                if self.wave.get_signal(sr).is_none() && !to_load.contains(&sr) {
                    to_load.push(sr);
                }
            }
        }
        if !to_load.is_empty() {
            guarded(&self.path, || self.wave.load_signals(&to_load))?;
        }
        let time_table = self.wave.time_table();
        let mut best: Option<(u64, u64)> = None; // (distance, timestamp)
        let mut consider = |edge: u64| {
            let d = edge.abs_diff(t);
            let better = match best {
                None => true,
                Some((bd, bt)) => d < bd || (d == bd && edge < bt),
            };
            if better {
                best = Some((d, edge));
            }
        };
        for &r in signal_refs {
            let Some(sr) = resolve_signal_ref(r) else {
                continue;
            };
            let Some(signal) = self.wave.get_signal(sr) else {
                continue;
            };
            let time_indices = signal.time_indices();
            let n = time_indices.len();
            if n == 0 {
                continue;
            }
            let i = time_indices.partition_point(|&ti| time_table[ti as usize] < t);
            if i < n {
                consider(time_table[time_indices[i] as usize]);
            }
            if i > 0 {
                consider(time_table[time_indices[i - 1] as usize]);
            }
        }
        Ok(best.map(|(_, ts)| ts))
    }

    /// Release decoded change buffers held by wellen for `signal_refs` (#426).
    /// Safe for already-unloaded or out-of-range refs; a later `signal_values`
    /// or `signal_window` call transparently reloads the signal.
    pub fn unload_signals(&mut self, signal_refs: &[u32]) {
        for &r in signal_refs {
            self.unknown_cache.remove(&r);
        }
        let refs: Vec<SignalRef> = signal_refs
            .iter()
            .filter_map(|&r| resolve_signal_ref(r))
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
