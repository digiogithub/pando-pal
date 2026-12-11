//! Persistence, facts, learning counters, export/import.

use pal_memory::{
    ClearScope, FactKind, ForgetOutcome, Intent, Memory, MemoryOptions, NewFact, Resolution,
    ShortcutAction,
};

type R = Result<(), Box<dyn std::error::Error>>;

#[test]
fn persists_and_migrates_idempotently() -> R {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("memory.db");
    {
        let mut m = Memory::open(&path)?;
        m.remember_fact("Mi proyecto principal es Pando")?;
        m.add_shortcut(
            "estado",
            ShortcutAction::CannedPrompt("estado de los agentes".into()),
        )?;
    }
    let m = Memory::open(&path)?;
    assert_eq!(m.list_facts()?.len(), 1);
    assert_eq!(m.list_shortcuts()?.len(), 1);
    assert_eq!(
        m.resolve("estado").intent(),
        Some(&Intent::CannedPrompt("estado de los agentes".into()))
    );
    Ok(())
}

#[test]
fn facts_crud_and_upsert() -> R {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    let a = m.remember_fact("mi proyecto principal es Pando")?;
    let b = m.remember_fact("Mi proyecto principal es Pando.")?;
    assert_eq!(a.id, b.id, "same normalised key → same fact");
    let n1 = m.remember_fact("me llamo José")?;
    let n2 = m.remember_fact("me llamo Pepe")?;
    assert_eq!(n1.id, n2.id);
    assert_eq!(n2.kind, FactKind::Name);
    assert_eq!(n2.value, "me llamo Pepe");
    assert!(m.update_fact(a.id, "mi proyecto principal es Pando Pal")?);
    assert_eq!(
        m.get_fact(a.id)?.map(|f| f.value),
        Some("mi proyecto principal es Pando Pal".into())
    );
    assert!(m.delete_fact(a.id)?);
    assert!(!m.delete_fact(a.id)?);
    assert!(
        m.add_fact(NewFact::explicit(FactKind::Preference, "  "))
            .is_err()
    );
    Ok(())
}

#[test]
fn forget_is_precise() -> R {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    m.remember_fact("me gusta el café solo")?;
    m.remember_fact("mi proyecto principal es Pando")?;
    m.remember_fact("el proyecto secundario es Bitácora")?;
    assert!(
        matches!(m.forget("me gusta el café solo")?, ForgetOutcome::Removed(v) if v.len() == 1)
    );
    assert!(matches!(m.forget("proyecto")?, ForgetOutcome::Ambiguous(v) if v.len() == 2));
    assert!(matches!(m.forget("lo de bitácora")?, ForgetOutcome::Removed(v) if v.len() == 1));
    assert_eq!(m.forget("los gatos")?, ForgetOutcome::NotFound);
    assert_eq!(m.list_facts()?.len(), 1);
    // via the intent
    assert!(m.apply_learning(&Intent::ForgetFact("proyecto principal".into()))?);
    assert!(m.list_facts()?.is_empty());
    Ok(())
}

#[test]
fn relevant_facts_rank_by_overlap_then_use() -> R {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    let pando = m.remember_fact("mi proyecto principal es Pando")?;
    m.remember_fact("me gusta el café solo")?;
    let agents = m.remember_fact("los agentes de Pando corren en el servidor nube")?;
    m.add_alias("jefe", "Pedro")?;
    let r = m.relevant_facts("¿cómo van los proyectos?", 3);
    assert_eq!(r, vec!["mi proyecto principal es Pando".to_string()]);
    // both mention Pando; the shorter fact wins on density
    let r = m.relevant_facts("háblame de Pando", 2);
    assert_eq!(r, vec![pando.value.clone(), agents.value.clone()]);
    // uses break the tie the other way when overlap is equal and heavy enough
    for _ in 0..30 {
        m.touch_fact(agents.id)?;
    }
    let r = m.relevant_facts("háblame de Pando", 1);
    assert_eq!(r, vec![agents.value.clone()]);
    // deterministic
    assert_eq!(
        m.relevant_facts("háblame de Pando", 2),
        m.relevant_facts("háblame de Pando", 2)
    );
    assert!(m.relevant_facts("hola", 3).is_empty());
    assert!(m.relevant_facts("Pando", 0).is_empty());
    // aliases are not facts for Pando
    assert!(m.relevant_facts("jefe", 3).is_empty());
    Ok(())
}

#[test]
fn learning_counts_and_suggests() -> R {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    let t0 = 1_800_000_000;
    for i in 0..3 {
        let u = "¿Cómo va el despliegue de producción?";
        let r = m.resolve(u);
        assert_eq!(r, Resolution::None);
        m.log_utterance_at(u, &r, t0 + i)?;
    }
    m.log_utterance_at("resume mi correo", &Resolution::None, t0)?;
    let sug = m.suggest_shortcuts(3)?;
    assert_eq!(sug.len(), 1);
    assert_eq!(sug[0].count, 3);
    assert_eq!(sug[0].trigger, "como va el despliegue de produccion");
    assert_eq!(
        sug[0].action,
        ShortcutAction::CannedPrompt("¿Cómo va el despliegue de producción?".into())
    );
    // Turning it into a shortcut removes the suggestion and counts uses.
    m.add_shortcut(&sug[0].phrase, sug[0].action.clone())?;
    assert!(m.suggest_shortcuts(3)?.is_empty());
    let u = "cómo va el despliegue de producción";
    let r = m.resolve(u);
    assert!(matches!(r, Resolution::Intent { .. }));
    m.log_utterance_at(u, &r, t0 + 10)?;
    assert_eq!(m.list_shortcuts()?[0].uses, 1);
    // Rolling window: 31 days later everything older is pruned.
    m.log_utterance_at("hola", &Resolution::None, t0 + 31 * 86_400)?;
    assert_eq!(m.utterance_count()?, 1);
    // Logging paused: nothing stored.
    m.set_logging(false);
    m.log_utterance_at("hola otra vez", &Resolution::None, t0 + 31 * 86_400)?;
    assert_eq!(m.utterance_count()?, 1);
    Ok(())
}

#[test]
fn export_import_roundtrip_and_clear() -> R {
    let mut a = Memory::open_in_memory(MemoryOptions::default())?;
    a.remember_fact("mi proyecto principal es Pando")?;
    a.add_alias("el navegador", "Firefox")?;
    a.add_shortcut("correo", ShortcutAction::LaunchApp("thunderbird".into()))?;
    let json = a.export_json()?;

    let mut b = Memory::open_in_memory(MemoryOptions::default())?;
    let rep = b.import_json(&json)?;
    assert_eq!((rep.facts, rep.shortcuts), (2, 1));
    assert_eq!(
        b.resolve("correo").intent(),
        Some(&Intent::LaunchApp("thunderbird".into()))
    );
    assert_eq!(
        b.resolve("abre el navegador").intent(),
        Some(&Intent::LaunchApp("Firefox".into()))
    );
    // Re-import is idempotent.
    b.import_json(&json)?;
    assert_eq!(b.list_facts()?.len(), 2);
    assert!(
        b.import_json(r#"{"format":"other","version":1,"facts":[],"shortcuts":[]}"#)
            .is_err()
    );

    b.clear(ClearScope::Shortcuts)?;
    assert!(b.list_shortcuts()?.is_empty());
    assert_eq!(b.resolve("correo"), Resolution::None);
    b.clear(ClearScope::All)?;
    assert!(b.list_facts()?.is_empty());
    Ok(())
}

#[test]
fn shortcut_crud() -> R {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    let s = m.add_shortcut(
        "buenos días",
        ShortcutAction::CannedPrompt("resume mi agenda".into()),
    )?;
    assert!(m.resolve("buenos días").intent().is_some());
    assert!(m.set_shortcut_enabled(s.id, false)?);
    assert_eq!(m.resolve("buenos días"), Resolution::None);
    assert!(m.set_shortcut_enabled(s.id, true)?);
    assert!(m.update_shortcut_action(s.id, ShortcutAction::Builtin(Box::new(Intent::Time)))?);
    assert_eq!(m.resolve("buenos días").intent(), Some(&Intent::Time));
    assert!(m.delete_shortcut(s.id)?);
    assert!(m.list_shortcuts()?.is_empty());
    Ok(())
}

#[test]
fn learning_intents_apply() -> R {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    let r = m.resolve("cuando diga estado pregunta a Pando por el estado de los agentes");
    let Some(i) = r.intent().cloned() else {
        panic!("not resolved: {r:?}");
    };
    assert!(m.apply_learning(&i)?);
    assert_eq!(
        m.resolve("estado").intent(),
        Some(&Intent::CannedPrompt("el estado de los agentes".into()))
    );
    assert!(!m.apply_learning(&Intent::Show)?);
    Ok(())
}
