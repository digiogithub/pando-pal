//! [`CharacterScene`]: the [`pal_overlay::Scene`] that draws a [`pal_character::Character`].
//!
//! The scene runs on the overlay thread. The daemon changes it through a [`SceneControl`]
//! (shared, lock-protected desired values plus a generation counter) and then sends
//! [`OverlayCommand::WithScene`] with [`SceneControl::poke`], which makes the overlay apply the
//! change and redraw at once. `step` also picks up pending changes, so a lost poke only delays
//! them by a frame.

use std::sync::{Arc, Mutex};

use pal_character::{CharState, Character, Form, Inputs, Palette};
use pal_overlay::{OverlayCommand, Rect, Scene, tiny_skia};

/// Desired character parameters written by the daemon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneParams {
    pub state: CharState,
    pub palette: Palette,
    pub form: Form,
    pub velocity: (f32, f32),
    pub look_at: Option<(f32, f32)>,
    /// Microphone level 0..1 while listening.
    pub mic_level: f32,
    /// TTS output level 0..1 while speaking.
    pub speech_level: f32,
}

impl SceneParams {
    pub fn new(palette: Palette) -> Self {
        Self {
            state: CharState::Idle,
            palette,
            form: Form::Classic,
            velocity: (0.0, 0.0),
            look_at: None,
            mic_level: 0.0,
            speech_level: 0.0,
        }
    }
}

#[derive(Debug)]
struct Shared {
    generation: u64,
    params: SceneParams,
}

/// Daemon-side handle to the scene's parameters. Cheap to clone.
#[derive(Debug, Clone)]
pub struct SceneControl {
    inner: Arc<Mutex<Shared>>,
}

impl SceneControl {
    /// Replaces the parameters (applied on the next step or poke).
    pub fn set(&self, params: SceneParams) {
        if let Ok(mut s) = self.inner.lock()
            && s.params != params
        {
            s.params = params;
            s.generation = s.generation.wrapping_add(1);
        }
    }

    /// Current desired parameters.
    pub fn get(&self) -> Option<SceneParams> {
        self.inner.lock().ok().map(|s| s.params)
    }

    /// Overlay command that applies pending parameters now and redraws.
    pub fn poke() -> OverlayCommand {
        OverlayCommand::WithScene(Box::new(|scene: &mut dyn Scene| {
            // A zero step only syncs parameters (Character::step ignores dt <= 0).
            scene.step(0.0);
        }))
    }
}

/// The overlay scene: one character.
#[derive(Debug)]
pub struct CharacterScene {
    character: Character,
    control: Arc<Mutex<Shared>>,
    seen_gen: u64,
}

impl CharacterScene {
    /// New scene and the control handle that drives it.
    pub fn new(palette: Palette, seed: u64) -> (Self, SceneControl) {
        let shared = Arc::new(Mutex::new(Shared {
            generation: 0,
            params: SceneParams::new(palette),
        }));
        let scene = Self {
            character: Character::new(palette, seed),
            control: shared.clone(),
            seen_gen: 0,
        };
        (scene, SceneControl { inner: shared })
    }

    /// Applies pending parameters, if any.
    fn sync(&mut self) {
        let Ok(s) = self.control.lock() else {
            return;
        };
        if s.generation == self.seen_gen {
            return;
        }
        self.seen_gen = s.generation;
        let p = s.params;
        drop(s);
        apply(&mut self.character, &p);
    }

    #[cfg(test)]
    fn character(&self) -> &Character {
        &self.character
    }
}

/// Pushes `p` into `c` (state transitions are smoothed by the character's springs).
pub fn apply(c: &mut Character, p: &SceneParams) {
    if c.palette() != p.palette {
        c.set_palette(p.palette);
    }
    if c.form() != p.form {
        c.set_form(p.form);
    }
    let mut inputs: Inputs = c.inputs();
    inputs.velocity = p.velocity;
    inputs.look_at = p.look_at;
    inputs.mic_level = p.mic_level;
    inputs.speech_level = p.speech_level;
    c.set_inputs(inputs);
    c.set_state(p.state);
}

impl Scene for CharacterScene {
    fn step(&mut self, dt: f32) -> bool {
        self.sync();
        self.character.step(dt);
        self.character.is_animating()
    }

    fn render(&self, pixmap: &mut tiny_skia::PixmapMut, scale: f32) {
        self.character.render(pixmap, scale);
    }

    fn hit_region(&self) -> Vec<Rect> {
        self.character.hit_region()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_changes_reach_the_character_on_step() {
        let (mut scene, ctl) = CharacterScene::new(Palette::Alamo, 7);
        assert!(scene.step(1.0 / 60.0));
        assert_eq!(scene.character().state(), CharState::Idle);
        ctl.set(SceneParams {
            state: CharState::Thinking,
            palette: Palette::Menta,
            form: Form::Lumen,
            velocity: (10.0, 0.0),
            look_at: Some((1.0, 2.0)),
            mic_level: 0.5,
            speech_level: 0.25,
        });
        // A zero step (what `poke` runs) syncs without advancing time.
        scene.step(0.0);
        let c = scene.character();
        assert_eq!(c.state(), CharState::Thinking);
        assert_eq!(c.palette(), Palette::Menta);
        assert_eq!(c.form(), Form::Lumen);
        assert_eq!(c.inputs().look_at, Some((1.0, 2.0)));
        assert_eq!(c.inputs().velocity, (10.0, 0.0));
        assert_eq!(c.inputs().mic_level, 0.5);
        assert_eq!(c.inputs().speech_level, 0.25);
        assert_eq!(ctl.get().map(|p| p.state), Some(CharState::Thinking));
    }

    #[test]
    fn renders_and_has_a_hit_region() -> Result<(), String> {
        let (mut scene, _ctl) = CharacterScene::new(Palette::Coral, 1);
        scene.step(0.1);
        let side = pal_character::pixmap_size(1.0);
        let mut pm = tiny_skia::Pixmap::new(side, side).ok_or("pixmap")?;
        scene.render(&mut pm.as_mut(), 1.0);
        assert!(pm.pixels().iter().any(|p| p.alpha() > 0));
        assert!(!scene.hit_region().is_empty());
        Ok(())
    }
}
