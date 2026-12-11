//! Built-in intents: Spanish (primary) and English trigger sets.
//!
//! Triggers are anchored: a slot-free phrase must be (close to) the whole utterance, and
//! a template must match from the first to the last token. That is what keeps
//! "¿cómo se dice calla en inglés?" from stopping the speech.

use std::sync::OnceLock;

use crate::intent::{Intent, ShortcutAction, canonical_colour};
use crate::matcher::{Action, Captures, Trigger};

/// All built-in triggers (cached).
pub(crate) fn builtins() -> &'static [Trigger] {
    static B: OnceLock<Vec<Trigger>> = OnceLock::new();
    B.get_or_init(build)
}

/// Exact lookup of a slot-free, non-learning built-in by normalised phrase.
pub(crate) fn exact_builtin(norm: &str) -> Option<Intent> {
    builtins()
        .iter()
        .filter(|t| !t.has_slots() && t.text() == norm)
        .find_map(|t| t.fixed_intent().cloned())
}

fn fixed(out: &mut Vec<Trigger>, intent: Intent, phrases: &[&str]) {
    for p in phrases {
        out.push(Trigger::new(p, Action::Fixed(intent.clone()), true));
    }
}

fn question(out: &mut Vec<Trigger>, intent: Intent, phrases: &[&str]) {
    for p in phrases {
        out.push(Trigger::new(p, Action::Fixed(intent.clone()), true).question());
    }
}

fn slotted(out: &mut Vec<Trigger>, builder: crate::matcher::Builder, patterns: &[&str]) {
    for p in patterns {
        out.push(Trigger::new(p, Action::Build(builder), true));
    }
}

fn build() -> Vec<Trigger> {
    let mut v = Vec::new();
    fixed(
        &mut v,
        Intent::Show,
        &[
            "aparece",
            "muestrate",
            "ensenate",
            "dejate ver",
            "vuelve",
            "ven",
            "ven aqui",
            "sal",
            "sal de ahi",
            "despierta",
            "despiertate",
            "show yourself",
            "appear",
            "come back",
            "come here",
            "wake up",
            "show up",
        ],
    );
    fixed(
        &mut v,
        Intent::Hide,
        &[
            "escondete",
            "ocultate",
            "desaparece",
            "vete",
            "largate",
            "esconderte",
            "hide",
            "hide yourself",
            "go away",
            "disappear",
        ],
    );
    fixed(
        &mut v,
        Intent::Sleep,
        &[
            "duermete",
            "a dormir",
            "vete a dormir",
            "echate a dormir",
            "descansa",
            "echate una siesta",
            "a la cama",
            "go to sleep",
            "sleep",
            "take a nap",
        ],
    );
    fixed(
        &mut v,
        Intent::StopTalking,
        &[
            "calla",
            "callate",
            "para",
            "para ya",
            "basta",
            "silencio",
            "deja de hablar",
            "cierra el pico",
            "chitón",
            "vale ya",
            "stop",
            "stop talking",
            "shut up",
            "be quiet",
            "quiet",
            "enough",
        ],
    );
    fixed(
        &mut v,
        Intent::Repeat,
        &[
            "repite",
            "repitelo",
            "repite eso",
            "repitemelo",
            "otra vez",
            "dilo otra vez",
            "puedes repetir",
            "puedes repetirlo",
            "repeat",
            "repeat that",
            "say that again",
            "again",
            "come again",
        ],
    );
    question(
        &mut v,
        Intent::Repeat,
        &[
            "que has dicho",
            "que dijiste",
            "como dices",
            "what did you say",
        ],
    );
    fixed(
        &mut v,
        Intent::Mute(true),
        &[
            "silenciate",
            "modo silencio",
            "mutea",
            "mutate",
            "no hables",
            "quitate la voz",
            "mute",
            "mute yourself",
            "go silent",
        ],
    );
    fixed(
        &mut v,
        Intent::Mute(false),
        &[
            "quita el silencio",
            "desactiva el silencio",
            "ya puedes hablar",
            "puedes hablar",
            "vuelve a hablar",
            "activa la voz",
            "unmute",
            "unmute yourself",
            "you can talk",
            "you can speak",
        ],
    );
    question(
        &mut v,
        Intent::Time,
        &[
            "que hora es",
            "dime la hora",
            "me dices la hora",
            "la hora",
            "que horas son",
            "sabes que hora es",
            "what time is it",
            "tell me the time",
            "whats the time",
            "the time",
        ],
    );
    fixed(
        &mut v,
        Intent::NewConversation,
        &[
            "nueva conversacion",
            "empieza una nueva conversacion",
            "empecemos de nuevo",
            "olvida esta conversacion",
            "borra la conversacion",
            "empieza de cero",
            "nueva charla",
            "reinicia la conversacion",
            "new conversation",
            "start over",
            "start a new conversation",
            "reset the conversation",
            "forget this conversation",
        ],
    );
    slotted(
        &mut v,
        colour_explicit,
        &[
            "ponte de color {colour}",
            "ponte color {colour}",
            "cambia de color a {colour}",
            "cambia el color a {colour}",
            "cambia tu color a {colour}",
            "pon el color {colour}",
            "cambiate a {colour}",
            "cambiate de color a {colour}",
            "change colour to {colour}",
            "change color to {colour}",
            "change your colour to {colour}",
            "change your color to {colour}",
        ],
    );
    slotted(
        &mut v,
        colour_strict,
        &[
            "ponte {colour}",
            "ponte en {colour}",
            "cambia a {colour}",
            "vistete de {colour}",
            "turn {colour}",
            "go {colour}",
            "be {colour}",
        ],
    );
    slotted(
        &mut v,
        remember,
        &[
            "recuerda que {fact}",
            "acuerdate de que {fact}",
            "acuerdate que {fact}",
            "apunta que {fact}",
            "memoriza que {fact}",
            "ten en cuenta que {fact}",
            "remember that {fact}",
            "note that {fact}",
        ],
    );
    slotted(
        &mut v,
        forget,
        &[
            "olvida que {fact}",
            "olvida lo de {fact}",
            "olvidate de {fact}",
            "olvidate de que {fact}",
            "borra que {fact}",
            "forget that {fact}",
            "forget about {fact}",
        ],
    );
    slotted(
        &mut v,
        alias_llama,
        &["llama {from} a {to}", "llamale {from} a {to}"],
    );
    slotted(
        &mut v,
        alias,
        &[
            "cuando diga {from} me refiero a {to}",
            "cuando digo {from} me refiero a {to}",
            "cuando diga {from} quiero decir {to}",
            "when i say {from} i mean {to}",
        ],
    );
    slotted(
        &mut v,
        shortcut_do,
        &[
            "cuando diga {phrase} haz {action}",
            "cuando digo {phrase} haz {action}",
            "when i say {phrase} do {action}",
        ],
    );
    slotted(
        &mut v,
        shortcut_ask,
        &[
            "cuando diga {phrase} pregunta {action}",
            "cuando digo {phrase} pregunta {action}",
            "cuando diga {phrase} preguntale {action}",
            "cuando diga {phrase} pide {action}",
            "when i say {phrase} ask {action}",
        ],
    );
    slotted(
        &mut v,
        shortcut_open,
        &[
            "cuando diga {phrase} abre {app}",
            "cuando digo {phrase} abre {app}",
            "when i say {phrase} open {app}",
        ],
    );
    slotted(
        &mut v,
        launch,
        &[
            "abre {app}",
            "abreme {app}",
            "lanza {app}",
            "arranca {app}",
            "inicia {app}",
            "ejecuta {app}",
            "open {app}",
            "launch {app}",
            "start {app}",
            "run {app}",
        ],
    );
    v
}

// ---------------------------------------------------------------------------------------
// Builders: validate slots, return the intent and its confidence on an exact template.
// ---------------------------------------------------------------------------------------

fn colour_explicit(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let norm = c.norm("colour");
    if c.tokens("colour").len() > 3 {
        return None;
    }
    match canonical_colour(&norm) {
        Some(p) => Some((Intent::SetColour(p.to_string()), 1.0)),
        // Probably a misheard palette name ("mentta"): offer the palette but stay below the
        // execution threshold, so System One (or Pando) confirms it.
        None => match near_palette(&norm) {
            Some(p) => Some((Intent::SetColour(p.to_string()), 0.7)),
            None => Some((Intent::SetColour(norm), 0.9)),
        },
    }
}

/// Palette whose name is within edit distance 2 of a single-word colour slot.
fn near_palette(norm: &str) -> Option<&'static str> {
    if norm.contains(' ') || norm.chars().count() < 4 {
        return None;
    }
    crate::intent::PALETTES
        .iter()
        .map(|p| (crate::fuzzy::levenshtein(norm, p), *p))
        .filter(|(d, _)| *d <= 2)
        .min_by_key(|(d, _)| *d)
        .map(|(_, p)| p)
}

fn colour_strict(c: &Captures<'_>) -> Option<(Intent, f32)> {
    canonical_colour(&c.norm("colour")).map(|p| (Intent::SetColour(p.to_string()), 0.95))
}

fn clean(s: String) -> String {
    s.trim_matches(|ch: char| !ch.is_alphanumeric()).to_string()
}

fn remember(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let f = clean(c.display("fact"));
    (!f.is_empty()).then_some((Intent::RememberFact(f), 0.95))
}

fn forget(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let f = clean(c.display("fact"));
    (!f.is_empty()).then_some((Intent::ForgetFact(f), 0.95))
}

const NOT_ALIAS_START: &[&str] = &["a", "al", "por", "para", "con", "en", "to"];

fn alias_parts(c: &Captures<'_>, max_from: usize) -> Option<(String, String)> {
    let from = c.tokens("from");
    let to = c.tokens("to");
    if from.is_empty() || from.len() > max_from || to.is_empty() || to.len() > 8 {
        return None;
    }
    if from.first().is_some_and(|f| NOT_ALIAS_START.contains(f)) {
        return None;
    }
    let (f, t) = (clean(c.display("from")), clean(c.display("to")));
    (!f.is_empty() && !t.is_empty()).then_some((f, t))
}

fn alias_llama(c: &Captures<'_>) -> Option<(Intent, f32)> {
    // "llama jefe a Pedro": from = "jefe", to = "Pedro". "llama a mi madre" never matches.
    let (from, to) = alias_parts(c, 3)?;
    Some((Intent::Alias { from, to }, 0.9))
}

fn alias(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let (from, to) = alias_parts(c, 5)?;
    Some((Intent::Alias { from, to }, 0.95))
}

fn shortcut_phrase(c: &Captures<'_>) -> Option<String> {
    let n = c.tokens("phrase").len();
    if n == 0 || n > 6 {
        return None;
    }
    let p = clean(c.display("phrase"));
    (!p.is_empty()).then_some(p)
}

fn shortcut_do(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let phrase = shortcut_phrase(c)?;
    let toks = c.tokens("action");
    let norm = c.norm("action");
    let action = if let Some(i) = exact_builtin(&norm) {
        ShortcutAction::Builtin(Box::new(i))
    } else if toks.len() >= 2 && matches!(toks[0], "abre" | "abreme" | "lanza" | "open" | "launch")
    {
        ShortcutAction::LaunchApp(app_name(c, "action", 1)?)
    } else {
        ShortcutAction::CannedPrompt(clean(c.display("action")))
    };
    Some((Intent::Shortcut { phrase, action }, 0.95))
}

fn shortcut_ask(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let phrase = shortcut_phrase(c)?;
    let toks = c.tokens("action");
    // "pregunta a Pando por el estado …" → "el estado …"
    let mut skip = 0;
    if toks.len() > 2 && toks[0] == "a" && toks[1] == "pando" {
        skip = 2;
    } else if toks.len() > 1 && toks[0] == "pando" {
        skip = 1;
    }
    if toks.len() > skip + 1 && matches!(toks[skip], "por" | "sobre" | "about") {
        skip += 1;
    }
    let prompt = clean(c.display_from("action", skip));
    if prompt.is_empty() {
        return None;
    }
    Some((
        Intent::Shortcut {
            phrase,
            action: ShortcutAction::CannedPrompt(prompt),
        },
        0.95,
    ))
}

fn shortcut_open(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let phrase = shortcut_phrase(c)?;
    let app = app_name(c, "app", 0)?;
    Some((
        Intent::Shortcut {
            phrase,
            action: ShortcutAction::LaunchApp(app),
        },
        0.95,
    ))
}

const ARTICLES: &[&str] = &[
    "el", "la", "los", "las", "un", "una", "mi", "the", "a", "an", "my",
];
const NOT_APPS: &[&str] = &[
    "comillas",
    "parentesis",
    "interrogacion",
    "exclamacion",
    "corchetes",
    "llaves",
    "la puerta",
    "puerta",
    "la ventana",
    "ventana",
    "los ojos",
    "ojos",
    "la boca",
    "boca",
];

/// App name from slot `name` after `skip` tokens, without leading articles.
fn app_name(c: &Captures<'_>, name: &str, skip: usize) -> Option<String> {
    let toks = c.tokens(name);
    let mut i = skip;
    while i < toks.len() && ARTICLES.contains(&toks[i]) {
        i += 1;
    }
    let rest = &toks[i.min(toks.len())..];
    if rest.is_empty() || rest.len() > 4 || NOT_APPS.contains(&rest.join(" ").as_str()) {
        return None;
    }
    let app = clean(c.display_from(name, i));
    (!app.is_empty()).then_some(app)
}

fn launch(c: &Captures<'_>) -> Option<(Intent, f32)> {
    let app = app_name(c, "app", 0)?;
    Some((Intent::LaunchApp(app), 0.9))
}
