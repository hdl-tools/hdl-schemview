<img src="app/src/logo.svg" width="96" align="right" alt="The hdl-schemview logo: a probe line through a line of code, a schematic box and a waveform">

# hdl-schemview

**An open, focused, RTL-level SystemVerilog cross-probe tool.**

[![CI](https://github.com/hdl-tools/hdl-schemview/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/hdl-tools/hdl-schemview/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/hdl-tools/hdl-schemview)](https://github.com/hdl-tools/hdl-schemview/releases/latest)
[![License: MIT](https://img.shields.io/github/license/hdl-tools/hdl-schemview)](LICENSE)

![The desktop app: the bus "valid" signal highlighted in the schematic of a memory module, above a waveform of the same bus](docs/images/schematic-waveform.png)

`hdl-schemview` links three views of a digital design and keeps them in sync:

- **Source** — the SystemVerilog text (file:line:col, lexical scopes).
- **Schematic** — a generated, navigable diagram of the elaborated design.
- **Waveform** — simulation traces (VCD/FST/GHW; user-supplied readers for others are planned).

Right-click a signal in the source or the schematic to show it in the other view or add
it to the waveform. Here is the signal highlighted above after choosing **Show in source**:

![The source pane with the declaration of "valid" highlighted, above the same waveform](docs/images/source-waveform.png)

Going the other way, from a waveform signal to its source and schematic, works in the
`svxprobe` command line ([Try it](#try-it)) but has no gesture in the app yet.

The commercial equivalents are Synopsys Verdi and Cadence Indago; we are **not**
matching their breadth. We are building a focused, open, RTL-level tool by
composing existing best-in-class components.

## The four goals

1. **Full SystemVerilog elaboration** — via [slang](https://github.com/MikePopoloski/slang) (IEEE 1800-2023, through elaboration).
2. **Scalable visualization** — hierarchical, on-demand schematics that survive a real SoC.
3. **Accurate source / schematic / waveform cross-probing** — lookups against one elaborated model, not heuristics.
4. **VCD, FST & GHW support plus user-brought plugins** — built-in [wellen](https://github.com/ekiwi/wellen); user readers (e.g. FSDB) will load out-of-process so no proprietary bits ship (Phase 5, not built yet).

## The one principle that governs the design

**The elaborated hierarchy is the single source of truth. Source, schematic, and
waveform are three *projections* of it.** Source and waveform get bidirectional
maps *to* the elaborated model; the schematic *is* the elaborated model rendered.
Get this right and cross-probing is lookups, not guesswork.

```mermaid
flowchart TB
    M(["Elaborated hierarchy<br/>the single source of truth"])
    S["Source<br/>file, line, column"]
    G["Schematic<br/>the model, drawn"]
    W["Waveform<br/>VCD, FST, GHW"]
    S <-->|"source index"| M
    M <-->|"node ids"| G
    M <-->|"signal matcher"| W
```

### How a design gets on screen

```mermaid
flowchart LR
    RTL["SystemVerilog<br/>+ filelist"] --> E["elaborate/<br/>slang via pyslang"]
    E --> J[("hierarchy.json")]
    J --> C["core/<br/>Rust model + indices"]
    T[("Simulation trace")] --> C
    C --> A["app/<br/>Tauri desktop app"]
    C --> L["svxprobe<br/>command line"]
```

`elaborate/` is the pyslang harness that emits the model JSON. `core/` is the Rust
workspace: model, ingest, matcher, cross-probe, schematic, session logic and the
`svxprobe` CLI. `app/` is the desktop app. See
[docs/architecture.md](docs/architecture.md) for how they fit together.

## Status

**Phases 0–3e done — all three views are linked in a desktop GUI.** The Phase 1 matcher
gate passed (project GO), and **Phase 4 — scalability hardening — is active** and
measurement-first: the benchmark landed before any storage change. Phase detail is in
[docs/ROADMAP.md](docs/ROADMAP.md); the measured numbers are in
[docs/benchmarking.md](docs/benchmarking.md).

```mermaid
flowchart LR
    P0["0-1<br/>Model + matcher"] --> P2["2<br/>Source and wave"] --> P3["3-3e<br/>Schematic + desktop app"] --> P4["4<br/>Scalability"] --> P5["5<br/>Reader plugins"] --> P6["6<br/>Packaging + docs"]
    classDef done fill:#0b6b1d,stroke:#0b6b1d,color:#ffffff
    classDef active fill:#1b64be,stroke:#1b64be,color:#ffffff
    classDef open fill:#ffffff,stroke:#666666,color:#191919,stroke-dasharray:4 3
    class P0,P2,P3 done
    class P4 active
    class P5,P6 open
```

Green is done, blue is active, dashed is open.

### Measured numbers

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/numbers-dark.svg">
  <img alt="100% of trace signals matched; 1.1 GB peak memory for a 1M-node load; 3.1 ms to trace a 59,049-load net. Opening a model takes 0.57 s the first time and 0.15 s from cache at 100K nodes, and 4.12 s and 1.41 s at 1M nodes." src="docs/images/numbers-light.svg">
</picture>

The matcher figure is from the committed fixture and is checked in CI. The rest are single
runs on synthetic designs: load times and memory on a 16 GB desktop (2026-07-26), the trace
on a slower machine (2026-08-01). Opening from cache has become faster since: a later
change took about 30% off at 1M nodes, measured on another machine. Method and full tables:
[docs/benchmarking.md](docs/benchmarking.md).

### What it does beyond the three panes

- **Two schematic projections.** The default drills a module to **process level** — one
  box per `always`/`assign`. Flip a Settings toggle and combinational blocks dissolve
  into **gate-level** primitives drawn as IEEE distinctive glyphs, with folded
  inverters, inline constant/parameter tie values, and `case` statements shown as mux
  trees. Both are projections of the same model, so cross-probe works identically in
  either ([ADR 0005](docs/decisions/0005-optional-gate-level-projection.md)).

  | Process level (default) | Gate level |
  | --- | --- |
  | ![A multiply-accumulate module drawn as two plain assign boxes](docs/images/process-level.png) | ![The same module drawn with a multiplier and an adder](docs/images/gate-level.png) |

- **Signal tracing.** Trace mode walks fan-in/fan-out from any signal, accumulating the
  cone step by step across module boundaries, with every level-of-detail cap shown rather
  than applied silently ([ADR 0010](docs/decisions/0010-schematic-trace-mode.md)).

  ![Trace mode showing what drives and reads mem_valid, inside the core and across its boundary to the bus](docs/images/trace-mode.png)

- **HLS C/C++ ↔ RTL tracing.** For designs generated by an HLS tool, a C/C++ pane traces
  to and from the generated RTL using the tool's *own* provenance comments — never
  inferred ([ADR 0006](docs/decisions/0006-hls-cpp-rtl-source-tracing.md)).
- **A source pane that knows what it's showing.** Lexical syntax highlighting for
  SystemVerilog and C/C++, with identifiers colored by what the *elaboration* resolved
  them to — so a click on a signal's **usage** inside a process resolves to the signal,
  not the process ([ADR 0007](docs/decisions/0007-model-driven-semantic-name-coloring.md),
  [ADR 0008](docs/decisions/0008-lexical-source-highlighting.md)).
- **Detachable, independent panes.** Schematic and waveform panes pop out into their own
  windows; each keeps its own scope, its own trace, and its own signal picker.
- **A waveform pane built for reading.** Collapsible lane groups with drag reordering,
  A/B markers with Δ, per-signal radix, derived sub-buses, and FSM **state names**
  decoded from the model's enum table.

## Install

Download the build for your system from the
[latest release](https://github.com/hdl-tools/hdl-schemview/releases/latest):

| System | File |
| --- | --- |
| Windows (x64) | `*_x64-setup.exe` |
| Debian, Ubuntu | `*_amd64.deb` |
| Fedora | `*.x86_64.rpm` |
| Other Linux (x64) | `*_amd64.AppImage` |
| macOS (Apple silicon) | `*_aarch64.dmg` (built in CI, not yet tested on a real Mac) |

> **v0.2.0 on Linux** needs glibc 2.39 or later (Ubuntu 24.04 or newer), and its `.deb` and
> `.rpm` install the command as `hdl-schemview-app`. Both are fixed on `main` for the next
> release: glibc 2.35 (Ubuntu 22.04) will be enough, and the command will be `hdl-schemview`.

To load RTL straight from a filelist, the app also needs the elaboration harness, which
these builds do not include. Without it you can still open a `hierarchy.json` made
elsewhere. [app/README.md](app/README.md) covers launching, the harness and offline use;
if none of these files suit your machine, see
[docs/building-from-source.md](docs/building-from-source.md).

## Documentation

| Doc | What's in it |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | The three trees, the data flow, what each Rust crate owns, and the Tauri command surface |
| [docs/data-model.md](docs/data-model.md) | The elaborated node model, the schematic DTOs, and the three-way wire-format sync rule |
| [docs/frontend.md](docs/frontend.md) | `app/src` internals — panes, the selection bus, ELK layout, waveform lanes, source tokenizing |
| [docs/development.md](docs/development.md) | Where every command lives, the toolchain pins, and what each CI workflow runs |
| [docs/building-from-source.md](docs/building-from-source.md) | Building and **installing** it yourself when the released artifacts do not fit your machine — glibc floor, per-path prerequisites, troubleshooting |
| [docs/ROADMAP.md](docs/ROADMAP.md) | The phased execution plan, gates, non-goals and risk register |
| [docs/benchmarking.md](docs/benchmarking.md) | The scalability runbook and the measured findings that gate the open Phase-4 decisions |
| [docs/fixtures.md](docs/fixtures.md) | The two-tier fixture policy, regeneration, and the pinned tool versions |
| [docs/releasing.md](docs/releasing.md) | Cutting a tagged release and verifying the artifacts |
| [docs/decisions/](docs/decisions/) | Architecture decision records, indexed |
| [app/README.md](app/README.md) | Running the desktop app: launch flags, tests, bundling, offline install |
| [elaborate/README.md](elaborate/README.md) | The pyslang harness: setup, usage, and the full flag table |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute and the full PR gate command block |
| [AGENTS.md](AGENTS.md) | Orientation for coding agents working in this repo |

## Try it

The project go/no-go was the **Phase 1 matcher gate**: on the frozen fixture,
≥ 95% of design-scope signals matched with zero mystery misses, against both FST
and VCD. The matcher clears it at **100% on both formats** (DUT anchor
auto-detected), enforced in CI:

```bash
cd core
cargo run --bin svxprobe -- match \
    ../fixtures/picorv32_soc/golden/hierarchy.json \
    ../fixtures/picorv32_soc/traces/picorv32_soc.fst \
    --excluded ../fixtures/picorv32_soc/excluded_scopes.txt
```

**Cross-probe (Phase 2)** — resolve one view's selection and see the others.
Run from the repo root so `--source` can read the RTL. `--bin svxprobe` is required:
`core/` is a virtual workspace with several binaries, so a bare `cargo run` there
cannot pick one.

```bash
C="--bin svxprobe --manifest-path core/Cargo.toml"
P="probe fixtures/picorv32_soc/golden/hierarchy.json fixtures/picorv32_soc/traces/picorv32_soc.fst --excluded fixtures/picorv32_soc/excluded_scopes.txt"

# waveform signal → source location
cargo run $C -- $P --signal tb.dut.g_lane[0].bus.valid

# source position inside a generate loop → picker; --context steers the anchor
cargo run $C -- $P --source picorv32_soc.sv:27:29
cargo run $C -- $P --source picorv32_soc.sv:27:29 --context picorv32_soc.g_lane[1]
```

## Development setup

The project is polyglot: a Rust core, a Python (pyslang) elaboration harness, and
Verilator for generating fixture traces.

> Just want it **running on your machine** — because the released `.deb`/AppImage
> refuses to load on your glibc, or there is no artifact for your platform? That is a
> different job from setting up to contribute:
> **[docs/building-from-source.md](docs/building-from-source.md)** covers it end to end,
> including which prerequisites each build path actually needs and how to install what
> you built.

### Option A — Nix (most reproducible)

A flake provides a dev shell with a pinned Verilator plus the Rust and Python
toolchains. Its `nixpkgs` is pinned by a committed `flake.lock`, and its Rust
version is read out of `rust-toolchain.toml` at evaluation time — so the
shell's compiler and the rustup pin cannot drift apart:

```bash
nix develop            # full shell: verilator + rust + the packaged harness + jq
nix develop .#verilator  # just a pinned Verilator (for trace regen)
```

The CLI is also a package, so you can build or run it without a checkout:

```bash
nix run   github:hdl-tools/hdl-schemview#svxprobe -- --help
nix build .#svxprobe && ./result/bin/svxprobe --help
nix flake check        # mirrors the Rust PR gate: fmt + clippy + test
```

Downstream flakes can consume the package via `overlays.default`. The Python harness
**is** packaged too (`packages.svxprobe-elaborate`, built from source including `pyslang`),
so the dev shell is self-contained — no `uv sync`, no PyPI fetch at run time (#280). `uv`
remains the supported path for contributors without Nix. See
[docs/development.md](docs/development.md) §Toolchain pins.

### Option B — per-language tools

```bash
cd core && cargo test --all                   # Rust; toolchain pinned by rust-toolchain.toml
cd app  && npm ci && npm test            # Frontend
cd elaborate && uv sync && uv run pytest -q   # Python harness
```

Per-language detail lives beside the code: [`app/README.md`](app/README.md) for the
desktop app, [`elaborate/README.md`](elaborate/README.md) for the harness and its full
flag table, and [`docs/development.md`](docs/development.md) for the command index and
CI. The complete pre-PR gate block is in [CONTRIBUTING.md](CONTRIBUTING.md).

**Verilator** (for regenerating fixture traces) — via Nix (pinned, above). An apt
Verilator 5.x also builds the traces, but the reproducibility check needs the pin
([`docs/fixtures.md`](docs/fixtures.md#pinned-tooling)):

```bash
bash fixtures/regen.sh picorv32_soc              # regenerate VCD + FST
bash fixtures/verify_reproducible.sh picorv32_soc # check committed traces still reproduce
```

See **[docs/fixtures.md](docs/fixtures.md)** for the two-tier fixture policy and
the full list of pinned tool versions.

## License

MIT — see [LICENSE](LICENSE).
