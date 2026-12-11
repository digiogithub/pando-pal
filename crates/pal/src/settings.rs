//! `pal settings` and the tray "Settings…" item: start the `pal-settings` window as a
//! detached child process (no shell).

use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Settings binary name.
pub const SETTINGS_BIN: &str = "pal-settings";

/// Where `pal-settings` is: next to the running `pal`, else the first match on `PATH`.
pub fn locate() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    locate_in(exe_dir.as_deref(), std::env::var_os("PATH"))
}

fn locate_in(exe_dir: Option<&Path>, path_var: Option<OsString>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = exe_dir.map(Path::to_path_buf).into_iter().collect();
    if let Some(p) = path_var {
        dirs.extend(std::env::split_paths(&p));
    }
    dirs.into_iter()
        .map(|d| d.join(SETTINGS_BIN))
        .find(|c| c.is_file())
}

/// Spawns `pal-settings` detached: own process group, stdin/stdout to /dev/null, stderr
/// inherited (its logs go where `pal`'s go). A thread reaps it so the daemon never keeps a
/// zombie. Returns the binary that was started.
pub fn spawn() -> Result<PathBuf, String> {
    let bin = locate().ok_or_else(|| format!("{SETTINGS_BIN} not found (next to pal, PATH)"))?;
    let mut child = Command::new(&bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", bin.display()))?;
    std::thread::Builder::new()
        .name("pal-settings-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })
        .map_err(|e| format!("reaper thread: {e}"))?;
    Ok(bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_exe_dir_then_path() -> Result<(), Box<dyn std::error::Error>> {
        let a = tempfile::tempdir()?;
        let b = tempfile::tempdir()?;
        let path_var = std::env::join_paths([b.path()])?;
        assert_eq!(locate_in(Some(a.path()), Some(path_var.clone())), None);
        std::fs::write(b.path().join(SETTINGS_BIN), "")?;
        assert_eq!(
            locate_in(Some(a.path()), Some(path_var.clone())),
            Some(b.path().join(SETTINGS_BIN))
        );
        std::fs::write(a.path().join(SETTINGS_BIN), "")?;
        assert_eq!(
            locate_in(Some(a.path()), Some(path_var)),
            Some(a.path().join(SETTINGS_BIN))
        );
        Ok(())
    }
}
