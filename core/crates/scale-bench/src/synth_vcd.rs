//! Deterministic zero-dependency VCD generator for benchmarking high-toggle
//! waveform loading and serialization (`wave_load`, #419).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// Summary of a generated synthetic VCD file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SynthVcdMeta {
    pub clk_toggles: usize,
    pub bus_toggles: usize,
    pub bytes: u64,
}

/// Write a deterministic VCD at `path` containing a 1-bit `tb.top.clk` toggling
/// `clk_toggles` times and a 32-bit `tb.top.data_bus` changing every 5 ticks.
///
/// Runs fully offline with zero external dependencies and streams directly
/// through a `BufWriter` so generation uses constant memory.
pub fn write_synth_vcd(path: &Path, clk_toggles: usize) -> Result<SynthVcdMeta, String> {
    let clk_toggles = clk_toggles.max(1);
    let file = File::create(path).map_err(|e| format!("creating {}: {e}", path.display()))?;
    let mut w = BufWriter::with_capacity(256 * 1024, file);

    w.write_all(
        b"$timescale 1ns $end\n\
          $scope module tb $end\n\
          $scope module top $end\n\
          $var wire 1 ! clk $end\n\
          $var wire 32 \" data_bus [31:0] $end\n\
          $upscope $end\n\
          $upscope $end\n\
          $enddefinitions $end\n",
    )
    .map_err(|e| format!("writing VCD header: {e}"))?;

    let mut bus_toggles = 0usize;
    let mut state: u32 = 0x1234_5678;
    for t in 0..clk_toggles {
        writeln!(w, "#{t}").map_err(|e| format!("writing VCD time: {e}"))?;
        let bit = if t & 1 == 0 { b"0!\n" } else { b"1!\n" };
        w.write_all(bit)
            .map_err(|e| format!("writing VCD clk: {e}"))?;
        if t % 5 == 0 {
            // Simple xorshift32 so every 32-bit bus word is distinct (prevents
            // trivial run-length collapse in wellen).
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            writeln!(w, "b{state:032b} \"").map_err(|e| format!("writing VCD bus: {e}"))?;
            bus_toggles += 1;
        }
    }
    w.flush().map_err(|e| format!("flushing VCD: {e}"))?;
    drop(w);

    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Ok(SynthVcdMeta {
        clk_toggles,
        bus_toggles,
        bytes,
    })
}
