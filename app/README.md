# hdl-schemview desktop app

The Tauri GUI (roadmap Phases 3 + 3e): the linked views — **schematic**, **source**,
**waveform** — over the cross-probe engine. A click highlights a box, wire or
source line. Its right-click menu shows the object in the other view, adds it to the
waveform or traces it, and that of a waveform lane's name leads back to both. An ambiguous
source position offers a picker. Double-click a box to expand it, or drill
into a leaf module to see its **internal logic** (process-level by default,
**gate-level** behind a Settings toggle). The waveform pane is interactive: stack many
traces in collapsible groups, set A/B markers, zoom/pan the shared time window, switch
per-signal radix, slice sub-buses, and read FSM **state names**.

**Layout.** A hierarchy tree on the left (draggable column splitter), a tabbed content
area top-right — **Source** · **C/C++** · **Schematic** · **Settings** — and a tabbed
bottom pane — **Status** · **Waveform** — separated by a draggable row splitter. Source
and Status are the defaults; Schematic, Waveform and C/C++ are revealed on demand.
Schematic and waveform tabs can be **popped out** into their own windows (`⇱`), each
independent: its own scope, its own trace, its own signal picker.

**Standalone:** Tauri renders the frontend in the OS-native webview
(WebKitGTK / WebView2 / WKWebView) — **no Chromium or Playwright at runtime**.

## Architecture

```
app/
  src/                 frontend (TypeScript + Vite)
    main.ts            all panes, app state, and the only DOM outside tree.ts
    api.ts             typed wrappers over the Tauri commands
    types.ts           DTO interfaces mirroring the Rust serde types
    bus.ts             cross-pane selections, news of a load       [unit-tested]
    elk.ts             SchematicGraph -> ELK graph (elkjs layout)  [unit-tested]
    tree.ts            hierarchy-tree factory (window tree + pickers) [happy-dom]
    wave.ts            waveform geometry, groups, canvas drawing   [unit-tested]
    syntax.ts          SV + C/C++ lexical tokenizer (ADR 0008)     [unit-tested]
    names.ts           model-driven semantic name overlay (ADR 0007) [unit-tested]
    source.ts          source-pane rendering + line highlighting
    srcoffset.ts       caret -> line column across token spans     [happy-dom]
    csrc.ts            routes a SourceLoc to the RTL or C/C++ pane [unit-tested]
    schempick.ts       schematic signal-palette logic              [unit-tested]
    prefs.ts           settings persistence (theme, excluded, toggles) [unit-tested]
    log.ts             status/log pane formatting                  [unit-tested]
  src-tauri/           thin Tauri shell: commands forward to svxprobe-gui
core/crates/gui        all session logic (no UI toolkit) — CI-tested
```

The brain is **`svxprobe-gui`** in the core workspace (load, schematic, probe,
signal values, source) — fully tested without a window. `src-tauri` only locks the
session map and forwards calls. Nearly every command takes an optional `session_id`,
so a popped-out waveform window can load and query its own trace of the same design.
The pure modules above are DOM-free on purpose, which is why most of the frontend is
unit-testable without a browser environment.

For the internals behind this map — the selection bus and pane-ownership rules, detached
windows, ELK layout, trace mode, waveform lane groups and the source tokenizing layers —
see **[`../docs/frontend.md`](../docs/frontend.md)**. The Tauri command table and the
crates behind it are in [`../docs/architecture.md`](../docs/architecture.md).

## Interacting

| Action | Where |
| --- | --- |
| Drive the schematic to a scope | single-click a tree row |
| Reveal a node in source | double-click a tree row |
| Move the source highlight | left-click a line in the source pane |
| Cross-probe menu (source ▸ / schematic ▸ / waveform ▸) | right-click a source token, schematic box/pin/wire, or the name of a waveform lane |
| Expand an instance / drill internal logic | double-click a schematic box |
| **Search signals in the current scope** | **`a`** over the schematic (`Esc` closes) |
| **Signal picker for a waveform pane** | **Ctrl/⌘+B**, or ☰ Signals |
| Zoom the schematic to fit | Ctrl/⌘+0 |
| Pan the schematic | middle-drag, or **Space** + left-drag |
| Pop a pane into its own window | `⇱` in the tab's control strip |
| Swap the trace of one pane | **Load trace…** in that pane's control strip |
| Regroup / reorder waveform lanes | drag a lane by its name cell, or its name-cell menu |
| Rename / collapse / delete a lane group | double-click or right-click the group header |
| Set markers A / B | left-click / right-click a waveform track |

## Develop / run

Prereqs: Rust, Node 22.12+, and on Linux the Tauri deps
(`libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev librsvg2-dev
libayatana-appindicator3-dev`).

Released Linux bundles are built on Ubuntu 22.04, so they need **glibc ≥ 2.35** (Ubuntu 22.04
or newer, Debian 12 or newer). A locally built binary inherits your own host's glibc instead —
[docs/building-from-source.md](../docs/building-from-source.md) is the full walkthrough for
building and installing it yourself, with a troubleshooting table.

`nix build .#hdl-schemview-app` takes glibc out of the picture — the binary links the flake's
own glibc and WebKitGTK, whatever the host ships. One caveat on a non-NixOS host: the closure
carries libglvnd but no Mesa EGL driver, so WebKit's web process aborts with
`Could not create default EGL display: EGL_BAD_PARAMETER` and the window renders blank. Launch
it through [nixGL](https://github.com/nix-community/nixGL), which supplies the GL/EGL stack:

```bash
nix run --impure github:nix-community/nixGL#nixGLIntel -- ./result/bin/hdl-schemview
```

(`nixGLIntel` is the Mesa wrapper — it covers Intel *and* AMD; use `nixGLNvidia` on the
proprietary NVIDIA driver.) On NixOS, run `./result/bin/hdl-schemview` directly.

```bash
cd app
npm ci
npm run tauri dev        # launches the desktop window
# or build a bundle:
npm run tauri build
```

In the window, the load bar offers two modes:

| Mode | Fields |
| --- | --- |
| **Model JSON** | `model` (an already-elaborated `hierarchy.json`) |
| **Designlist** | `filelist` (`.f`), `top`, `incdir` (`;`-separated), and `hlssrc` — *C/C++ sources or dirs*, `;`-separated, for an HLS design |

Both then take `trace` (optional) and `srcroot`. The model/trace/source-root fields are prefilled
for the bundled fixture; click **Load**. Paths resolve relative to the app's working
directory — use absolute paths if unsure. **`srcroot` must be the directory the model
was elaborated from**, since the source view resolves `srcroot` + each file's recorded
relative path.

**Without a trace**, source and schematic work as usual and the waveform actions are
disabled. Use **Load trace…** in the Waveform tab once you have one.

If a design has elaboration errors, such as a missing module, it still loads as far as
possible. The Status tab then says how many there are; click that line to read them.

## Command line

Launch straight into a design, EDA-tool style — the shell parses argv before the
window opens, prefills the load form, and auto-loads (identical to clicking **Load**):

```bash
hdl-schemview -f soc_top.f -top soc_top -I rtl/include -trace sim.fst -src-root .
```

| Flag | Meaning |
| --- | --- |
| `-f <filelist.f>` | designlist (`.f`) to elaborate — **required with `-top`** |
| `-top <name>` | top module name — **required with `-f`** |
| `-I <incdir>` | include directory (repeatable) |
| `-trace <path>` | waveform trace (VCD/FST/GHW) to load (optional) |
| `-src-root <dir>` | source root for the source view (optional, default `.`) |
| `-h`, `--help` | print usage and exit |

Long flags take either one dash (`-top`, the EDA convention) or two (`--top`).
Relative paths resolve against the **directory you launched from** (under
`npm run tauri dev`, `INIT_CWD` — not the `src-tauri` build dir). An AppImage started
with `APPIMAGE_EXTRACT_AND_RUN=1` needs absolute paths. Exit codes:
**0** help, **1** a missing filelist/trace, **2** a usage error. With no arguments
the app opens the normal load form.

There is **no `-hls-src` startup flag**: a design launched from the command line cannot
declare its C/C++ sources, so its C pane will only find sources the provenance comments
resolve to on their own. Use the in-app designlist form's *C/C++ sources* field for an
HLS design.

Elaborating a `.f` designlist (`-f`/`-top`, same as the in-app flow) shells out to
**`svxprobe-elaborate`**, which must be on `PATH`. It ships as a console script in
the `elaborate/` package's venv — launch from a shell that has it on `PATH`, e.g.
prepend `elaborate/.venv/Scripts` (Windows) or `elaborate/.venv/bin` (Unix), or
`uv run` inside `elaborate/`.

The shell **always** passes `--gate-level` and `--name-refs` (plus `--hls-map` and one
`--hls-src` per declared entry when the C/C++ field is non-empty). This is a hard
compatibility requirement on the venv's harness version: those flags are additive, but
the frontend switches on data that must already be in the model — the gate-level toggle
reads gate primitives, and semantic coloring plus usage-click resolution read
`name_refs`. Against an older harness that doesn't accept the flags, elaboration fails
outright; against one that accepts them, a designlist design behaves exactly like the
committed golden.

Under the dev server the extra `--` levels pass argv through Vite → Tauri → the app:

```bash
npm run tauri dev -- -- -- -f ../fixtures/picorv32_soc/picorv32_soc.f -top picorv32_soc
```

## Tests

- Frontend logic: `npm test` (vitest, covering the ELK adapter, the
  selection bus, waveform geometry and grouping, the tokenizer and name overlay, the
  tree factory, source offsets, prefs, log, palette and pan helpers).
- Frontend build: `npm run build` (tsc + vite). TS is strict, with
  `noUnusedLocals`/`noUnusedParameters`; there is no ESLint or Prettier, so match the
  surrounding style by hand.
- Backend logic: `cargo test -p svxprobe-gui` (in `core/`).

The default Vitest environment is **`node`** (DOM-free and faster). Suites
that need a DOM opt into
happy-dom with a per-file `// @vitest-environment` docblock rather than switching it on
globally.

## Windows notes

- **Toolchain (to *build*):** Rust MSVC (`rustup default stable-msvc`) + the
  "Desktop development with C++" workload, plus the WebView2 runtime
  (preinstalled on Win 11).
- **To *run* a bundle:** nothing, if it was built with
  `--config tauri.offline.conf.json` — that vendors WebView2 into the install
  directory. A default bundle instead downloads WebView2 at install time and so
  needs network. See *Distribution / offline install*.
- **No console output from a release build?** That was true before #240: the
  release binary is GUI-subsystem, so Windows gave it no std handles and `-h`
  printed nothing. It now attaches to the parent console when launched from a
  terminal. Because the process is still GUI-subsystem, `cmd` returns to the
  prompt immediately, so output can interleave with the next prompt — expected.
- **`cargo` can't reach crates.io** with
  `CRYPT_E_NO_REVOCATION_CHECK (0x80092012)` (schannel can't check certificate
  revocation behind a corporate proxy/VPN): set `check-revoke = false` under
  `[http]` in `%USERPROFILE%\.cargo\config.toml`, or
  `setx CARGO_HTTP_CHECK_REVOKE false` then reopen the shell.
- **Icons:** the app ships a full icon set incl. `icons/icon.ico`, which Windows
  `tauri-build` embeds as a resource. They are made from `src/logo.svg`, and the 16 and 24
  pixel ones from the simpler `src-tauri/icons/logo-small.svg`. After changing a drawing,
  run `npm run icons`.

## Running from Nix (Linux)

```bash
nix run   github:hdl-tools/hdl-schemview#hdl-schemview-app
nix build github:hdl-tools/hdl-schemview#hdl-schemview-app   # -> result/bin/hdl-schemview
```

Like the bundles below, this output **can elaborate RTL out of the box**: the
harness is baked into the wrapper via `SVXPROBE_ELABORATE`, so a designlist (`.f`)
loads with nothing else installed. The trade is closure size — it pulls CPython and
pyslang — and it is Linux-only, because Tauri's macOS/Windows bundling has no
meaningful Nix story.

It is **best-effort and not a release artifact**: not built by `nix flake check`,
watched by a nightly job, and possibly broken at any given commit. See
[ADR 0012](../docs/decisions/0012-nix-outputs-are-a-build-channel.md). For a
supported install, use the bundles below.

> **On a non-NixOS host, expect a GPU-driver mismatch.** A Nix-built WebKitGTK binds
> the store's GL stack, which will not match your distro's driver — you get
> `Could not create default EGL display: EGL_BAD_PARAMETER` and no window. Run it
> under [nixGL](https://github.com/nix-community/nixGL):
>
> ```bash
> nix run --impure github:nix-community/nixGL#nixGLIntel -- ./result/bin/hdl-schemview
> ```
>
> `nixGLIntel` is the **Mesa** wrapper — it covers AMD as well as Intel; use `nixGLNvidia`
> on the proprietary NVIDIA driver. Name the binary by path: nixGL runs the command you
> hand it, and `./result/bin/hdl-schemview` is not on `PATH` after a bare `nix build`.
>
> These variables are deliberately **not** baked into the wrapper — hard-setting them
> would degrade rendering on hosts that do not need them. Note WSL/WSLg is not a
> supported target here: its driver defeats both nixGL and software rendering.

## Distribution / offline install

The deployment target is an **isolated machine: no network, no toolchain, no
package manager** (#240, ADR 0009). An engineer copies one artifact across and
runs it. That includes elaboration, see "Getting a design in" below.

Built artifacts come from a **tagged release** (#248): pushing a `v*` tag publishes
a draft GitHub Release carrying these bundles plus a `SHA256SUMS` file, so a
hand-carried installer can be integrity-checked on arrival. **`docs/releasing.md`**
is the runbook.

| OS | Artifact | Webview runtime |
| --- | --- | --- |
| Windows | NSIS installer, built with `--config tauri.offline.conf.json` | **Vendored.** `webviewInstallMode: fixedRuntime` puts a pinned WebView2 inside the install directory — no network, no admin rights, no dependency on what the machine already has (the pinned 150.0.4078.99 cab is ~284 MB, more once expanded). |
| Linux | **AppImage** | Bundled inside the AppImage. |
| macOS | `.app` / `.dmg` | WKWebView is part of the OS. |

The Linux leg also builds a `.deb` (Debian/Ubuntu) and an `.rpm` (Fedora/RHEL,
#260). Both declare WebKitGTK as a system dependency, so they need a package
manager with repo access — **use the AppImage** on an isolated box. CI installs
**both** in clean containers (Ubuntu and Fedora) and runs each headlessly, which
is what proves the declared dependency names are real — the build runner already
has WebKitGTK, so installing there would pass regardless (#260, #261).

The default config deliberately carries **no** WebView2 payload path, so an
ordinary `npm run tauri build` still works for contributors. The same goes for the
elaboration harness, which every released bundle carries. Both are overlays:

```bash
# One-time: download the "Fixed Version" runtime .cab from
#   https://developer.microsoft.com/microsoft-edge/webview2/
# and expand it to app/src-tauri/webview2-runtime/ (gitignored; the cab is
#   ~284 MB for the pinned 150.0.4078.99, more once expanded). On Windows use
#   expand.exe by full path — in Git Bash a bare `expand` is GNU coreutils'
#   tabs-to-spaces filter, not the cab extractor.
# --config is relative to the CWD (app/), not to src-tauri/ — hence the prefix.
npm run tauri build -- --config src-tauri/tauri.offline.conf.json --bundles nsis

# The harness, on any system: freeze it (elaborate/README.md), then add the overlay.
mv ../elaborate/dist/svxprobe-elaborate src-tauri/harness      # gitignored
npm run tauri build -- --config src-tauri/tauri.harness.conf.json
```

In CI that URL is the `WEBVIEW2_CAB_URL` repository variable — pinned on
purpose, since the runtime version is part of what the bundle ships.

**macOS is signed ad-hoc** (`signingIdentity: "-"`), which is *not* enough to
clear Gatekeeper on a downloaded app. After copying, run:

```bash
xattr -dr com.apple.quarantine /Applications/hdl-schemview.app
```

> ⚠️ macOS is **unverified end-to-end** — CI proves it builds and bundles, but
> no maintainer has a macOS machine, so Gatekeeper behaviour and signing/
> notarization remain an open workstream.

### Getting a design in

Load the designlist (`.f`). The released bundles carry the elaboration harness, frozen
with Python and pyslang (#277), so this needs nothing else on the machine. The app looks for
a harness in this order:

1. the program that `SVXPROBE_ELABORATE` names,
2. `svxprobe-elaborate` on `PATH`,
3. the one in the bundle.

So a harness that you installed yourself replaces the bundled one. An app built from source
has only the first two, and so have the bundles up to v0.3.1. Without any harness, the app
says so and points here. A model made on another machine works everywhere:

1. Elaborate on a machine with the harness: `svxprobe-elaborate --top <top> -f <list.f>
   --gate-level --name-refs -o hierarchy.json`
2. Copy `hierarchy.json` (and any trace) to the other machine.
3. Set the load mode to **model JSON**, choose the file and press **Load**.

This is already how the #22/#155 benchmark's real-design basis was produced.

## CI

The **App** workflow (`.github/workflows/app.yml`) has these jobs:

- **`build`** — the fast signal on every PR/push touching `app/**` or
  `core/crates/**`: `npm test`, `npm run build`, then `cargo build` on
  **Ubuntu + Windows**. The Windows leg exercises the `tauri-build` Windows
  Resource/icon embed.
- **`bundle`** — the packaging path, on **push to `main`, a `v*` tag, and manual
  dispatch**, across **Ubuntu + Windows + macOS**. It runs a real `tauri build`
  (which `cargo build` never exercises, so NSIS/AppImage/`.app` breakage would
  otherwise surface at release time) and uploads each bundle as an artifact.
  It skips pull requests because it takes a lot of runner time.
- **`checks`** — on a **`v*` tag only**: all of `ci.yml`.
- **`release`** — on a **`v*` tag only** (#248): downloads the bundle artifacts,
  stages the installers flat, writes `SHA256SUMS`, and opens a **draft** GitHub
  Release for a human to check and publish. See **`docs/releasing.md`**.

`release` is `needs: [checks, build, bundle]`, so **one failed OS leg publishes nothing**
rather than a partial release. `docs/releasing.md` §Prerequisites lists what to
confirm before pushing a tag (`WEBVIEW2_CAB_URL`, the nightly checks).

The fast PR gate (`ci.yml`) does **not** build the app (no webkit); the
`svxprobe-gui` logic it wraps is what that gate covers.

## Headless note

This app needs a display. Locally it boots under `xvfb-run` for smoke testing.
