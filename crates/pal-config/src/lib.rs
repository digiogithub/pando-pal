//! Pando Pal configuration.
//!
//! The file lives at `~/.config/pando-pal/config.toml` (XDG config dir). Every field has a
//! default, so a partial or empty file is valid; unknown fields are rejected to catch typos.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// File name inside the config directory.
pub const CONFIG_FILE: &str = "config.toml";

/// Errors while locating, reading or writing the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot determine the user's config directory (is $HOME set?)")]
    NoConfigDir,
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("cannot serialise config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Character colour palette (proposal §4.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Colour {
    #[default]
    Alamo,
    Coral,
    Menta,
    Cielo,
    Lila,
    Grafito,
}

impl Colour {
    /// All colours in display order.
    pub const ALL: [Colour; 6] = [
        Colour::Alamo,
        Colour::Coral,
        Colour::Menta,
        Colour::Cielo,
        Colour::Lila,
        Colour::Grafito,
    ];

    /// The config / IPC name.
    pub fn as_str(self) -> &'static str {
        match self {
            Colour::Alamo => "alamo",
            Colour::Coral => "coral",
            Colour::Menta => "menta",
            Colour::Cielo => "cielo",
            Colour::Lila => "lila",
            Colour::Grafito => "grafito",
        }
    }
}

/// Error for an unknown colour name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown colour {0:?} (expected alamo|coral|menta|cielo|lila|grafito)")]
pub struct UnknownColour(pub String);

impl std::str::FromStr for Colour {
    type Err = UnknownColour;

    /// Case-insensitive config name; `álamo` is accepted too.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.trim().to_lowercase();
        let key = if lower == "álamo" { "alamo" } else { &lower };
        Colour::ALL
            .into_iter()
            .find(|c| c.as_str() == key)
            .ok_or_else(|| UnknownColour(s.to_owned()))
    }
}

/// Which application context is sent to Pando with each request (decision Q5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextConfig {
    /// Send the focused window title (the app id is always sent unless excluded).
    pub send_title: bool,
    /// App ids for which no context at all is sent.
    pub exclude_apps: Vec<String>,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            send_title: true,
            exclude_apps: Vec::new(),
        }
    }
}

/// Default hotkey help text: Pal does not grab keys itself, COSMIC runs `pal talk`.
pub const DEFAULT_HOTKEY_HELP: &str =
    "COSMIC Settings > Keyboard > Custom shortcuts: add a shortcut that runs `pal talk`";

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Character colour.
    pub colour: Colour,
    /// TTS voice id (a `models` manifest id of kind `tts`).
    pub voice: String,
    /// Pando base URL; `None` means discovery (instance registry + fallback port).
    pub pando_endpoint: Option<String>,
    /// Pando model id for Pal's session; `None` lets Pando pick its default.
    pub model: Option<String>,
    /// Application context sent to Pando.
    pub context: ContextConfig,
    /// How to bind the talk hotkey (shown in settings and `pal status`).
    pub hotkey_help: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            colour: Colour::default(),
            voice: "piper-es_ES-davefx-medium".to_owned(),
            pando_endpoint: None,
            model: None,
            context: ContextConfig::default(),
            hotkey_help: DEFAULT_HOTKEY_HELP.to_owned(),
        }
    }
}

impl Config {
    /// Parses a TOML document (missing fields take their defaults).
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Serialises to TOML.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads `path`, writing the defaults there first when it does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        let io_err = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let cfg = Self::default();
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir).map_err(io_err)?;
                }
                let body = format!(
                    "# Pando Pal configuration. Missing fields take their defaults.\n\n{}",
                    cfg.to_toml()?
                );
                fs::write(path, body).map_err(io_err)?;
                Ok(cfg)
            }
            Err(e) => Err(io_err(e)),
        }
    }

    /// Writes the config to `path` atomically (temporary file + rename). Comments in an
    /// existing file are not preserved.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let io_err = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(io_err)?;
        }
        let body = format!(
            "# Pando Pal configuration. Missing fields take their defaults.\n\n{}",
            self.to_toml()?
        );
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body).map_err(io_err)?;
        fs::rename(&tmp, path).map_err(io_err)
    }

    /// Loads the default config file, creating it on first run.
    pub fn load_default() -> Result<(Self, PathBuf), ConfigError> {
        let path = default_path()?;
        let cfg = Self::load_or_create(&path)?;
        Ok((cfg, path))
    }
}

/// `~/.config/pando-pal` (XDG), honouring `$XDG_CONFIG_HOME`.
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    directories::ProjectDirs::from("", "", "pando-pal")
        .map(|d| d.config_dir().to_path_buf())
        .ok_or(ConfigError::NoConfigDir)
}

/// `~/.config/pando-pal/config.toml`.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join(CONFIG_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(c.colour, Colour::Alamo);
        assert!(c.context.send_title);
        assert!(c.context.exclude_apps.is_empty());
        assert_eq!(c.pando_endpoint, None);
        assert_eq!(c.model, None);
        assert!(!c.voice.is_empty());
        assert_eq!(c.hotkey_help, DEFAULT_HOTKEY_HELP);
    }

    #[test]
    fn empty_file_is_all_defaults() -> Result<(), ConfigError> {
        assert_eq!(Config::parse("", Path::new("x"))?, Config::default());
        Ok(())
    }

    #[test]
    fn partial_file_keeps_other_defaults() -> Result<(), ConfigError> {
        let c = Config::parse(
            "colour = \"lila\"\n[context]\nexclude_apps = [\"org.keepassxc.KeePassXC\"]\n",
            Path::new("x"),
        )?;
        assert_eq!(c.colour, Colour::Lila);
        assert!(c.context.send_title);
        assert_eq!(c.context.exclude_apps, vec!["org.keepassxc.KeePassXC"]);
        assert_eq!(c.voice, Config::default().voice);
        Ok(())
    }

    #[test]
    fn rejects_unknown_colour_and_fields() {
        assert!(Config::parse("colour = \"pink\"", Path::new("x")).is_err());
        assert!(Config::parse("colur = \"lila\"", Path::new("x")).is_err());
    }

    #[test]
    fn roundtrip() -> Result<(), ConfigError> {
        let c = Config {
            colour: Colour::Grafito,
            pando_endpoint: Some("http://localhost:8765".to_owned()),
            model: Some("claude-haiku".to_owned()),
            ..Config::default()
        };
        let text = c.to_toml()?;
        assert_eq!(Config::parse(&text, Path::new("x"))?, c);
        Ok(())
    }

    #[test]
    fn colour_names_match_serde() -> Result<(), ConfigError> {
        for col in Colour::ALL {
            let c = Config::parse(&format!("colour = \"{}\"", col.as_str()), Path::new("x"))?;
            assert_eq!(c.colour, col);
        }
        Ok(())
    }

    #[test]
    fn colour_from_str() {
        for col in Colour::ALL {
            assert_eq!(col.as_str().parse::<Colour>(), Ok(col));
            assert_eq!(col.as_str().to_uppercase().parse::<Colour>(), Ok(col));
        }
        assert_eq!(" Álamo ".parse::<Colour>(), Ok(Colour::Alamo));
        assert!("pink".parse::<Colour>().is_err());
    }

    #[test]
    fn save_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a/config.toml");
        let c = Config {
            colour: Colour::Menta,
            ..Config::default()
        };
        c.save(&path)?;
        assert_eq!(Config::load_or_create(&path)?, c);
        assert!(!path.with_extension("toml.tmp").exists());
        Ok(())
    }

    #[test]
    fn load_or_create_writes_defaults() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sub/config.toml");
        let c = Config::load_or_create(&path)?;
        assert_eq!(c, Config::default());
        assert!(path.is_file());
        // Second load reads the file back.
        assert_eq!(Config::load_or_create(&path)?, Config::default());
        Ok(())
    }
}
