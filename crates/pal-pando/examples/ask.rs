//! Asks a running Pando one question and prints the reply events with timings.
//!
//! ```text
//! cargo run -p pal-pando --example ask -- "Di hola en una frase"
//! ```
//!
//! Uses a fresh session (a session file in a temporary directory) unless
//! `PAL_PANDO_SESSION_FILE` names one. `PAL_PANDO_ENDPOINT` skips discovery and
//! `PAL_PANDO_MODEL` picks a model (default: Pando decides).

use std::time::Instant;

use pal_pando::{Ask, Conversation, PandoConfig, ReplyEvent};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "Di hola en una frase".to_owned());
    let tmp = tempfile::tempdir()?;
    let session_file = std::env::var_os("PAL_PANDO_SESSION_FILE")
        .map_or_else(|| tmp.path().join("pando-session"), Into::into);
    let mut cfg = PandoConfig::new(session_file);
    cfg.endpoint = std::env::var("PAL_PANDO_ENDPOINT").ok();
    cfg.model = std::env::var("PAL_PANDO_MODEL").ok();

    let t0 = Instant::now();
    let conv = Conversation::connect(cfg).await?;
    println!(
        "status        {:?} ({} ms)",
        conv.status(),
        t0.elapsed().as_millis()
    );

    let t_ask = Instant::now();
    let ms = || t_ask.elapsed().as_millis();
    let mut rx = conv.ask(Ask::new(question)).await?;
    println!("[{:>5} ms] stream open", ms());
    let (mut first_delta, mut first_sentence) = (None, None);
    while let Some(ev) = rx.recv().await {
        match &ev {
            ReplyEvent::Delta(_) => {
                first_delta.get_or_insert(ms());
            }
            ReplyEvent::Sentence(_) => {
                first_sentence.get_or_insert(ms());
            }
            _ => {}
        }
        println!("[{:>5} ms] {ev:?}", ms());
    }
    let done = ms();
    println!("session       {:?}", conv.session_id());
    println!(
        "timings       first delta {first_delta:?} ms, first sentence {first_sentence:?} ms, end {done} ms"
    );
    Ok(())
}
