//! Desktop entry lookup for "abre <app>" (pure parsing, no execution).
//!
//! The caller launches the result with `gtk-launch <id>` or `gio launch <path>` as a
//! plain argv, never through a shell (Q8).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::normalize::{Lang, normalize};

/// A launchable application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    /// Desktop file ID (`firefox.desktop`, `org.gnome.Nautilus.desktop`, `kde-foo.desktop`
    /// for `applications/kde/foo.desktop`).
    pub id: String,
    /// `Name=` (untranslated).
    pub name: String,
    /// `Exec=` as written (field codes included). Informational: do not run it.
    pub exec: String,
    /// The `.desktop` file.
    pub path: PathBuf,
}

/// `$XDG_DATA_HOME/applications` then each `$XDG_DATA_DIRS/applications`, with the spec
/// defaults (`~/.local/share`, `/usr/local/share:/usr/share`). Precedence order.
pub fn xdg_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(d) => dirs.push(PathBuf::from(d)),
        None => {
            if let Some(h) = &home {
                dirs.push(h.join(".local/share"));
            }
        }
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(
        data_dirs
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
    );
    let mut seen = HashSet::new();
    dirs.into_iter()
        .map(|d| d.join("applications"))
        .filter(|d| seen.insert(d.clone()))
        .collect()
}

/// Find the application best matching `name` in the XDG application dirs.
pub fn find_desktop_entry(name: &str) -> Option<DesktopEntry> {
    find_desktop_entry_in(&xdg_application_dirs(), name)
}

/// Find the application best matching `name` in `dirs` (each an `applications` dir, in
/// precedence order).
///
/// Match order: exact `Name` > name without spaces > ID > translated `Name` >
/// `GenericName` > `Keywords` > name starting with the query words > name containing them.
/// Hidden and `NoDisplay` entries and non-applications are skipped.
pub fn find_desktop_entry_in(dirs: &[PathBuf], name: &str) -> Option<DesktopEntry> {
    let q = normalize(name, Lang::Es);
    if q.is_empty() {
        return None;
    }
    let mut seen_ids = HashSet::new();
    let mut best: Option<(u32, DesktopEntry)> = None;
    for dir in dirs {
        let mut files = Vec::new();
        collect(dir, dir, &mut files, 0);
        files.sort();
        for (id, path) in files {
            // The first dir that defines an ID wins, even when that entry is hidden.
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(parsed) = parse(&text) else { continue };
            let score = score(&parsed, &id, &q);
            if score > 0 && best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((
                    score,
                    DesktopEntry {
                        id,
                        name: parsed.name,
                        exec: parsed.exec,
                        path,
                    },
                ));
            }
        }
    }
    best.map(|(_, e)| e)
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            collect(root, &p, out, depth + 1);
        } else if p.extension().is_some_and(|x| x == "desktop")
            && let Ok(rel) = p.strip_prefix(root)
        {
            let id = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("-");
            out.push((id, p));
        }
    }
}

#[derive(Debug, Default)]
struct Parsed {
    name: String,
    exec: String,
    names: Vec<String>,
    generic: Vec<String>,
    keywords: Vec<String>,
}

fn parse(text: &str) -> Option<Parsed> {
    let mut p = Parsed::default();
    let mut in_main = false;
    let mut kind = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        let base = k.split('[').next().unwrap_or(k);
        match base {
            "Type" => kind = v.to_string(),
            "Name" => {
                if k == "Name" {
                    p.name = v.to_string();
                } else {
                    p.names.push(v.to_string());
                }
            }
            "GenericName" => p.generic.push(v.to_string()),
            "Keywords" => p
                .keywords
                .extend(v.split(';').filter(|s| !s.is_empty()).map(str::to_string)),
            "Exec" => p.exec = v.to_string(),
            "Hidden" | "NoDisplay" if v.eq_ignore_ascii_case("true") => return None,
            _ => {}
        }
    }
    (kind == "Application" && !p.name.is_empty() && !p.exec.is_empty()).then_some(p)
}

fn score(p: &Parsed, id: &str, q: &str) -> u32 {
    let n = |s: &str| normalize(s, Lang::Es);
    let name = n(&p.name);
    let nospace = |s: &str| s.replace(' ', "");
    if name == q {
        return 100;
    }
    if nospace(&name) == nospace(q) {
        return 95;
    }
    let stem = id.strip_suffix(".desktop").unwrap_or(id);
    let last = stem.rsplit('.').next().unwrap_or(stem);
    if n(stem) == q || n(last) == q || nospace(&n(last)) == nospace(q) {
        return 90;
    }
    if p.names.iter().any(|x| n(x) == q) {
        return 85;
    }
    if p.generic.iter().any(|x| n(x) == q) {
        return 60;
    }
    if p.keywords.iter().any(|x| n(x) == q) {
        return 50;
    }
    let padded = format!(" {name} ");
    if name.starts_with(&format!("{q} ")) {
        return 40;
    }
    if padded.contains(&format!(" {q} ")) {
        return 30;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &str) -> std::io::Result<()> {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, body)
    }

    #[test]
    fn finds_entries_by_name_id_generic_and_precedence() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let sys = tempfile::tempdir()?;
        let (h, s) = (
            home.path().join("applications"),
            sys.path().join("applications"),
        );
        write(
            &s,
            "firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox Web Browser\nName[es]=Navegador web Firefox\nGenericName=Web Browser\nGenericName[es]=Navegador web\nKeywords=Internet;WWW;\nExec=firefox %u\n\n[Desktop Action new-window]\nName=New Window\nExec=firefox --new-window\n",
        )?;
        write(
            &s,
            "org.gnome.Nautilus.desktop",
            "[Desktop Entry]\nType=Application\nName=Files\nName[es]=Archivos\nExec=nautilus --new-window %U\n",
        )?;
        write(
            &s,
            "kde/kate.desktop",
            "[Desktop Entry]\nType=Application\nName=Kate\nExec=kate %U\n",
        )?;
        write(
            &s,
            "helper.desktop",
            "[Desktop Entry]\nType=Application\nName=Helper\nNoDisplay=true\nExec=helper\n",
        )?;
        write(
            &s,
            "link.desktop",
            "[Desktop Entry]\nType=Link\nName=Docs\nURL=https://example.org\n",
        )?;
        // user override hides the system Kate
        write(
            &h,
            "kde-kate.desktop",
            "[Desktop Entry]\nType=Application\nName=Kate\nHidden=true\nExec=kate\n",
        )?;
        let dirs = vec![h, s];

        let find = |q: &str| find_desktop_entry_in(&dirs, q);
        let ff = find("firefox");
        assert_eq!(ff.as_ref().map(|e| e.id.as_str()), Some("firefox.desktop"));
        assert_eq!(ff.as_ref().map(|e| e.exec.as_str()), Some("firefox %u"));
        assert_eq!(
            find("navegador web").map(|e| e.name),
            Some("Firefox Web Browser".to_string())
        );
        assert_eq!(
            find("Archivos").map(|e| e.id),
            Some("org.gnome.Nautilus.desktop".into())
        );
        assert_eq!(find("nautilus").map(|e| e.name), Some("Files".into()));
        assert_eq!(
            find("internet").map(|e| e.name),
            Some("Firefox Web Browser".into())
        );
        assert!(find("kate").is_none(), "hidden by the user dir");
        assert!(find("helper").is_none());
        assert!(find("docs").is_none());
        assert!(find("").is_none());
        assert!(find("thunderbird").is_none());
        Ok(())
    }
}
