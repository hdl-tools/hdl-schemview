//! Command-line launch arguments for the desktop app (#136).
//!
//! EDA users expect single-dash long flags (`schemview -f soc.f -I rtl -top soc`).
//! `clap` tokenizes `-top` as clustered shorts and `tauri-plugin-cli` is `clap`
//! underneath, so both fight the requested syntax — this is a small hand-rolled
//! parser instead, with no new dependency. It lives in `svxprobe-gui` so
//! `cargo test --all` covers it headlessly under the PR gate (the app crate is
//! outside the core workspace and not CI-gated).
//!
//! The Tauri shell parses `std::env::args_os()` (lossy, so a non-UTF-8 arg
//! can't panic the pre-window path) at the top of `run()` before any window
//! is created and exposes the result to the frontend via a pull-based
//! `startup_args` command; the frontend prefills the load form and auto-loads,
//! byte-identical to clicking **Load**.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Parsed launch arguments — the designlist flow's form fields, filled from
/// argv instead of the UI. Mirrors `app/src/types.ts` `StartupArgs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartupArgs {
    pub filelist: String,
    pub top: String,
    pub incdirs: Vec<String>,
    pub trace: String,
    pub src_root: String,
}

/// Why parsing did not yield launch args. `Help` is a clean `-h`/`--help`
/// request (print usage, exit 0); `Usage` is a user error (print to stderr,
/// exit 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupError {
    Help,
    Usage(String),
}

/// Usage text, shown for `-h`/`--help` and on a usage error.
pub const USAGE: &str = "\
hdl-schemview — RTL-level SystemVerilog cross-probe tool

USAGE:
    hdl-schemview [-f <filelist.f> -top <top>] [-I <incdir>]... [-trace <trace>] [-src-root <dir>]

OPTIONS:
    -f <filelist.f>     designlist (.f) to elaborate (required with -top)
    -top <name>         top module name (required with -f)
    -I <incdir>         include directory (repeatable)
    -trace <path>       waveform trace (VCD/FST) to load (optional)
    -src-root <dir>     source root for the source view (default: .)
    -h, --help          print this help

BENCHMARK (#240):
    --bench [--full] [-model <hierarchy.json>] [-out <file>] [-bases \"665 100K\"]
                        run the scalability scenarios, write a metrics file and
                        exit. Single-shot (no criterion layer), so latency
                        figures are order-of-magnitude; memory figures are not.
    --bench -f <filelist.f> -top <name> [-I <incdir>]... [-model-out <path>]
                        elaborate a designlist first and measure it as the
                        `real` basis (#255), instead of passing -model. The
                        elaborated JSON's path is printed so a later run can
                        reuse it with -model; -model-out keeps it somewhere
                        durable. Mutually exclusive with -model.

ENVIRONMENT:
    SVXPROBE_ELABORATE  path to the elaboration harness, when it is not on PATH
                        (e.g. elaborate/.venv/Scripts/svxprobe-elaborate.exe)

With no arguments the app opens the normal load form. Long flags accept either
one dash (-top) or two (--top).";

/// Parse launch arguments (the iterator must exclude the program name, e.g.
/// `std::env::args().skip(1)`).
///
/// - No arguments → `Ok(None)`: boot the normal GUI with today's load form.
/// - `-h`/`--help` → `Err(Help)`.
/// - A recognized, complete designlist (`-f` + `-top`) → `Ok(Some(_))`.
/// - Anything else (unknown flag, missing value, `-f` without `-top`, repeated
///   `-f`) → `Err(Usage(_))`.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<StartupArgs>, StartupError> {
    let mut it = args.into_iter().peekable();
    // No arguments at all: boot the normal GUI, no auto-load.
    if it.peek().is_none() {
        return Ok(None);
    }

    let mut filelist: Option<String> = None;
    let mut top: Option<String> = None;
    let mut incdirs: Vec<String> = Vec::new();
    let mut trace: Option<String> = None;
    let mut src_root: Option<String> = None;

    // Accept a long flag under either one dash (`-top`, EDA-style) or two
    // (`--top`); `value` pulls the following token, erroring if it is absent or
    // itself looks like a flag (`-f -top x` → the user forgot the filelist).
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| -> Result<String, StartupError> {
            match it.next() {
                Some(v) if !v.starts_with('-') => Ok(v),
                Some(v) => Err(StartupError::Usage(format!(
                    "{flag} expects a value, got flag '{v}'"
                ))),
                None => Err(StartupError::Usage(format!("missing value for {flag}"))),
            }
        };
        match arg.as_str() {
            "-h" | "--help" => return Err(StartupError::Help),
            "-f" | "--filelist" => {
                let v = value("-f")?;
                if filelist.is_some() {
                    return Err(StartupError::Usage(
                        "-f may be given only once (the session takes one filelist)".into(),
                    ));
                }
                filelist = Some(v);
            }
            "-top" | "--top" => top = Some(value("-top")?),
            "-I" | "--include" => incdirs.push(value("-I")?),
            "-trace" | "--trace" => trace = Some(value("-trace")?),
            "-src-root" | "--src-root" => src_root = Some(value("-src-root")?),
            other => {
                return Err(StartupError::Usage(format!("unknown argument: {other}")));
            }
        }
    }

    // `-f` and `-top` are required together — the designlist flow needs both.
    match (filelist, top) {
        (Some(filelist), Some(top)) => Ok(Some(StartupArgs {
            filelist,
            top,
            incdirs,
            trace: trace.unwrap_or_default(),
            src_root: src_root.unwrap_or_else(|| ".".to_string()),
        })),
        (Some(_), None) => Err(StartupError::Usage("-f requires -top <name>".into())),
        (None, Some(_)) => Err(StartupError::Usage("-top requires -f <filelist>".into())),
        (None, None) => Err(StartupError::Usage(
            "-f <filelist> and -top <name> are required".into(),
        )),
    }
}

/// What argv asked this process to do (#240).
///
/// `Gui` is the pre-existing behaviour verbatim — [`parse`]'s result, unchanged
/// — so adding the benchmark modes could not disturb the launch contract or its
/// tests. The two bench arms exist because a packaged app is the only benchmark
/// harness available on an isolated machine (no `cargo bench`, no toolchain).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Boot the desktop app, optionally auto-loading a designlist.
    Gui(Option<StartupArgs>),
    /// `--bench …` — run the scenario matrix and write a metrics file.
    Bench(BenchRequest),
    /// `--bench-scenario <rest…>` — run exactly one measured scenario in this
    /// process and exit. Deliberately **undocumented** in [`USAGE`]: it is the
    /// child half of the `--bench` self re-exec, not a user-facing flag. Peak
    /// RSS is only attributable to a process that did exactly one thing, which
    /// is why the parent spawns children instead of looping in-process.
    ///
    /// `rest` is passed through verbatim — the scenario CLI owns its own
    /// validation, usage text and exit codes, so the contract cannot fork.
    BenchScenario(Vec<String>),
}

/// The `--bench` flags. All optional: a bare `--bench` runs the default matrix
/// and writes `metrics-<stamp>.md` to the invocation directory.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BenchRequest {
    /// Include the 1M-node basis (slow, and the case that may OOM).
    pub full: bool,
    /// An elaborated `hierarchy.json` to measure as the `real` basis.
    pub model: Option<String>,
    /// Where to write the metrics file.
    pub out: Option<String>,
    /// Override the basis list entirely, e.g. `"665 100K"`.
    pub bases: Option<Vec<String>>,
    /// A designlist to elaborate into the `real` basis (#255) — a front-end to
    /// [`BenchRequest::model`], mutually exclusive with it.
    pub filelist: Option<String>,
    /// Top module name; required with (and only with) [`BenchRequest::filelist`].
    pub top: Option<String>,
    /// Include directories for the elaboration, repeatable.
    pub incdirs: Vec<String>,
    /// Keep the elaborated `hierarchy.json` here instead of a temp scratch dir,
    /// so a second run can skip elaboration entirely.
    pub model_out: Option<String>,
}

/// Peel the benchmark modes off argv, else delegate to [`parse`] unchanged.
///
/// `--bench` and `--bench-scenario` are recognized **only as the first
/// argument**. A stray `--bench` later in the line (`-f a.f --bench`) stays an
/// ordinary unknown-argument usage error rather than silently discarding the
/// GUI flags that preceded it.
pub fn parse_launch(args: impl IntoIterator<Item = String>) -> Result<Launch, StartupError> {
    let mut it = args.into_iter().peekable();
    match it.peek().map(String::as_str) {
        Some("--bench") => {
            it.next();
            parse_bench(it).map(Launch::Bench)
        }
        // Everything after the marker belongs to the scenario CLI, including a
        // `-h` — forwarding it verbatim is what keeps the two in lockstep.
        Some("--bench-scenario") => {
            it.next();
            Ok(Launch::BenchScenario(it.collect()))
        }
        _ => parse(it).map(Launch::Gui),
    }
}

fn parse_bench(args: impl IntoIterator<Item = String>) -> Result<BenchRequest, StartupError> {
    let mut req = BenchRequest::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| -> Result<String, StartupError> {
            match it.next() {
                Some(v) if !v.starts_with('-') => Ok(v),
                Some(v) => Err(StartupError::Usage(format!(
                    "{flag} expects a value, got flag '{v}'"
                ))),
                None => Err(StartupError::Usage(format!("missing value for {flag}"))),
            }
        };
        match arg.as_str() {
            "-h" | "--help" => return Err(StartupError::Help),
            "-full" | "--full" => req.full = true,
            "-model" | "--model" => req.model = Some(value("-model")?),
            "-out" | "--out" => req.out = Some(value("-out")?),
            // The designlist front-end (#255). Spelled exactly like the GUI
            // arm's flags, since they mean the same thing and are elaborated by
            // the same argv builder.
            "-f" | "--filelist" => req.filelist = Some(value("-f")?),
            "-top" | "--top" => req.top = Some(value("-top")?),
            "-I" | "--include" => req.incdirs.push(value("-I")?),
            "-model-out" | "--model-out" => req.model_out = Some(value("-model-out")?),
            // One shell word, whitespace-separated, mirroring the collector's
            // `--bases "golden 665"`. An all-whitespace value is a typo, not a
            // request for zero bases — reject it rather than run nothing.
            "-bases" | "--bases" => {
                let raw = value("-bases")?;
                let list: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
                if list.is_empty() {
                    return Err(StartupError::Usage(
                        "-bases needs at least one basis".into(),
                    ));
                }
                req.bases = Some(list);
            }
            other => {
                return Err(StartupError::Usage(format!(
                    "unknown argument for --bench: {other}"
                )));
            }
        }
    }
    check_designlist(&req)?;
    Ok(req)
}

/// The designlist flags' cross-flag rules (#255), shared in spirit with the
/// dev collector's `parse_args` — each one exists because the alternative is a
/// run that silently measures something other than what was asked for.
fn check_designlist(req: &BenchRequest) -> Result<(), StartupError> {
    let usage = |m: &str| Err(StartupError::Usage(m.to_string()));
    if req.filelist.is_some() && req.model.is_some() {
        // Elaborating and then measuring a *different* model would report
        // numbers for neither.
        return usage("-f and -model are mutually exclusive (-f elaborates one for you)");
    }
    match (&req.filelist, &req.top) {
        (Some(_), None) => return usage("-f requires -top <name>"),
        (None, Some(_)) => return usage("-top requires -f <filelist>"),
        _ => {}
    }
    if req.filelist.is_none() {
        // Silently ignoring these is how a run ends up measuring the default
        // matrix while the operator believes it elaborated their design.
        if !req.incdirs.is_empty() {
            return usage("-I requires -f <filelist>");
        }
        if req.model_out.is_some() {
            return usage("-model-out requires -f <filelist>");
        }
    } else if let Some(bases) = &req.bases {
        // An explicit -bases replaces the default list, so one without `real`
        // would elaborate the design and then never measure it.
        if !bases.iter().any(|b| b == "real") {
            return usage("-f elaborates the `real` basis, but -bases does not include it");
        }
    }
    Ok(())
}

/// The directory a relative launch path should resolve against: the directory
/// the user invoked from, not the tool's working directory.
///
/// `npm run tauri dev` runs the binary with its cwd set to `src-tauri` (the
/// tool path), so `current_dir()` there is wrong for a user's relative path —
/// but npm records the real invocation directory in `INIT_CWD`, which
/// propagates to the spawned binary. Prefer it; a bundled binary launched
/// straight from a terminal has no `INIT_CWD` and its `current_dir()` is
/// already the user's directory. The exception is an AppImage, whose start script
/// changes into the mounted image first; its runtime keeps the user's directory in
/// `OWD` (see [`crate::appimage::launch_dir`]). Pure (takes all candidates) so it is
/// testable without touching the environment.
pub fn invocation_dir(
    init_cwd: Option<OsString>,
    appimage_dir: Option<OsString>,
    current_dir: Option<PathBuf>,
) -> PathBuf {
    init_cwd
        .filter(|s| !s.is_empty())
        .or(appimage_dir.filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .or(current_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Make a possibly-relative path absolute against `cwd` (leaving it untouched
/// when already absolute or empty). Kept separate from existence checks so it
/// stays pure and testable without a filesystem.
pub fn resolve_path(p: &str, cwd: &Path) -> String {
    if p.is_empty() {
        return String::new();
    }
    let path = Path::new(p);
    if path.is_absolute() {
        p.to_string()
    } else {
        cwd.join(path).to_string_lossy().into_owned()
    }
}

/// Where a `--bench` run writes its metrics file: an explicit `-out` resolved
/// against the invocation directory, else `metrics-<stamp>.md` in it.
///
/// The dev `collect` bin defaults to `<target>/scale-bench/`, which a packaged
/// app has no analogue for — the invocation directory is the one place the user
/// can reliably find the file afterwards. Pure (takes the stamp) so the naming
/// is testable without a clock.
pub fn bench_out_path(out: Option<&str>, cwd: &Path, stamp: &str) -> PathBuf {
    match out.filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(resolve_path(p, cwd)),
        None => cwd.join(format!("metrics-{stamp}.md")),
    }
}

impl StartupArgs {
    /// Resolve the designlist/trace/src-root/incdir paths against `cwd` (so
    /// relative paths behave the same under `tauri dev` and a bundled binary),
    /// then check that the filelist and, if given, the trace are real files.
    /// Missing incdirs / a bad top name are left to the harness's existing
    /// error surface in the status line. Returns a plain message on a bad path
    /// (a distinct error from `parse`'s `Help`/`Usage`, so the caller never has
    /// to handle a `Help` that this path cannot produce).
    pub fn resolve(mut self, cwd: &Path) -> Result<Self, String> {
        self.filelist = resolve_path(&self.filelist, cwd);
        self.trace = resolve_path(&self.trace, cwd);
        self.src_root = resolve_path(&self.src_root, cwd);
        self.incdirs = self.incdirs.iter().map(|d| resolve_path(d, cwd)).collect();
        if !Path::new(&self.filelist).is_file() {
            return Err(format!(
                "filelist not found or not a file: {}",
                self.filelist
            ));
        }
        if !self.trace.is_empty() && !Path::new(&self.trace).is_file() {
            return Err(format!("trace not found or not a file: {}", self.trace));
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> StartupArgs {
        parse(args.iter().map(|s| s.to_string()))
            .expect("parse should succeed")
            .expect("should yield args")
    }

    #[test]
    fn no_args_boots_the_normal_gui() {
        assert_eq!(parse(std::iter::empty()), Ok(None));
    }

    #[test]
    fn happy_path_collects_the_designlist_fields() {
        let a = parse_ok(&[
            "-f",
            "soc.f",
            "-top",
            "soc_top",
            "-trace",
            "sim.fst",
            "-src-root",
            "rtl",
        ]);
        assert_eq!(a.filelist, "soc.f");
        assert_eq!(a.top, "soc_top");
        assert_eq!(a.trace, "sim.fst");
        assert_eq!(a.src_root, "rtl");
    }

    #[test]
    fn trace_and_src_root_are_optional_with_defaults() {
        let a = parse_ok(&["-f", "soc.f", "-top", "soc_top"]);
        assert_eq!(a.trace, "");
        assert_eq!(a.src_root, ".");
        assert!(a.incdirs.is_empty());
    }

    #[test]
    fn include_dirs_are_repeatable() {
        let a = parse_ok(&["-f", "soc.f", "-top", "soc_top", "-I", "rtl", "-I", "inc"]);
        assert_eq!(a.incdirs, vec!["rtl".to_string(), "inc".to_string()]);
    }

    #[test]
    fn long_flags_accept_one_or_two_dashes() {
        let one = parse_ok(&["-f", "soc.f", "-top", "soc_top"]);
        let two = parse_ok(&["-f", "soc.f", "--top", "soc_top"]);
        assert_eq!(one.top, "soc_top");
        assert_eq!(two.top, "soc_top");
    }

    #[test]
    fn filelist_without_top_is_a_usage_error() {
        assert!(matches!(
            parse(["-f", "soc.f"].iter().map(|s| s.to_string())),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn top_without_filelist_is_a_usage_error() {
        assert!(matches!(
            parse(["-top", "soc_top"].iter().map(|s| s.to_string())),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn repeated_filelist_is_rejected() {
        assert!(matches!(
            parse(
                ["-f", "a.f", "-f", "b.f", "-top", "t"]
                    .iter()
                    .map(|s| s.to_string())
            ),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn unknown_flag_is_a_usage_error() {
        assert!(matches!(
            parse(["--nope"].iter().map(|s| s.to_string())),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn missing_flag_value_is_a_usage_error() {
        assert!(matches!(
            parse(["-f"].iter().map(|s| s.to_string())),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn a_flag_where_a_value_is_expected_is_a_usage_error() {
        // `-f -top t` — the user forgot the filelist; catch it at the `-f`, not
        // by silently swallowing `-top` as the filelist value.
        assert!(matches!(
            parse(["-f", "-top", "t"].iter().map(|s| s.to_string())),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn a_repeated_single_value_flag_takes_the_last() {
        // `-f` is unique (one filelist per session); the other single-value
        // flags document last-wins.
        let a = parse_ok(&[
            "-f", "a.f", "-top", "t1", "-top", "t2", "-trace", "x", "-trace", "y",
        ]);
        assert_eq!(a.top, "t2");
        assert_eq!(a.trace, "y");
    }

    #[test]
    fn help_is_requested_explicitly() {
        assert_eq!(
            parse(["-h"].iter().map(|s| s.to_string())),
            Err(StartupError::Help)
        );
        assert_eq!(
            parse(["--help"].iter().map(|s| s.to_string())),
            Err(StartupError::Help)
        );
    }

    #[test]
    fn invocation_dir_prefers_init_cwd_over_current_dir() {
        // `npm run tauri dev` runs the binary with cwd = src-tauri (the tool
        // path) but records the user's real shell dir in INIT_CWD — prefer it
        // so relative launch paths resolve from where the user actually is.
        assert_eq!(
            invocation_dir(
                Some("/home/u/proj".into()),
                None,
                Some(PathBuf::from("/home/u/proj/app/src-tauri")),
            ),
            PathBuf::from("/home/u/proj"),
        );
        // A bundled binary launched from a terminal: no INIT_CWD, cwd is right.
        assert_eq!(
            invocation_dir(None, None, Some(PathBuf::from("/tmp/run"))),
            PathBuf::from("/tmp/run"),
        );
        // An AppImage: the cwd is inside the mounted image, OWD is right.
        assert_eq!(
            invocation_dir(
                None,
                Some("/home/u/proj".into()),
                Some(PathBuf::from("/tmp/.mount_x/usr")),
            ),
            PathBuf::from("/home/u/proj"),
        );
        // An empty INIT_CWD is treated as unset.
        assert_eq!(
            invocation_dir(
                Some("".into()),
                Some("".into()),
                Some(PathBuf::from("/tmp/run"))
            ),
            PathBuf::from("/tmp/run"),
        );
        // Neither available: fall back to the process cwd (".").
        assert_eq!(invocation_dir(None, None, None), PathBuf::from("."));
    }

    #[test]
    fn resolve_path_makes_relative_absolute_against_cwd() {
        let cwd = Path::new("/work/proj");
        assert_eq!(resolve_path("", cwd), "");
        // A relative path is joined under cwd; an absolute one is left alone.
        assert!(resolve_path("soc.f", cwd)
            .replace('\\', "/")
            .ends_with("/work/proj/soc.f"));
    }

    // --- parse_launch (#240) -------------------------------------------------

    fn launch(args: &[&str]) -> Result<Launch, StartupError> {
        parse_launch(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn launch_delegates_the_gui_cases_unchanged() {
        // The whole point of the delegating layer: every pre-existing launch
        // shape must survive byte-for-byte.
        assert_eq!(launch(&[]), Ok(Launch::Gui(None)));
        assert_eq!(launch(&["-h"]), Err(StartupError::Help));
        assert_eq!(
            launch(&["-f", "soc.f", "-top", "soc"]),
            Ok(Launch::Gui(Some(StartupArgs {
                filelist: "soc.f".into(),
                top: "soc".into(),
                incdirs: vec![],
                trace: String::new(),
                src_root: ".".into(),
            })))
        );
        assert!(matches!(launch(&["--nope"]), Err(StartupError::Usage(_))));
    }

    #[test]
    fn bare_bench_defaults_everything() {
        assert_eq!(
            launch(&["--bench"]),
            Ok(Launch::Bench(BenchRequest::default()))
        );
    }

    #[test]
    fn bench_accepts_its_flags_under_either_dash_style() {
        let want = Launch::Bench(BenchRequest {
            full: true,
            model: Some("m.json".into()),
            out: Some("o.md".into()),
            bases: None,
            ..BenchRequest::default()
        });
        assert_eq!(
            launch(&["--bench", "--full", "--model", "m.json", "--out", "o.md"]),
            Ok(want.clone())
        );
        assert_eq!(
            launch(&["--bench", "-full", "-model", "m.json", "-out", "o.md"]),
            Ok(want)
        );
    }

    #[test]
    fn bench_accepts_the_designlist_flags_under_either_dash_style() {
        let want = Launch::Bench(BenchRequest {
            filelist: Some("soc.f".into()),
            top: Some("soc_top".into()),
            incdirs: vec!["rtl/inc".into(), "vendor/inc".into()],
            model_out: Some("keep.json".into()),
            ..BenchRequest::default()
        });
        assert_eq!(
            launch(&[
                "--bench",
                "--filelist",
                "soc.f",
                "--top",
                "soc_top",
                "--include",
                "rtl/inc",
                "--include",
                "vendor/inc",
                "--model-out",
                "keep.json",
            ]),
            Ok(want.clone())
        );
        assert_eq!(
            launch(&[
                "--bench",
                "-f",
                "soc.f",
                "-top",
                "soc_top",
                "-I",
                "rtl/inc",
                "-I",
                "vendor/inc",
                "-model-out",
                "keep.json",
            ]),
            Ok(want)
        );
    }

    // Each rule exists because the alternative is a run that silently measures
    // something other than what was asked for — pin the messages, not just the
    // variant, since the message is the whole remedy the operator gets.
    #[test]
    fn bench_designlist_flags_require_each_other() {
        let msg = |args: &[&str]| match launch(args) {
            Err(StartupError::Usage(m)) => m,
            other => panic!("expected a usage error, got {other:?}"),
        };
        assert!(msg(&["--bench", "-f", "soc.f", "-model", "m.json"]).contains("mutually exclusive"));
        assert_eq!(msg(&["--bench", "-f", "soc.f"]), "-f requires -top <name>");
        assert_eq!(
            msg(&["--bench", "-top", "soc_top"]),
            "-top requires -f <filelist>"
        );
        assert_eq!(
            msg(&["--bench", "-I", "rtl/inc"]),
            "-I requires -f <filelist>"
        );
        assert_eq!(
            msg(&["--bench", "-model-out", "keep.json"]),
            "-model-out requires -f <filelist>"
        );
        // Elaborating a design and then not measuring it is always a mistake.
        assert!(msg(&[
            "--bench",
            "-f",
            "soc.f",
            "-top",
            "t",
            "-bases",
            "golden 665"
        ])
        .contains("does not include it"));
        assert!(launch(&[
            "--bench",
            "-f",
            "soc.f",
            "-top",
            "t",
            "-bases",
            "golden real"
        ])
        .is_ok());
    }

    #[test]
    fn bench_bases_splits_one_shell_word() {
        let Ok(Launch::Bench(req)) = launch(&["--bench", "-bases", "golden 665  100K"]) else {
            panic!("expected a bench launch");
        };
        assert_eq!(
            req.bases,
            Some(vec!["golden".into(), "665".into(), "100K".into()])
        );
        // Whitespace-only is a typo, not "run zero bases".
        assert!(matches!(
            launch(&["--bench", "-bases", "   "]),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn bench_rejects_unknown_flags_and_missing_values() {
        // A flag the bench arm does not take at all. (`-top` used to serve as
        // this probe; since #255 it is a *recognized* bench flag whose error
        // comes from the cross-flag rules — covered separately above.)
        assert!(matches!(
            launch(&["--bench", "-trace", "sim.vcd"]),
            Err(StartupError::Usage(_))
        ));
        assert!(matches!(
            launch(&["--bench", "-out"]),
            Err(StartupError::Usage(_))
        ));
        assert_eq!(launch(&["--bench", "-h"]), Err(StartupError::Help));
    }

    #[test]
    fn bench_scenario_forwards_its_tail_verbatim() {
        // Including tokens the GUI parser would reject and a `-h` — the
        // scenario CLI owns its own usage text and exit codes.
        assert_eq!(
            launch(&["--bench-scenario", "--basis", "665", "--mode", "nav"]),
            Ok(Launch::BenchScenario(vec![
                "--basis".into(),
                "665".into(),
                "--mode".into(),
                "nav".into(),
            ]))
        );
        assert_eq!(
            launch(&["--bench-scenario", "-h"]),
            Ok(Launch::BenchScenario(vec!["-h".into()]))
        );
        assert_eq!(
            launch(&["--bench-scenario"]),
            Ok(Launch::BenchScenario(vec![]))
        );
    }

    #[test]
    fn bench_flags_are_only_recognized_first() {
        // A late `--bench` must not silently discard the GUI flags before it.
        assert!(matches!(
            launch(&["-f", "soc.f", "-top", "soc", "--bench"]),
            Err(StartupError::Usage(_))
        ));
        assert!(matches!(
            launch(&["-trace", "t.vcd", "--bench-scenario"]),
            Err(StartupError::Usage(_))
        ));
    }

    #[test]
    fn usage_documents_bench_but_not_the_child_flag() {
        assert!(USAGE.contains("--bench"));
        // The child half is an implementation detail of the re-exec.
        assert!(!USAGE.contains("--bench-scenario"));
        // The designlist front-end (#255) and the harness override it needs on
        // the isolated machine are both user-facing.
        assert!(USAGE.contains("--bench -f <filelist.f>"));
        assert!(USAGE.contains("SVXPROBE_ELABORATE"));
    }

    #[test]
    fn bench_out_defaults_into_the_invocation_directory() {
        let cwd = Path::new("/work");
        assert_eq!(
            bench_out_path(None, cwd, "20260727-141530"),
            cwd.join("metrics-20260727-141530.md")
        );
        // An empty `-out` is the same as none, not a write to the directory.
        assert_eq!(
            bench_out_path(Some(""), cwd, "20260727-141530"),
            cwd.join("metrics-20260727-141530.md")
        );
    }

    #[test]
    fn bench_out_resolves_a_relative_path_but_keeps_an_absolute_one() {
        let cwd = Path::new("/work");
        assert_eq!(
            bench_out_path(Some("out/m.md"), cwd, "ignored"),
            PathBuf::from(resolve_path("out/m.md", cwd))
        );
        assert_eq!(
            bench_out_path(Some("/tmp/m.md"), cwd, "ignored"),
            PathBuf::from("/tmp/m.md")
        );
    }
}
