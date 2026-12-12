//! `reload_config`: what changed between the running config and the file on disk, and which
//! of those changes the daemon can apply live.
//!
//! Live: colour, `[context]` (read at every Pando request), `memory.log_utterances` (pause
//! learning), the Pando `model` (from the next turn on) and `hotkey_help`. Everything else
//! (voice, Pando endpoint/profile, memory on/off, `[decision]`,
//! any section added later) is reported as "restart needed" and only takes effect after
//! `pal daemon` restarts.

use pal_config::{Colour, Config};

/// What to do with a freshly read config.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReloadPlan {
    /// New colour to apply live.
    pub colour: Option<Colour>,
    /// New value of `memory.log_utterances` (pause learning) to apply live.
    pub logging: Option<bool>,
    /// `[context]` changed (live: read at every request).
    pub context: bool,
    /// `model` changed (live: sent with every Pando request).
    pub model: bool,
    /// Changed fields that only apply after a daemon restart.
    pub restart: Vec<&'static str>,
}

impl ReloadPlan {
    /// Compares the running config with the new one.
    pub fn new(old: &Config, new: &Config) -> Self {
        let mut plan = Self {
            colour: (old.colour != new.colour).then_some(new.colour),
            logging: (old.memory.log_utterances != new.memory.log_utterances)
                .then_some(new.memory.log_utterances),
            context: old.context != new.context,
            model: old.model != new.model,
            restart: Vec::new(),
        };
        if old.voice != new.voice {
            plan.restart.push("voice");
        }
        if old.pando_endpoint != new.pando_endpoint {
            plan.restart.push("pando endpoint");
        }
        if old.pando_profile != new.pando_profile {
            plan.restart.push("pando profile");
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
        probe.voice = old.voice.clone();
        probe.pando_endpoint.clone_from(&old.pando_endpoint);
        probe.model.clone_from(&old.model);
        probe.pando_profile.clone_from(&old.pando_profile);
        probe.context = old.context.clone();
        probe.memory = old.memory.clone();
        probe.decision = old.decision.clone();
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
        if self.context {
            applied.push("context");
        }
        if self.model {
            applied.push("model");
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
    fn restart_changes() {
        let old = Config::default();
        let mut new = old.clone();
        new.voice.end_of_speech_ms = 900;
        new.pando_endpoint = Some("http://127.0.0.1:9".to_owned());
        new.memory.enabled = false;
        new.decision.enabled = !old.decision.enabled;
        let p = ReloadPlan::new(&old, &new);
        assert_eq!(p.colour, None);
        assert_eq!(
            p.restart,
            vec!["voice", "pando endpoint", "memory on/off", "decision"]
        );
        assert!(
            p.summary()
                .starts_with("restart needed (pal daemon): voice")
        );
    }
}
