//! Pal's conversation with Pando (proposal §3.5, `docs/m2-design.md`).
//!
//! - [`Conversation`]: discovery (or a fixed endpoint), token and local CA through
//!   `pando-client`, reconnection with backoff, one persistent session whose id lives in a file,
//!   `ask` → streamed [`ReplyEvent`]s, `cancel`, `reset`.
//! - [`build_prompt`]: the v0.1 voice persona prefix + memory facts + app context (Q5, Q6).
//! - [`SentenceStream`]: incremental sentence segmentation for TTS (`speech` segmenter).
//!
//! Pando event mapping (`POST /api/v1/chat/stream`): `content_delta` → `Delta` (+ `Sentence`s);
//! `permission_request` → `NeedsApproval`; `question_request` → `Question`; `error` → `Error`;
//! `done` → `Done`; a body that closes early or a transport failure → `Offline`. `session`
//! updates the persisted id; `tool_call` and injected prompts flush the open sentence; thinking,
//! tools, usage, plan, heartbeat and system messages are ignored.

mod conversation;
mod prompt;
mod segment;
mod session;

pub use conversation::{
    Approval, Conversation, Error, PandoConfig, PandoStatus, ReplyEvent, Result, StatusWatch,
};
/// Pando's System One decision-model config (`GET /api/v1/config/decision-model`).
pub use pando_client::api::{ModelInfo, ModelList};
pub use pando_client::events::{DecisionModelConfig, DecisionRouter};
pub use prompt::{AGENT_BLOCK, AppContext, Ask, FACTS_TOKEN_BUDGET, PERSONA, build_prompt};
pub use segment::SentenceStream;
pub use session::SessionStore;
