# Images

| File | What it shows | Source |
| --- | --- | --- |
| `schematic-waveform.png`, `source-waveform.png` | `bus.valid` selected in the schematic, then the same signal in source | `fixtures/picorv32_soc` |
| `trace-mode.png` | A fan-in/fan-out trace of `mem_valid` | `fixtures/picorv32_soc` |
| `process-level.png`, `gate-level.png` | One module under both schematic projections | `fixtures/hls_min` |
| `numbers-light.svg`, `numbers-dark.svg` | The README's measured numbers | [`benchmarking.md`](../benchmarking.md) |

The logo is `app/src/logo.svg`. [`app/README.md`](../../app/README.md) says how the app's
icons are made from it.

The screenshots are the real frontend over the real Rust session logic, captured in
Chromium rather than in the packaged Tauri window, so window borders and fonts can differ.
Retake them when a pane's appearance changes. When a figure in `benchmarking.md` that the
SVGs quote is re-measured, update both SVGs and the caption in the README.
