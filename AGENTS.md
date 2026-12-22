# AGENTS.md — hdl-schemview

> Orientation for any coding agent working in this repo: what this is, where things live,
> which gates apply, and which doc to open next. Reference detail lives in `docs/` — this
> file routes you there rather than restating it.

## What this is

`hdl-schemview` is an **open, focused, RTL-level SystemVerilog cross-probe tool**. It
links three views of a design. Click a signal in the source or the schematic to highlight
it; right-click it to show it in the other view or add it to the waveform:

- **Source** — SystemVerilog text (file:line:col, lexical scopes).
- **Schematic** — generated, navigable diagram of the elaborated design.
- **Waveform** — sim traces (VCD/FST/GHW via `wellen`; user plugins out-of-process).

Not Verdi/Indago breadth — a focused tool composed from best-in-class parts
(`slang`/`pyslang` elaboration, `wellen` traces, `elkjs` layout).

**Governing principle:** the elaborated hierarchy is the single source of truth; source,
schematic and waveform are three _projections_ of it. Source and waveform map *to* the
model; the schematic *is* the model rendered. Cross-probing is lookups, not heuristics —
**never reintroduce guesswork or string-matching where a model lookup exists.**

## Where things live

Polyglot monorepo, three trees:

```
core/        Rust workspace — model, ingest, matching, cross-probe, schematic, GUI logic, CLI
app/         Tauri 2 desktop app — vanilla TS + Vite frontend + thin Rust shell
elaborate/   Python (pyslang) elaboration harness — produces the golden model JSON
fixtures/    Committed golden hierarchy + VCD/FST traces (picorv32_soc)
docs/        Roadmap, runbooks, ADRs
flake.nix    Nix flake: packages/apps.{svxprobe,svxprobe-elaborate}, checks, overlays, dev shells
nix/         Package derivations the flake imports (pyslang, harness, frontend, app)
```

Data flow, end to end:

```
SystemVerilog RTL
  └─ elaborate/ (pyslang)          → hierarchy.json (schema-validated model document)
       └─ core/crates/ingest       → Design (deserialize + referential-integrity check)
            └─ core/crates/model    → indices: path_index, src_index, wave_index
                 ├─ schematic       → SchematicGraph (scope_graph / expand / cone / trace)
                 ├─ xprobe          → cross-probe resolution
                 └─ wave            → trace SignalValues (wellen)
                      └─ gui        → Session + serializable DTOs (UI-toolkit-free, CI-testable)
                           └─ app/src-tauri/src/lib.rs  → #[tauri::command]s over sessions
                                └─ app/src/api.ts         → typed invoke() wrappers
                                     └─ app/src/main.ts    → CSS-grid panes + tab groups
```

### Which doc to open

| Working on… | Read |
| --- | --- |
| Rust crates, the Tauri command surface, how it all fits | [`docs/architecture.md`](docs/architecture.md) |
| Node model, `NodeKind`, schematic DTOs, the wire format | [`docs/data-model.md`](docs/data-model.md) |
| `app/src` internals — panes, bus, ELK, waveform, source | [`docs/frontend.md`](docs/frontend.md) |
| Running the app, launch flags, bundling | [`app/README.md`](app/README.md) |
| Building/installing from source on an unsupported host | [`docs/building-from-source.md`](docs/building-from-source.md) |
| Harness flags (`--gate-level`, `--name-refs`, `--hls-*`) | [`elaborate/README.md`](elaborate/README.md) |
| Commands, PR gates, CI workflows | [`docs/development.md`](docs/development.md) + [`CONTRIBUTING.md`](CONTRIBUTING.md) |
| Why something is the way it is | [`docs/decisions/`](docs/decisions/) (indexed) |
| Phase status, what's next | [`docs/ROADMAP.md`](docs/ROADMAP.md) |
| Scalability numbers | [`docs/benchmarking.md`](docs/benchmarking.md) |
| Fixtures, the matcher gate threshold | [`docs/fixtures.md`](docs/fixtures.md) |
| Cutting a release | [`docs/releasing.md`](docs/releasing.md) |

## Commands

Full gate block: [`CONTRIBUTING.md`](CONTRIBUTING.md). Command index:
[`docs/development.md`](docs/development.md). The loops you'll actually run:

```bash
# Rust (from core/) — the PR gates
cargo test --all
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo run --bin svxprobe -- match <model> <trace>   # >=95% hit-rate is a hard gate

# Frontend (from app/)
npm test              # Vitest — default env is node; DOM suites opt into happy-dom
npm run build         # tsc && vite build
npm run tauri dev     # Tauri window + Vite HMR

# Python harness (from elaborate/, uv-managed)
uv sync && uv run pytest -q
uv run svxprobe-elaborate --top <top> -f <filelist.f> -o <out.json>

# Nix (from repo root)
nix develop           # verilator + the pinned rust + the packaged harness + jq
nix flake check       # mirrors the Rust gate through the flake
```

`core/` is a virtual workspace with several binaries, so `--bin svxprobe` is required —
a bare `cargo run` there cannot pick one.

## Workflow gates

- **Review before commit.** Never commit on the user's behalf without an explicit review
  pass. Before any `git commit`, show the diff (`git diff`/`git status`); when the change
  affects schematic/source/waveform views, also let the user verify it **visually**
  (`npm run tauri dev` / `npm run dev` or a screenshot). Wait for explicit go-ahead.
  "Implement X" is not standing approval to commit X.
- **Keep docs in sync in the same change.** After opening a PR (or landing a change that
  alters architecture, commands, DTOs, gates or workflow), update the relevant `docs/*`
  and this file. Treat doc updates as part of the PR, not a follow-up.
- **Label created issues.** Always attach existing labels (`gh label list`) — type
  (`bug`, `enhancement`/`feature`), area (`schematic`, `frontend`, `model`, `docs`), and
  an **effort** label (`effort/S|M|L` or `effort/xs…xl`, sized by files/layers touched).
  Create a label only when none fits; never leave an issue unlabeled.

## Conventions & gotchas

- **Rust toolchain pinned to 1.94** (`rust-toolchain.toml`) — match locally.
- **No heuristics.** Resolve via model indices; the elaborated hierarchy is the single
  source of truth.
- **A `Design` is an rkyv archive read in place** (#237), a mapped cache file or memory.
  Outside `model` you get views (`NodeView`, `EdgeView`), never a `&Node`. Whatever writes a
  cache must rename a finished file into place: writing into a mapped one is undefined
  behaviour.
- **DTO sync.** Rust serde DTOs (`gui`, `schematic`) ↔ [`app/src/types.ts`](app/src/types.ts)
  ↔ `elaborate/svxprobe_elaborate/schema/model.schema.json` must stay aligned. Tests
  check command names and DTO fields against `types.ts`, but not the schema. After a DTO
  change run `UPDATE_DTO_SAMPLES=1 cargo test -p svxprobe-gui`, then `npx tsc`. Details:
  [`docs/data-model.md`](docs/data-model.md).
- **Harness flags are additive.** Every opt-in flag leaves the default output
  byte-identical and `schema_version` at `1`. `elaborate_and_load` nonetheless always
  passes `--gate-level --name-refs`, because the frontend switches on data that must
  already be in the model.
- **TS is strict** (`strict`, `noUnusedLocals/Parameters`). No ESLint/Prettier — match
  existing style by hand.
- **Line endings.** A repo-wide `.gitattributes eol=lf` pins RTL sources and committed
  goldens to LF on every platform, because `def_range` offsets in the golden are LF-based.
  Regenerating a golden on a CRLF checkout breaks source highlighting.
- **Roadmap.** Phases 0–3e are done; **Phase 4 (scalability hardening) is active** and
  measurement-first. Status: [`docs/ROADMAP.md`](docs/ROADMAP.md). Measured numbers, and
  the open Phase-4 decision they gate (#22 demand-loading):
  [`docs/benchmarking.md`](docs/benchmarking.md) §Findings — **read it before scoping
  that issue**, since the headline finding is that 1M nodes load fully in ~1 GB, so
  #22's "too large to materialize" premise is not met at 1M and the real bottleneck is
  `cone()` under fan-out.

## Commit messages

Conventional Commits: `<type>: <imperative summary>`, one logical change per commit.
Types: `feat`, `fix`, `docs`, `style`, `refactor`, `test`, `chore`. Examples:

```
feat: render inferred always_ff as a flip-flop symbol
fix: connect wires to the centre of pin triangles
docs: add architecture map and skill routing to CLAUDE.md
test: cover cone() depth limits in schematic crate
```
