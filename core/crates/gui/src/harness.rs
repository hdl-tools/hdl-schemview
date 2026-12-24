//! Which elaboration harness the app starts, and what it says when there is none.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::appimage;

/// The name the elaboration harness is resolved under, on `PATH`.
pub(crate) const HARNESS_BIN: &str = "svxprobe-elaborate";

/// Names the harness executable to use instead of one on `PATH` or the bundled one.
///
/// The isolated-machine runbook (`docs/benchmarking.md`) deliberately invokes
/// `elaborate/.venv/Scripts/svxprobe-elaborate.exe` **by absolute path** so uv
/// never tries to re-resolve the environment — which a `PATH`-only lookup
/// cannot express.
pub const HARNESS_ENV: &str = "SVXPROBE_ELABORATE";

/// The harness executable to spawn: [`HARNESS_ENV`], else [`HARNESS_BIN`] on `PATH`, else
/// the one that the installers carry (#277). A harness the user set up comes first.
///
/// A bare name is looked up on `PATH`; only a path is relative to the user's directory.
pub fn harness_bin() -> OsString {
    if let Some(bin) = configured() {
        return match appimage::launch_dir() {
            Some(dir) if Path::new(&bin).components().count() > 1 => {
                Path::new(&dir).join(bin).into()
            }
            _ => bin,
        };
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    pick(&path, std::env::current_exe().ok().as_deref())
}

fn configured() -> Option<OsString> {
    std::env::var_os(HARNESS_ENV).filter(|p| !p.is_empty())
}

/// [`HARNESS_BIN`] if a folder in `path` has it, else the one bundled with the app `exe`.
/// Without either it is the bare name too: starting that fails as "not found".
fn pick(path: &OsStr, exe: Option<&Path>) -> OsString {
    let file = format!("{HARNESS_BIN}{}", std::env::consts::EXE_SUFFIX);
    if std::env::split_paths(path).any(|dir| is_program(&dir.join(&file))) {
        return HARNESS_BIN.into();
    }
    exe.and_then(resource_dir)
        .map(|dir| dir.join("harness").join(&file))
        .filter(|p| is_program(p))
        .map_or_else(|| HARNESS_BIN.into(), Into::into)
}

/// Where Tauri's installers put `bundle.resources` for the app `exe`.
fn resource_dir(exe: &Path) -> Option<PathBuf> {
    // On macOS `exe` can be a link to the app, say in /usr/local/bin.
    let exe = exe.canonicalize().ok()?;
    let dir = exe.parent()?;
    if cfg!(windows) {
        // Not `exe`: canonical Windows paths start with `\\?\`, which not every program takes.
        std::path::absolute(dir.to_string_lossy().trim_start_matches(r"\\?\")).ok()
    } else if cfg!(target_os = "macos") {
        Some(dir.parent()?.join("Resources"))
    } else {
        // `productName` in tauri.conf.json.
        Some(dir.parent()?.join("lib/hdl-schemview"))
    }
}

fn is_program(path: &Path) -> bool {
    #[cfg(unix)]
    let runs = |m: &std::fs::Metadata| {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let runs = |_: &std::fs::Metadata| true;
    path.metadata().is_ok_and(|m| m.is_file() && runs(&m))
}

/// Message shown when there is no harness to start (#240).
///
/// The installers carry one, so this is an app built from source, or a wrong
/// [`HARNESS_ENV`]. It names the way that needs no harness too: elaborate elsewhere and
/// copy the JSON.
///
/// Multi-line by design; the status pane renders `\n` (`.log-row` is
/// `white-space: pre-wrap`).
pub fn harness_missing_message() -> String {
    missing_message(configured().as_deref())
}

fn missing_message(configured: Option<&OsStr>) -> String {
    if let Some(bin) = configured {
        return format!(
            "{HARNESS_ENV} is set to '{}', but there is no such program, so a designlist (.f)\n\
             cannot be elaborated. Correct it, or unset it to use the harness on PATH or the one\n\
             that a released app brings along.",
            bin.to_string_lossy()
        );
    }
    format!(
        "'{HARNESS_BIN}' was not found, so a designlist (.f) cannot be elaborated.\n\
         The released installers bring this elaboration harness along. This app has none beside\n\
         it, and there is none on PATH.\n\
         \n\
         Three ways forward:\n\
         \x20 1. Install the app from a release.\n\
         \x20 2. Install the harness, which needs Python 3.11+ with pyslang\n\
         \x20    (see elaborate/README.md), then reload.\n\
         \x20 3. Elaborate on another machine and copy the resulting hierarchy.json here,\n\
         \x20    then set the load mode to 'model JSON', choose that file and press Load.\n\
         \x20    See app/README.md."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Make `path` a file that counts as a program.
    fn program(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// An installed app in a folder of its own: that folder, the app's executable, and where
    /// its bundled harness belongs.
    fn install(test: &str) -> (PathBuf, PathBuf, PathBuf) {
        let id = std::process::id();
        let root = std::env::temp_dir().join(format!("svxprobe-harness-{id}-{test}"));
        let _ = std::fs::remove_dir_all(&root);
        let (exe, resources) = if cfg!(windows) {
            ("app/hdl-schemview.exe", "app")
        } else if cfg!(target_os = "macos") {
            (
                "A.app/Contents/MacOS/hdl-schemview",
                "A.app/Contents/Resources",
            )
        } else {
            ("usr/bin/hdl-schemview", "usr/lib/hdl-schemview")
        };
        program(&root.join(exe));
        let file = format!("{HARNESS_BIN}{}", std::env::consts::EXE_SUFFIX);
        let bundled = root.join(resources).join("harness").join(file);
        (root.clone(), root.join(exe), bundled)
    }

    #[test]
    fn the_bundled_harness_is_used_when_there_is_none_on_path() {
        let (tmp, exe, bundled) = install("none-on-path");
        let empty = tmp.join("empty").into_os_string();
        // Neither: the bare name, whose start fails as "not found".
        assert_eq!(pick(&empty, Some(&exe)), HARNESS_BIN);
        assert_eq!(pick(&empty, None), HARNESS_BIN);

        program(&bundled);
        let got = PathBuf::from(pick(&empty, Some(&exe)));
        assert!(!got.to_string_lossy().starts_with(r"\\?\"), "{got:?}");
        assert_eq!(got.canonicalize().unwrap(), bundled.canonicalize().unwrap());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn a_harness_on_path_goes_before_the_bundled_one() {
        let (tmp, exe, bundled) = install("path-first");
        program(&bundled);
        let bin = tmp.join("venv");
        program(&bin.join(bundled.file_name().unwrap()));
        let path = std::env::join_paths([tmp.join("empty"), bin]).unwrap();
        assert_eq!(pick(&path, Some(&exe)), HARNESS_BIN);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_app_finds_the_bundled_harness() {
        let (tmp, exe, bundled) = install("link");
        program(&bundled);
        let link = tmp.join("link");
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        let got = PathBuf::from(pick(OsStr::new(""), Some(&link)));
        assert_eq!(got, bundled.canonicalize().unwrap());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    // The message is the only guidance a user gets, so assert the facts it must carry.
    // Tested as a pure function: CI cannot provide "a machine without pyslang".
    #[test]
    fn harness_missing_message_stays_actionable() {
        let m = missing_message(None);
        assert!(m.contains(HARNESS_BIN), "names the binary");
        assert!(m.contains("PATH"), "says where it is looked up");
        assert!(m.contains("pyslang"), "names the real dependency");
        assert!(m.contains("from a release"), "which app has a harness");
        assert!(m.contains("elaborate/README.md"), "how to install");
        assert!(m.contains("hierarchy.json"), "the copy-a-model workflow");
        // The controls it names exist.
        let html = include_str!("../../../../app/index.html");
        assert!(m.contains("'model JSON'") && html.contains(">model JSON</option>"));
        assert!(m.contains("press Load.") && html.contains(">Load</button>"));
        assert!(
            m.contains("app/README.md"),
            "where the workflow is documented"
        );
        // Multi-line, which the status pane renders (.log-row is pre-wrap).
        assert!(m.lines().count() > 4);
    }

    #[test]
    fn a_wrong_setting_is_named_as_the_cause() {
        let m = missing_message(Some(OsStr::new("/old/harness")));
        assert!(
            m.contains(HARNESS_ENV) && m.contains("'/old/harness'"),
            "{m}"
        );
    }
}
