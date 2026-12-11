//! Bench-ish budget check: `resolve` ≤ 30 ms with 1k user shortcuts (proposal §3.6).
//! Runs in the (unoptimised) test profile, so release is comfortably faster.

use std::time::{Duration, Instant};

use pal_memory::{Memory, MemoryOptions, ShortcutAction};

#[test]
fn resolve_within_budget_with_1k_shortcuts() -> Result<(), Box<dyn std::error::Error>> {
    let mut m = Memory::open_in_memory(MemoryOptions::default())?;
    let words = [
        "estado",
        "agentes",
        "correo",
        "agenda",
        "proyecto",
        "servidor",
        "despliegue",
        "copia",
        "informe",
        "tareas",
        "reunion",
        "resumen",
        "noticias",
        "tiempo",
        "factura",
        "cliente",
    ];
    for i in 0..1000 {
        let a = words[i % words.len()];
        let b = words[(i / words.len()) % words.len()];
        m.add_shortcut(
            &format!("{a} {b} numero {i}"),
            ShortcutAction::CannedPrompt(format!("prompt {i}")),
        )?;
    }
    assert_eq!(m.list_shortcuts()?.len(), 1000);
    let utterances = [
        "escóndete",
        "¿Cómo se dice calla en inglés?",
        "recuerda que mi proyecto principal es Pando",
        "cuando diga estado pregunta a Pando por el estado de los agentes",
        "abre firefox",
        "estado agentes numero 16",
        "explícame cómo funciona el despliegue del servidor de producción con todos sus pasos",
        "¿qué hora es?",
    ];
    let mut worst = Duration::ZERO;
    let mut total = Duration::ZERO;
    let rounds = 5;
    for _ in 0..rounds {
        for u in utterances {
            let t = Instant::now();
            let _ = m.resolve(u);
            let e = t.elapsed();
            worst = worst.max(e);
            total += e;
        }
    }
    let mean = total / (rounds * utterances.len()) as u32;
    println!("resolve with 1k shortcuts: mean {mean:?}, worst {worst:?}");
    assert!(
        m.resolve("estado agentes numero 16").intent().is_some(),
        "user shortcut resolves"
    );
    assert!(mean <= Duration::from_millis(30), "mean {mean:?}");
    assert!(worst <= Duration::from_millis(60), "worst {worst:?}");
    Ok(())
}
