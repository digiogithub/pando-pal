//! `reload_config`: what changed between the running config and the file on disk, and which
//! of those changes the daemon can apply live.
//!
//! Live: colour, shape, size, `[context]` (read at every Pando request), `memory.log_utterances` (pause
//! learning), the Pando `model` (from the next turn on), the rest of the Pando connection
//! (`[pando_serve]` folder, endpoint, profile: the connection is rebuilt), the assistant name,
//! how Pal listens (pause, wake phrase, follow-up) and `hotkey_help`. Everything else (voice, memory on/off, `[decision]`, any section added later) is reported as "restart needed" and only takes effect after
//! `pal daemon` restarts.

use pal_config::{Colour, Config, Shape};

fn clamped_size(c: &Config) -> u8 {
    c.size.clamp(pal_config::MIN_SIZE_PERCENT, 100)
}

/// What to do with a freshly read config.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReloadPlan {
    /// New colour to apply live.
    pub colour: Option<Colour>,
    /// New character shape to apply live.
    pub shape: Option<Shape>,
    /// New character size (percent) to apply live.
    pub size: Option<u8>,
    /// New value of `memory.log_utterances` (pause learning) to apply live.
    pub logging: Option<bool>,
    /// `[context]` changed (live: read at every request).
    pub context: bool,
    /// `model` changed (live: sent with every Pando request).
    pub model: bool,
    /// The Pando folder, command, endpoint or profile changed (live: reconnect).
    pub pando: bool,
    /// Pause length, wake phrase, follow-up or the assistant name changed (live).
    pub listening: bool,
    /// Only the list of folders changed (live: tray menu, names).
    pub folders: bool,
    /// `[agent]` changed (live: read at the start of every turn).
    pub agent: bool,
    /// `[speaker] check` or `min_score` changed (live: new voice tuning).
    pub speaker: bool,
    /// Changed fields that only apply after a daemon restart.
    pub restart: Vec<&'static str>,
}

impl ReloadPlan {
    /// Compares the running config with the new one.
    pub fn new(old: &Config, new: &Config) -> Self {
        let mut plan = Self {
            colour: (old.colour != new.colour).then_some(new.colour),
            shape: (old.shape != new.shape).then_some(new.shape),
            size: (clamped_size(old) != clamped_size(new)).then_some(new.size),
            logging: (old.memory.log_utterances != new.memory.log_utterances)
                .then_some(new.memory.log_utterances),
            context: old.context != new.context,
            model: old.model != new.model,
            pando: old.pando_serve.active != new.pando_serve.active
                || old.pando_serve.command != new.pando_serve.command
                || old.pando_endpoint != new.pando_endpoint
                || old.pando_profile != new.pando_profile,
            listening: old.assistant_name != new.assistant_name || {
                let mut v = old.voice.clone();
                v.copy_live(&new.voice);
                v != old.voice
            },
            folders: old.pando_serve.folders != new.pando_serve.folders,
            agent: old.agent != new.agent,
            speaker: old.speaker.check != new.speaker.check
                || old.speaker.min_score != new.speaker.min_score,
            restart: Vec::new(),
        };
        if old.speaker.model != new.speaker.model {
            plan.restart.push("speaker model");
        }
        if old.voice.needs_restart(&new.voice) {
            plan.restart.push("voice");
        }
        if old.memory.enabled != new.memory.enabled {
            plan.restart.push("memory on/off");
        }
        if old.decision != new.decision {
            plan.restart.push("decision");
        }
        // Anything else (sections added later): compare with every known field equalised.
        let mut probe = new.clone();
        probe.colour = old.colour;
        probe.size = old.size;
        probe.shape = old.shape;
        probe.assistant_name.clone_from(&old.assistant_name);
        probe.voice = old.voice.clone();
        probe.pando_endpoint.clone_from(&old.pando_endpoint);
        probe.model.clone_from(&old.model);
        probe.pando_profile.clone_from(&old.pando_profile);
        probe.context = old.context.clone();
        probe.memory = old.memory.clone();
        probe.decision = old.decision.clone();
        probe.pando_serve = old.pando_serve.clone();
        probe.agent = old.agent.clone();
        probe.presentation = old.presentation.clone();
        probe.speaker = old.speaker.clone();
        probe.hotkey_help.clone_from(&old.hotkey_help);
        if probe != *old {
            plan.restart.push("other settings");
        }
        plan
    }

    /// `applied: colour, context; restart needed: voice` (or `no changes`).
    pub fn summary(&self) -> String {
        let mut applied = Vec::new();
        if self.colour.is_some() {
            applied.push("colour");
        }
        if self.shape.is_some() {
            applied.push("shape");
        }
        if self.size.is_some() {
            applied.push("size");
        }
        if self.context {
            applied.push("context");
        }
        if self.model {
            applied.push("model");
        }
        if self.pando {
            applied.push("pando");
        }
        if self.listening {
            applied.push("listening");
        }
        if self.folders {
            applied.push("folder list");
        }
        if self.agent {
            applied.push("agent");
        }
        if self.speaker {
            applied.push("speaker check");
        }
        if let Some(on) = self.logging {
            applied.push(if on {
                "learning resumed"
            } else {
                "learning paused"
            });
        }
        let mut parts = Vec::new();
        if !applied.is_empty() {
            parts.push(format!("applied: {}", applied.join(", ")));
        }
        if !self.restart.is_empty() {
            parts.push(format!(
                "restart needed (pal daemon): {}",
                self.restart.join(", ")
            ));
        }
        if parts.is_empty() {
            "no changes".to_owned()
        } else {
            parts.join("; ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_changes() {
        let c = Config::default();
        let p = ReloadPlan::new(&c, &c);
        assert_eq!(p, ReloadPlan::default());
        assert_eq!(p.summary(), "no changes");
    }

    #[test]
    fn live_changes() {
        let old = Config::default();
        let mut new = old.clone();
        new.colour = Colour::Lila;
        new.context.send_title = false;
        new.context.exclude_apps = vec!["org.keepassxc.KeePassXC".to_owned()];
        new.memory.log_utterances = false;
        new.model = Some("copilot.gpt-6-luna".to_owned());
        new.hotkey_help = "x".to_owned();
        let p = ReloadPlan::new(&old, &new);
        assert_eq!(p.colour, Some(Colour::Lila));
        assert_eq!(p.logging, Some(false));
        assert!(p.context);
        assert!(p.model);
        assert!(p.restart.is_empty());
        assert_eq!(
            p.summary(),
            "applied: colour, context, model, learning paused"
        );
    }

    #[test]
    fn shape_is_live() {
        let old = Config::default();
        let mut new = old.clone();
        new.shape = Shape::Lumen;
        let p = ReloadPlan::new(&old, &new);
        assert_eq!(p.shape, Some(Shape::Lumen));
        assert!(p.restart.is_empty());
        assert_eq!(p.summary(), "applied: shape");
    }

    #[test]
    fn size_is_live() {
        let old = Config::default();
        let mut new = old.clone();
        new.size = 40;
        let p = ReloadPlan::new(&old, &new);
        assert_eq!(p.size, Some(40));
        assert!(p.restart.is_empty());
        assert_eq!(p.summary(), "applied: size");
        // 250 and 100 are the same size once clamped.
        new.size = 250;
        assert_eq!(ReloadPlan::new(&old, &new).size, None);
    }

    #[test]
    fn listening_changes_are_live() {
        let old = Config::default();
        let mut new = old.clone();
        new.voice.wake_enabled = true;
        new.voice.end_of_speech_ms += 100;
        let p = ReloadPlan::new(&old, &new);
        assert!(p.listening && p.restart.is_empty());
        assert_eq!(p.summary(), "applied: listening");
        let mut new = old.clone();
        new.assistant_name = "Ana".to_owned();
        assert!(ReloadPlan::new(&old, &new).listening);
    }

    #[test]
    fn pando_changes_are_live() {
        let old = Config::default();
        let mut new = old.clone();
        new.pando_serve.folders.push(pal_config::PandoFolder {
            name: "work".to_owned(),
            path: "/srv/work".into(),
        });
        let p = ReloadPlan::new(&old, &new);
        assert!(p.folders && !p.pando && p.restart.is_empty());
        assert_eq!(p.summary(), "applied: folder list");
        new.pando_serve.active = Some("/srv/work".into());
        assert!(ReloadPlan::new(&old, &new).pando);
        let mut new = old.clone();
        new.pando_endpoint = Some("http://127.0.0.1:9".to_owned());
        let p = ReloadPlan::new(&old, &new);
        assert!(p.pando && p.restart.is_empty());
        assert_eq!(p.summary(), "applied: pando");
    }

    #[test]
    fn restart_changes() {
        let old = Config::default();
        let mut new = old.clone();
        new.voice.language = "en".to_owned();
        new.memory.enabled = false;
        new.decision.enabled = !old.decision.enabled;
        let p = ReloadPlan::new(&old, &new);
        assert_eq!(p.colour, None);
        assert!(!p.pando);
        assert_eq!(p.restart, vec!["voice", "memory on/off", "decision"]);
        assert!(
            p.summary()
                .starts_with("restart needed (pal daemon): voice")
        );
    }
}
