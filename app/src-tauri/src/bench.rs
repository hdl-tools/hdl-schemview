//! The `--bench` / `--bench-scenario` launch arms (#240 tier 1, ADR 0009).
//!
//! The deployment target has no network, no toolchain and no package manager, so
//! `cargo bench` and the collector scripts are all unavailable there — yet
//! producing a metrics file is exactly what #22/#155 decisions are made from.
//! The whole matrix therefore lives in `scale_bench::collect`, and this module is
//! only the seam that lets the app binary drive it:
//!
//! - `--bench` is the parent: it runs the matrix and writes `metrics-<stamp>.md`.
//! - `--bench-scenario` is the child half of the parent's **self re-exec**. Peak
//!   RSS is only attributable to a process that did exactly one thing, so the
//!   parent spawns one child per row rather than looping in-process — and since a
//!   bundle carries no second executable, the child it spawns is *itself*.
//!
//! Deliberately thin: everything worth testing lives in `scale_bench::collect`
//! (`packaged_notes`, the pure `render`) or `svxprobe_gui::startup`
//! (`bench_out_path`), both of which `cargo test --all` covers. The app crate is
//! outside the core workspace and CI only `cargo build`s it.

use svxprobe_gui::startup::Launch;

/// Set on every spawned scenario child. The child is *this same binary*, so if
/// the re-exec ever loses the `--bench-scenario` marker — an AppImage `AppRun`
/// wrapper rewriting argv is the realistic way — the child would fall through to
/// the GUI arm and open a window. Once per matrix row. The guard turns that into
/// one clear error instead of dozens of windows.
const CHILD_MARKER: &str = "SVX_BENCH_CHILD";

/// Handle the benchmark launch arms, or hand the GUI arm back to the caller.
///
/// Called before `tauri::Builder::default()` so a headless run constructs no
/// Tauri state at all. Diverges (via `std::process::exit`) for both bench arms.
pub fn intercept(launch: Launch) -> Launch {
    if let Launch::Gui(_) = &launch {
        // Not `--bench-scenario`, yet spawned by a `--bench` parent: the self
        // re-exec is broken on this platform. Never open a window here.
        if std::env::var_os(CHILD_MARKER).is_some() {
            eprintln!(
                "error: launched as a benchmark child but without --bench-scenario — the \
                 self re-exec is not working on this platform.\n\
                 Run the scenarios with the dev `scale-bench` binaries instead, and please \
                 report the platform (see docs/benchmarking.md)."
            );
            std::process::exit(3);
        }
        return launch;
    }
    imp::dispatch(launch)
}

#[cfg(feature = "bench")]
mod imp {
    use super::CHILD_MARKER;
    use std::path::PathBuf;
    use svxprobe_gui::startup::{self, BenchRequest, Launch};

    use scale_bench::collect::{self, CollectOptions, ScenarioRunner};
    use scale_bench::elaborate;

    pub fn dispatch(launch: Launch) -> ! {
        match launch {
            // Verbatim pass-through: the scenario CLI owns its own validation,
            // usage text and exit codes, so the two contracts cannot fork.
            Launch::BenchScenario(rest) => {
                std::process::exit(scale_bench::scenario::main_with(rest))
            }
            Launch::Bench(req) => match run(req) {
                Ok(()) => std::process::exit(0),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    std::process::exit(1);
                }
            },
            // `intercept` returns the GUI arm before ever calling this.
            Launch::Gui(_) => unreachable!("the GUI arm is handled by intercept"),
        }
    }

    /// Mirrors `scale-bench/src/bin/collect.rs`'s `run`, minus the two layers a
    /// packaged build cannot have (criterion needs `cargo bench`; the `report`
    /// bin is a second executable). Same matrix, same renderer, same file.
    fn run(req: BenchRequest) -> Result<(), String> {
        let cwd = startup::invocation_dir(
            std::env::var_os("INIT_CWD"),
            svxprobe_gui::appimage::launch_dir(),
            std::env::current_dir().ok(),
        );

        // Everything cheap that can fail is settled *before* the elaboration
        // (#255): on a real design that step costs minutes, and a matrix that
        // then cannot run would have thrown it away. This is also why a missing
        // harness is reported here rather than mid-run.
        let bases = req.bases.clone().unwrap_or_else(|| {
            collect::default_bases(req.full, req.model.is_some() || req.filelist.is_some())
        });
        if bases.is_empty() {
            return Err(
                "no bases to run — this build has neither the `golden` nor the \
                        `synth` feature, and no -model was given"
                    .into(),
            );
        }

        let exe = std::env::current_exe()
            .map_err(|e| format!("cannot locate this executable to re-exec it: {e}"))?;

        // A designlist is a front-end to -model: elaborate it once here, then
        // proceed exactly as the -model path does. Same argv builder as the
        // app's own designlist load, so the model measured is the model the
        // tool loads (#255).
        let incdirs: Vec<String> = req
            .incdirs
            .iter()
            .map(|d| startup::resolve_path(d, &cwd))
            .collect();
        let elaborated = match &req.filelist {
            Some(filelist) => Some(
                elaborate::elaborate_basis(
                    &startup::resolve_path(filelist, &cwd),
                    req.top.as_deref().unwrap_or_default(),
                    &incdirs,
                    req.model_out
                        .as_ref()
                        .map(|p| PathBuf::from(startup::resolve_path(p, &cwd)))
                        .as_deref(),
                )
                .map_err(|e| format!("{e:#}"))?,
            ),
            None => None,
        };

        // Canonicalized because the child inherits it as SCALE_BENCH_MODEL and
        // may run with a different working directory.
        let model = match elaborated.as_ref().map(|e| e.model.clone()) {
            Some(p) => Some(
                std::fs::canonicalize(&p)
                    .map_err(|e| format!("elaborated model {} is not readable: {e}", p.display()))?,
            ),
            None => match &req.model {
                Some(p) => {
                    let abs = startup::resolve_path(p, &cwd);
                    Some(
                        std::fs::canonicalize(&abs)
                            .map_err(|e| format!("-model {abs} is not readable: {e}"))?,
                    )
                }
                None => None,
            },
        };

        // Inherited by every child `collect::run` spawns, which is why the guard
        // needs no change to ScenarioRunner. Sound: single-threaded, before the
        // Tauri builder. (Safe in edition 2021; `unsafe` only from 2024.)
        std::env::set_var(CHILD_MARKER, "1");

        eprintln!("scenario matrix: {}", bases.join(", "));
        let runner = ScenarioRunner::new(exe, vec!["--bench-scenario".into()]);
        let wave_toggles =
            if cfg!(feature = "bench") || std::env::var_os("SCALE_BENCH_TRACE").is_some() {
                Some(scale_bench::scenario::WAVE_TOGGLES)
            } else {
                None
            };
        let result = collect::run(&CollectOptions {
            runner: &runner,
            bases: bases.clone(),
            model: model.clone(),
            wave_toggles,
        })
        .map_err(|e| format!("{e:#}"))?;

        let mut env = collect::env_facts(&bases, model.as_deref());
        // `env_facts` leaves this empty on purpose: a packaged run must be
        // identifiable as one from the file alone.
        env.generator = "hdl-schemview --bench".into();
        if let Some(e) = &elaborated {
            env.elaborated = e.provenance();
        }

        let out: PathBuf = startup::bench_out_path(
            req.out.as_deref(),
            &cwd,
            &collect::stamp_utc(collect::now_unix()),
        );
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let text = collect::render(&env, &result.records, &collect::packaged_notes());
        std::fs::write(&out, text).map_err(|e| format!("cannot write {}: {e}", out.display()))?;

        println!("Done. Metrics written to:");
        println!("  {}", out.display());
        // Repeated here on purpose: the elaboration announced this path before
        // a matrix that scrolls for many screens, and skipping the
        // re-elaboration is the only reason to know it.
        if let Some(e) = &elaborated {
            println!("Elaborated model kept at:");
            println!("  {}", e.model.display());
            println!("  reuse it with -model <that path> to skip elaboration next time.");
        }
        println!("Paste that file's contents back into the conversation for evaluation.");
        Ok(())
    }
}

#[cfg(not(feature = "bench"))]
mod imp {
    use svxprobe_gui::startup::{Launch, USAGE};

    /// The flags still parse — the contract and its tests are fixed in
    /// `svxprobe-gui` either way — but a build without the `bench` feature
    /// carries no matrix to run, so say so rather than open a window.
    pub fn dispatch(_launch: Launch) -> ! {
        eprintln!("error: this build was compiled without the benchmark feature\n\n{USAGE}");
        std::process::exit(2);
    }
}
