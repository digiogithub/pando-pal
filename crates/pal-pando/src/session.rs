//! Persistence of Pal's Pando session id: one line in a file of Pal's data dir.

use std::io;
use std::path::{Path, PathBuf};

/// Where the session id lives. Missing file = no session yet.
#[derive(Debug, Clone)]
pub struct SessionStore {
    path: PathBuf,
}

impl SessionStore {
    /// A store backed by `path` (created on first save, parent dirs included).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored id, `None` when absent or empty.
    pub fn load(&self) -> io::Result<Option<String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => {
                let id = s.trim();
                Ok((!id.is_empty()).then(|| id.to_owned()))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Stores `id` atomically (write to a sibling temp file, then rename).
    pub fn save(&self, id: &str) -> io::Result<()> {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        std::fs::write(&tmp, format!("{id}\n"))?;
        std::fs::rename(&tmp, &self.path)
    }

    /// Forgets the session (absent is not an error).
    pub fn clear(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_clear() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let store = SessionStore::new(dir.path().join("a/b/pando-session"));
        assert_eq!(store.load().unwrap_or_else(|e| panic!("{e}")), None);
        store.save("abc-123").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.load().unwrap_or_else(|e| panic!("{e}")).as_deref(),
            Some("abc-123")
        );
        store.save("def").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.load().unwrap_or_else(|e| panic!("{e}")).as_deref(),
            Some("def")
        );
        store.clear().unwrap_or_else(|e| panic!("{e}"));
        store.clear().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(store.load().unwrap_or_else(|e| panic!("{e}")), None);
    }
}
