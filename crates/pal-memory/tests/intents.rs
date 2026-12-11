//! Table-driven intent accuracy (built-ins, Spanish first, English second).

use pal_memory::{Intent, Memory, MemoryOptions, Resolution, ShortcutAction};

enum Exp {
    /// Confident local intent.
    Is(Intent),
    /// Plausible but must not execute: Unsure.
    Unsure,
    /// Not a local command (None or Unsure): never executes.
    Not,
}

use Exp::*;
use Intent as I;

fn s(v: &str) -> String {
    v.to_string()
}

fn table() -> Vec<(&'static str, Exp)> {
    vec![
        // show / hide / sleep
        ("Escóndete", Is(I::Hide)),
        ("Oye Pal, escóndete por favor", Is(I::Hide)),
        ("ocúltate", Is(I::Hide)),
        ("hide yourself", Is(I::Hide)),
        ("Aparece", Is(I::Show)),
        ("muéstrate", Is(I::Show)),
        ("ven aquí", Is(I::Show)),
        ("come back", Is(I::Show)),
        ("duérmete", Is(I::Sleep)),
        ("vete a dormir", Is(I::Sleep)),
        ("go to sleep", Is(I::Sleep)),
        ("escondate", Is(I::Hide)), // STT typo on a long word
        // colour
        ("ponte de color menta", Is(I::SetColour(s("menta")))),
        ("Cambia a coral", Is(I::SetColour(s("coral")))),
        ("ponte azul", Is(I::SetColour(s("cielo")))),
        ("cambia el color a lila", Is(I::SetColour(s("lila")))),
        ("change colour to mint", Is(I::SetColour(s("menta")))),
        ("ponte de color rosa", Is(I::SetColour(s("rosa")))),
        // stop / repeat / mute / time
        ("calla", Is(I::StopTalking)),
        ("¡Cállate!", Is(I::StopTalking)),
        ("para", Is(I::StopTalking)),
        ("para ya", Is(I::StopTalking)),
        ("deja de hablar", Is(I::StopTalking)),
        ("stop", Is(I::StopTalking)),
        ("shut up", Is(I::StopTalking)),
        ("repite", Is(I::Repeat)),
        ("¿Qué has dicho?", Is(I::Repeat)),
        ("say that again", Is(I::Repeat)),
        ("silénciate", Is(I::Mute(true))),
        ("modo silencio", Is(I::Mute(true))),
        ("mute", Is(I::Mute(true))),
        ("ya puedes hablar", Is(I::Mute(false))),
        ("unmute", Is(I::Mute(false))),
        ("¿Qué hora es?", Is(I::Time)),
        ("dime la hora", Is(I::Time)),
        ("what time is it?", Is(I::Time)),
        // learning
        (
            "Recuerda que mi proyecto principal es Pando",
            Is(I::RememberFact(s("mi proyecto principal es Pando"))),
        ),
        (
            "remember that my sister is called Ana",
            Is(I::RememberFact(s("my sister is called Ana"))),
        ),
        (
            "olvida que me gusta el café",
            Is(I::ForgetFact(s("me gusta el café"))),
        ),
        (
            "llama jefe a Pedro",
            Is(I::Alias {
                from: s("jefe"),
                to: s("Pedro"),
            }),
        ),
        (
            "Cuando diga el navegador me refiero a Firefox",
            Is(I::Alias {
                from: s("el navegador"),
                to: s("Firefox"),
            }),
        ),
        (
            "cuando diga 'estado' pregunta a Pando por el estado de los agentes",
            Is(I::Shortcut {
                phrase: s("estado"),
                action: ShortcutAction::CannedPrompt(s("el estado de los agentes")),
            }),
        ),
        (
            "cuando diga correo haz abre thunderbird",
            Is(I::Shortcut {
                phrase: s("correo"),
                action: ShortcutAction::LaunchApp(s("thunderbird")),
            }),
        ),
        (
            "cuando diga a la cama haz duérmete",
            Is(I::Shortcut {
                phrase: s("a la cama"),
                action: ShortcutAction::Builtin(Box::new(I::Sleep)),
            }),
        ),
        (
            "when I say mail open Thunderbird",
            Is(I::Shortcut {
                phrase: s("mail"),
                action: ShortcutAction::LaunchApp(s("Thunderbird")),
            }),
        ),
        // apps / conversation
        ("abre firefox", Is(I::LaunchApp(s("firefox")))),
        ("Abre el Firefox, porfa", Is(I::LaunchApp(s("Firefox")))),
        (
            "open Visual Studio Code",
            Is(I::LaunchApp(s("Visual Studio Code"))),
        ),
        ("nueva conversación", Is(I::NewConversation)),
        ("olvida esta conversación", Is(I::NewConversation)),
        ("start over", Is(I::NewConversation)),
        // fuzzy but not trusted
        ("recuerdo que mi gato se llama Tom", Unsure),
        ("abra firefox", Unsure),
        ("ponte de color mentta", Unsure),
        ("cambia el color a liila", Unsure),
        // negatives: questions or statements that merely contain a trigger word
        ("¿Cómo se dice calla en inglés?", Not),
        ("para qué sirve esto", Not),
        ("¿qué hora es en Tokio?", Not),
        ("el color menta me gusta mucho", Not),
        ("¿recuerdas cuando fuimos a la playa?", Not),
        ("llama a mi madre", Not),
        ("llama a Juan a las cinco", Not),
        ("cambia a la pestaña anterior", Not),
        ("no te escondas", Not),
        ("para el temporizador", Not),
        ("repite conmigo: hola mundo", Not),
        ("cuéntame un chiste", Not),
        ("abre comillas", Not),
        ("¿por qué te escondes?", Not),
        ("how do I stop a docker container", Not),
        ("what does mute mean", Not),
        ("explícame qué significa silencio administrativo", Not),
        ("pera", Not),
        ("", Not),
    ]
}

#[test]
fn intent_table() -> Result<(), Box<dyn std::error::Error>> {
    let m = Memory::open_in_memory(MemoryOptions::default())?;
    let rows = table();
    assert!(rows.len() >= 40);
    let mut failures = Vec::new();
    for (utt, exp) in &rows {
        let r = m.resolve(utt);
        let ok = match (exp, &r) {
            (Is(want), Resolution::Intent { intent, .. }) => intent == want,
            (Unsure, Resolution::Unsure { .. }) => true,
            (Not, Resolution::None | Resolution::Unsure { .. }) => true,
            _ => false,
        };
        if !ok {
            failures.push(format!("{utt:?} → {r:?}"));
        }
    }
    let total = rows.len();
    let passed = total - failures.len();
    println!(
        "intent accuracy: {passed}/{total} ({:.1}%)",
        100.0 * passed as f64 / total as f64
    );
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
    Ok(())
}

#[test]
fn aliases_and_shortcuts_take_part() -> Result<(), Box<dyn std::error::Error>> {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    m.add_alias("el navegador", "Firefox")?;
    assert_eq!(
        m.resolve("abre el navegador").intent(),
        Some(&I::LaunchApp(s("Firefox")))
    );
    // The alias command itself is not expanded.
    assert_eq!(
        m.resolve("llama navegador a Chromium").intent(),
        Some(&I::Alias {
            from: s("navegador"),
            to: s("Chromium")
        })
    );
    m.add_shortcut(
        "estado",
        ShortcutAction::CannedPrompt(s("¿cuál es el estado de los agentes?")),
    )?;
    assert_eq!(
        m.resolve("Estado").intent(),
        Some(&I::CannedPrompt(s("¿cuál es el estado de los agentes?")))
    );
    assert_eq!(
        m.resolve("oye pal, estado por favor").intent(),
        Some(&I::CannedPrompt(s("¿cuál es el estado de los agentes?")))
    );
    // Built-ins cannot be shadowed.
    assert!(
        m.add_shortcut("calla", ShortcutAction::CannedPrompt(s("x")))
            .is_err()
    );
    // A shortcut cannot run a learning intent.
    assert!(
        m.add_shortcut(
            "x y z",
            ShortcutAction::Builtin(Box::new(I::RememberFact(s("a"))))
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn known_apps_gate_launches() -> Result<(), Box<dyn std::error::Error>> {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    m.set_known_apps(["Firefox", "Visual Studio Code"]);
    assert_eq!(
        m.resolve("abre firefox").intent(),
        Some(&I::LaunchApp(s("firefox")))
    );
    assert!(matches!(
        m.resolve("abre la nevera"),
        Resolution::Unsure { .. }
    ));
    Ok(())
}
