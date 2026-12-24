# Development & CI

Where each command lives, and what CI actually runs.

This file is an **index plus the CI account** — it deliberately does not restate command
blocks that are canonical elsewhere, so there is one copy of each to keep correct.

## Where the commands live

| You want to… | Canonical source |
| --- | --- |
| Run the PR gates before pushing | [`CONTRIBUTING.md`](../CONTRIBUTING.md) — the full block: Rust fmt/clippy/test, the matcher on **both** trace formats, frontend, Python, the RTL `always_ff` lint, golden reproducibility |
| Set up a dev environment | [`README.md`](../README.md) — Nix flake or per-language tooling |
| Elaborate a design / use a harness flag | [`elaborate/README.md`](../elaborate/README.md) — the full flag table (`--gate-level`, `--name-refs`, `--hls-map`, `--hls-comment-re`, `--hls-src`) and worked invocations |
| Run or debug the desktop app | [`app/README.md`](../app/README.md) — `npm run tauri dev`, the launch-arg flags, tests, Windows notes, bundling |
| Run the scalability benchmark | [`benchmarking.md`](benchmarking.md) — one-command `collect`, the packaged app's `--bench`, and the measured findings |
| Regenerate or reason about fixtures | [`fixtures.md`](fixtures.md) — the two-tier policy, regen commands, pinned tool versions |
| Cut a release | [`releasing.md`](releasing.md) — version bump, tag, draft release, artifact verification |

Quick reference for the two most-used loops:

```bash
# Rust (from core/) — the three PR gates
cargo test --all
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings

# Frontend (from app/)
npm test            # Vitest
npm run build       # tsc && vite build
npm run tauri dev   # Tauri window + Vite HMR
```

## Toolchain pins

| Tool | Pin | Where |
| --- | --- | --- |
| Rust | 1.94 | `rust-toolchain.toml` at the repo root, so `core/` and the app both use it — the Nix flake reads this file at eval time, so `nix develop`'s rustc cannot drift from the rustup pin |
| Rust and npm packages | `core/Cargo.lock`, `app/src-tauri/Cargo.lock`, `app/package-lock.json` | CI builds with `--locked` and `npm ci`, which fail if a lockfile is out of date. A dependency added in `core/` can need the app's lockfile updated too: run `cargo build` in both |
| Node | 24 in CI, 22.12 or newer locally | `.github/workflows/app.yml` |
| GitHub Actions | commit hashes, with the version in a comment | `.github/workflows/` |
| nixpkgs | committed `flake.lock` | Without it the "pinned Verilator" claim would be false |
| pyslang / Python / Verilator | see [fixtures.md](fixtures.md) | |

The Python harness **is** packaged by Nix (#280): `packages.svxprobe-elaborate`, built
from source including `pyslang`, with `nix/pyslang.nix` carrying the derivation because
`pyslang` is absent from nixpkgs (the `slang` there is jedsoft's S-Lang, unrelated). So
`nix develop` is self-contained — no `uv sync`, no PyPI fetch at run time — and
`svxprobe-elaborate` is on `PATH`, which is what `Session::elaborate_and_load` resolves.

The build is hermetic without patching. slang declares each dependency as
`FetchContent_Declare(... FIND_PACKAGE_ARGS <version>)`, and `FIND_PACKAGE_ARGS`
(CMake >= 3.24) runs `find_package` **first**, so the git clone the sandbox forbids is
only a fallback. Supplying `fmt >= 12.1` and `pybind11 >= 3.0` is the entire mechanism —
which is why the flake tracks `nixos-25.11`, the first channel carrying both.

It is **not** in `checks`, on purpose: the derivation builds slang from source (21m22s
measured on 8 cores) and there is no binary cache, so gating it per-PR would dominate
`nix flake check`. `nightly.yml`'s `nix-harness` job builds it instead and asserts the
packaged harness still reproduces the committed golden byte-for-byte.

`uv` left the Nix dev shell, but **only there**. It remains the supported path for
contributors without Nix, and `ci.yml`/`nightly.yml` still drive the harness through it;
`elaborate/uv.lock` stays the pin of record. Inside `nix develop` the interpreter also
carries the harness's dependencies and `PYTHONPATH` points at `elaborate/`, so
`python -m svxprobe_elaborate.<mod>` runs your **working tree**, while the
`svxprobe-elaborate` on `PATH` is the fixed store build.

## Dependency updates

Dependabot (`.github/dependabot.yml`) opens up to three pull requests a month: Rust with npm,
Python, and GitHub Actions. Nothing has to be added to them by hand. `nix/frontend.nix`
takes its hashes from `app/package-lock.json`.

- **Rust and npm come together.** `tauri build` stops if a Tauri crate and its npm package
  have different minor versions. A pull request does not run it, so dispatch `app.yml` on the
  branch if Tauri itself is updated.
- **New major versions are left out**, except for actions, because they need work by hand and
  would hold up the rest. `npm outdated` and `cargo update --verbose` list them.
- **pyslang and nixpkgs are updated by hand.** Both can change committed fixtures.
- Security updates are a separate switch in the repository settings.

To refresh everything yourself: `cargo update` in `core/` and `app/src-tauri/`, `npm update`
in `app/`, `uv lock --upgrade` in `elaborate/`.

## CI workflows

Four workflows. The `main` ruleset requires both `ci.yml` jobs, so a PR cannot merge while
either is red or missing:

- `Rust (fmt / clippy / test)`
- `Python harness (lint / test / schema)`

A required check is matched by **job name**, so renaming one of these jobs blocks every PR
until the ruleset is updated too. The other workflows are advisory. `app.yml` and `nix.yml`
run only for certain paths, and a required check that never starts leaves a PR waiting
forever, so do not add them to the ruleset; read their result before merging instead.
The ruleset also requires a pull request with every review thread resolved, and blocks
force-pushes to `main` and its deletion. Nobody can bypass it, admins included.

### `ci.yml` — every push and PR (Ubuntu)

- **Rust:** fmt, clippy, test, and the matcher gate on **both FST and VCD**. The job also
  installs the Python harness, for the tests that elaborate a designlist the way the app
  does. Locally they use the harness from `SVXPROBE_ELABORATE` or `PATH` and skip without
  one; with `SVXPROBE_REQUIRE_HARNESS=1`, which this job sets, they fail instead.
- **Python:** `ruff`, pytest, schema validation.
- **RTL `always_ff` driver lint.** VCS rejects a variable written by `always_ff` that has
  any other procedural driver (IEEE 1800 §9.2.2.4) while slang and Verilator accept it —
  so CI checks it explicitly rather than discovering it downstream.
- **Golden reproducibility.** Re-elaborates `fixtures/picorv32_soc/golden/hierarchy.json`
  with **`--gate-level --name-refs`** and diffs it. Both flags are required or the diff
  reports a stale golden.
- Also gates the lean feature shape: `cargo check -p scale-bench --no-default-features`.

### `freeze.yml` — when `elaborate/` or the `picorv32_soc` fixture change

Freezes the harness with PyInstaller on Ubuntu, Windows and macOS (#277, ADR 0009). Each
build has to reproduce the golden byte for byte and pass the app's harness tests after the
Python it was built from is taken away. On Linux and Windows it also runs in clean
containers. `app.yml`'s `bundle` job freezes it the same way, through the
`freeze-harness` action, and puts it into every installer.

### `app.yml` — when `app/`, `core/crates/`, `core/Cargo.toml`, `.github/scripts/` or `.github/actions/` change

Four jobs:

| Job | Runs | Notes |
| --- | --- | --- |
| `build` | Ubuntu + Windows | `npm test` + `npm run build` + `cargo build` — the fast PR signal. The command tests (`cargo test --lib`) run on Ubuntu only |
| `bundle` | Ubuntu + Windows + macOS | A real `tauri build`, uploading each artifact. `cargo build` never exercises the bundler, so NSIS/AppImage/`.app` breakage would otherwise surface only at release. Each installed app then loads RTL with the harness it carries |
| `checks` | on a `v*` **tag** push only | All of `ci.yml`, called as a workflow |
| `release` | on a `v*` **tag** push only | `needs: [checks, build, bundle]`, so a red check, a red test suite or one failed OS leg blocks it — no partial releases |

**`bundle` skips pull requests**, because three full builds take a lot of runner time. A
packaging change is proven by dispatching the workflow on its branch instead;
`workflow_dispatch` takes a **`bundle_os`** input narrowing the matrix to one OS.
It applies to dispatch only, so pushes and tags always build all
three.

The Linux legs run on **`ubuntu-22.04`, not `ubuntu-latest`** — that runner sets the glibc
floor of every Linux artifact the project ships, and glibc is backward- but not
forward-compatible. Built on `ubuntu-latest` (24.04) the binary carries a `GLIBC_2.39`
dependency (Rust std reaches for `pidfd_spawnp` when glibc ≥ 2.39 is present at compile time)
and the loader rejects it outright on 22.04. 22.04 yields a 2.35 floor and runs everywhere
24.04 does. A `glibc floor` step in the `bundle` job asserts this on the release binary so a
runner-image bump cannot raise it silently.

The Linux leg builds `appimage,deb,rpm`. Both Linux packages are smoke-tested by
`.github/scripts/linux-package-smoke.sh <deb|rpm>`, which installs each in a **clean
container** — Ubuntu 22.04, the *oldest supported target* rather than a match for the build
host, so a raised glibc floor actually fails here; Fedora unpinned so a package rename
surfaces here — and asserts four things: the package declares WebKitGTK, it
installs, the launcher runs headlessly (`--bench`), and its `.desktop`/icons land where a
launcher finds them.

**Three traps this job encodes, each of which has bitten:**

1. **A container is required** for the smoke test. The runner already has WebKitGTK from
   the build deps, so a local install would pass whatever `depends` declares — and unset,
   Tauri emits an RPM with *no* dependencies at all, which installs and then cannot launch.
2. **The launcher is read back out of the payload, not assumed.** Tauri installs the
   **crate** binary, not one named after `productName` — so until #275 set
   `mainBinaryName`, the installed command was `hdl-schemview-app` while every doc said
   `hdl-schemview`, and a package user typing the documented command got
   `command not found`. The config key fixes the name; reading it back out of the payload
   is what would catch the next such drift, so the smoke test still does that rather than
   asserting the name we expect.
3. **Extracting the Windows WebView2 `.cab` must call `expand.exe` by full path.** The step
   runs under Git Bash, where a bare `expand` resolves to GNU coreutils' tabs-to-spaces
   filter and dies on `-F:`. This broke every Windows bundle until it was pinned.

The Windows fixed-runtime payload needs the `WEBVIEW2_CAB_URL` repo variable. Since
`release` needs every `bundle` leg, an unset variable fails the Windows leg and
publishes nothing, rather than shipping a partial release.

On a tag, `bundle`'s first step asserts that the tag and all three manifests
(`tauri.conf.json`, `app/package.json`, `app/src-tauri/Cargo.toml`) carry one version. A
tag/`tauri.conf.json` mismatch *breaks* the release, since the bundle filenames come from
that config; the other two are cosmetic. Both are reported in one run and both fail.

`release` stages just the installers flat (`.exe`/`.AppImage`/`.deb`/`.rpm`/`.dmg` — the
macOS `.app` is a directory of thousands of files), writes `SHA256SUMS`, and creates a
**draft** release for a human to check and publish. It drafts nothing if the tag no longer
points at the commit it built, and pushing a tag again cancels the older run. Its
`contents: write` is **job-level**, so the PR-running jobs keep the workflow's default read
token.

### `nightly.yml` — scheduled

Five check jobs, none of which gate a PR: `repro-tier1` (trace regeneration
under the flake-pinned Verilator, #314),
`stress-tier2` (Ibex, `continue-on-error`), `scale-bench` (the scalability collector,
`continue-on-error`, uploading a `scale-bench-metrics` artifact), and `nix-harness`
(`continue-on-error`, #280 — builds `packages.svxprobe-elaborate` and asserts it still
reproduces the committed golden byte-for-byte; it lives here rather than in `checks`
because it compiles slang from source with no binary cache), and `nix-app`
(`continue-on-error`, #279 — builds the Linux desktop output and asserts its
wrapper carries the GTK runtime environment). The benchmark job runs
`--online`, since CI's cold registry cache makes the default `--offline` fail.

A failure with `continue-on-error` leaves the run green, so a last job, `report`, keeps one
issue open, *Nightly checks are failing*, with the jobs that failed last. It reads their
real results from the API, comments only when another job starts to fail, and never closes
the issue. It runs on `main` only.

### `nix.yml` — on `flake.*` / `core/**` / `nix/**` changes (Ubuntu)

`nix flake check` (which builds `packages.*` and runs `checks.{fmt,clippy,test}`,
deliberately re-running `ci.yml`'s Rust gate *through the flake* — that is the thing which
rots), then `nix build` + `--help` so the binary is proven to run and not merely to link.

It also asserts the two invariants the flake exists for: `nix develop`'s rustc matches
`rust-toolchain.toml`, and `flake.lock` is committed and current — checked with
`git ls-files --error-unmatch` **and** `git diff --exit-code`, because an *untracked* lock
never shows in a diff, so the tracked test is the one that catches "no lock at all". The
job uploads `flake.lock` on `always()`, since the step that most often needs that artifact
is the one that just failed.

## Conventions that CI cannot check

- **No heuristics.** Resolve through model indices; the elaborated hierarchy is the single
  source of truth. See [architecture.md](architecture.md).
- **DTO sync, in part.** CI checks that the frontend and backend agree on command and
  argument names (`app/src/api.test.ts`) and on the fields of everything they exchange
  (`core/crates/gui/tests/dto_samples.rs` writes `app/src/dto.samples.ts`, which `tsc`
  checks against `types.ts`). It does not check the *types* of command arguments, an
  optional field that is left in `types.ts` after the backend dropped it, or
  `elaborate/svxprobe_elaborate/schema/model.schema.json`. See [data-model.md](data-model.md).
- **Docs are part of the change.** A PR that alters architecture, commands, DTOs, gates or
  workflow updates the relevant docs in the same PR, not as a follow-up. A decision with
  lasting consequences gets an ADR in [decisions/](decisions/).
