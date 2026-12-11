//! `pal autostart enable|disable|status`: per-user opt-in to start `pal daemon` at login.
//!
//! The package ships the entry at `/usr/share/pando-pal/autostart/pando-pal.desktop` (not in
//! `/etc/xdg/autostart`, which would enable it for every user). `enable` writes
//! `$XDG_CONFIG_HOME/autostart/pando-pal.desktop` from the same template (embedded here), with
//! `Exec` pointing at this program: the AppImage file when running from an AppImage
//! (`$APPIMAGE`), else the running `pal` executable.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The packaged template (`packaging/linux/pando-pal-autostart.desktop`).
const TEMPLATE: &str = include_str!("../../../packaging/linux/pando-pal-autostart.desktop");
/// File name inside `~/.config/autostart`.
pub const FILE_NAME: &str = "pando-pal.desktop";

/// `~/.config/autostart/pando-pal.desktop` (honours `$XDG_CONFIG_HOME`).
pub fn user_entry() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.config_dir().join("autostart").join(FILE_NAME))
}

/// The program the autostart entry should run.
fn program() -> io::Result<PathBuf> {
    if let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from)
        && appimage.is_file()
    {
        return Ok(appimage);
    }
    std::env::current_exe()
}

/// The entry text for `program`: the template with its `Exec` line replaced.
pub fn entry_for(program: &Path) -> String {
    let exec = format!("Exec={} daemon", quote_exec(&program.to_string_lossy()));
    TEMPLATE
        .lines()
        .map(|l| {
            if l.starts_with("Exec=") {
                exec.as_str()
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// Quotes an `Exec` argument per the Desktop Entry spec when it has reserved characters.
fn quote_exec(arg: &str) -> String {
    const RESERVED: &[char] = &[
        ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(',
        ')', '`', '%',
    ];
    if !arg.contains(RESERVED) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            // A literal percent sign is written `%%` in Exec.
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    // Inside the .desktop file every backslash is itself escaped once more.
    out.replace('\\', "\\\\")
}

/// Runs `pal autostart <op>`; returns the line to print.
pub fn run(op: &str) -> Result<String, String> {
    let path = user_entry().ok_or("cannot determine the user's config directory")?;
    match op {
        "enable" => {
            let program = program().map_err(|e| format!("locating pal: {e}"))?;
            write_entry(&path, &entry_for(&program))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(format!(
                "autostart enabled: {} (runs {} daemon at login)",
                path.display(),
                program.display()
            ))
        }
        "disable" => match fs::remove_file(&path) {
            Ok(()) => Ok(format!("autostart disabled: removed {}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok("autostart was not enabled".to_owned())
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        },
        "status" => Ok(if path.is_file() {
            let exec = fs::read_to_string(&path)
                .ok()
                .and_then(|t| {
                    t.lines()
                        .find(|l| l.starts_with("Exec="))
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            format!("autostart enabled: {} ({exec})", path.display())
        } else {
            format!("autostart disabled (no {})", path.display())
        }),
        other => Err(format!("unknown autostart operation {other:?}")),
    }
}

fn write_entry(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("desktop.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_runs_the_daemon() {
        assert!(TEMPLATE.contains("\nExec=pal daemon\n"));
        assert!(TEMPLATE.starts_with("[Desktop Entry]\n"));
    }

    #[test]
    fn entry_points_at_program() {
        let e = entry_for(Path::new("/usr/bin/pal"));
        assert!(e.contains("\nExec=/usr/bin/pal daemon\n"), "{e}");
        assert_eq!(e.matches("Exec=").count(), 1);
        assert!(e.contains("NoDisplay=true"));
    }

    #[test]
    fn quotes_reserved_characters() {
        assert_eq!(quote_exec("/opt/pal"), "/opt/pal");
        assert_eq!(
            quote_exec("/home/a b/Pando Pal.AppImage"),
            "\"/home/a b/Pando Pal.AppImage\""
        );
        // `$` is escaped for the Exec parser, and the backslash once more for the file.
        assert_eq!(quote_exec("/x/$y"), "\"/x/\\\\$y\"");
        assert_eq!(quote_exec("/x/100%"), "\"/x/100%%\"");
    }

    #[test]
    fn enable_status_disable_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("autostart").join(FILE_NAME);
        write_entry(&path, &entry_for(Path::new("/usr/bin/pal")))?;
        assert!(fs::read_to_string(&path)?.contains("Exec=/usr/bin/pal daemon"));
        assert!(!path.with_extension("desktop.tmp").exists());
        fs::remove_file(&path)?;
        Ok(())
    }
}
