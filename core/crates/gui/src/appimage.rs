//! What running from an AppImage changes for the app, and how to undo it.
//!
//! The AppImage's start script changes into the mounted image and points
//! `PYTHONHOME`, `LD_LIBRARY_PATH`, `PATH` and others at folders inside it. That is
//! right for the app itself. It is wrong for a relative path the user typed, and for
//! a program from outside the image: with that `PYTHONHOME`, Python does not start,
//! so the elaboration harness could not run.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The root of the AppImage this process runs from, or `None` outside one.
///
/// `APPDIR` alone does not tell: a program started from *another* AppImage, such as
/// a terminal, inherits it. So the running executable has to be in that folder.
fn root() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("APPDIR").filter(|d| !d.is_empty())?);
    let exe = std::env::current_exe().ok()?;
    contains(&dir, &exe).then_some(dir)
}

fn contains(dir: &Path, exe: &Path) -> bool {
    dir.is_absolute()
        && (exe.starts_with(dir) || dir.canonicalize().is_ok_and(|d| exe.starts_with(d)))
}

/// The directory the user started the AppImage from, or `None` outside an AppImage.
///
/// The AppImage runtime sets `OWD` when it mounts the image, but not with
/// `APPIMAGE_EXTRACT_AND_RUN`: an `OWD` there comes from another AppImage. Relative
/// paths stay unsupported in that mode.
pub fn launch_dir() -> Option<OsString> {
    root()?;
    match std::env::var_os("APPIMAGE_EXTRACT_AND_RUN") {
        Some(_) => None,
        None => std::env::var_os("OWD").filter(|d| !d.is_empty()),
    }
}

/// A path the user gave, made absolute against [`launch_dir`]. Outside an AppImage it
/// stays as it is: there the working directory is the user's own.
pub fn user_path(path: String) -> String {
    match launch_dir() {
        Some(dir) => crate::startup::resolve_path(&path, Path::new(&dir)),
        None => path,
    }
}

/// Give `cmd` the environment the user has outside the AppImage. Does nothing when
/// this process does not run from one.
pub(crate) fn restore_env(cmd: &mut Command) {
    let Some(root) = root() else { return };
    for (key, value) in std::env::vars_os() {
        match without_image_paths(&value, &root) {
            Some(rest) if rest.is_empty() => cmd.env_remove(key),
            Some(rest) => cmd.env(key, rest),
            None => continue,
        };
    }
}

/// `value` as a path list without the entries inside `root`; `None` when there are none.
///
/// Empty entries go too: the start script leaves one behind when it puts its folders
/// in front of a variable that was not set.
fn without_image_paths(value: &OsStr, root: &Path) -> Option<OsString> {
    let entries: Vec<PathBuf> = std::env::split_paths(value).collect();
    if !entries.iter().any(|p| p.starts_with(root)) {
        return None;
    }
    let rest = entries
        .iter()
        .filter(|p| !p.as_os_str().is_empty() && !p.starts_with(root));
    // Joining cannot fail: the entries come from splitting at the same separator.
    Some(std::env::join_paths(rest).unwrap_or_default())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const ROOT: &str = "/tmp/.mount_appX";

    fn clean(value: &str) -> Option<String> {
        without_image_paths(OsStr::new(value), Path::new(ROOT))
            .map(|v| v.into_string().expect("utf-8"))
    }

    #[test]
    fn variables_set_only_by_the_image_become_empty() {
        // As recorded from the v0.3.0 AppImage.
        assert_eq!(clean("/tmp/.mount_appX/usr/"), Some(String::new()));
        assert_eq!(
            clean("/tmp/.mount_appX/usr/share/pyshared/:"),
            Some(String::new())
        );
        assert_eq!(
            clean("/tmp/.mount_appX//usr/lib/gtk-3.0"),
            Some(String::new())
        );
    }

    #[test]
    fn the_users_own_entries_stay_in_order() {
        assert_eq!(
            clean("/tmp/.mount_appX/usr/bin/:/home/u/venv/bin:/usr/bin"),
            Some("/home/u/venv/bin:/usr/bin".into())
        );
    }

    #[test]
    fn variables_without_image_paths_are_left_alone() {
        for v in [
            "",
            "/usr/bin:/bin",
            "a::b",
            "/tmp/.mount_appXY/usr",
            "Adwaita:light",
        ] {
            assert_eq!(clean(v), None, "{v}");
        }
    }

    #[test]
    fn an_inherited_appdir_of_another_program_does_not_count() {
        assert!(contains(
            Path::new(ROOT),
            Path::new("/tmp/.mount_appX/usr/bin/hdl-schemview")
        ));
        assert!(!contains(
            Path::new("/tmp/.mount_terminal"),
            Path::new("/usr/bin/hdl-schemview")
        ));
        assert!(!contains(
            Path::new("."),
            Path::new("/usr/bin/hdl-schemview")
        ));
    }
}
