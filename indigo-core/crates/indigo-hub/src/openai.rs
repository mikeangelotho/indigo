//! OpenAI-compatible inference gateway for external agent harnesses.
#[path = "openai_gateway.rs"]
mod gateway;
pub use gateway::{chat_completions, list_openai_models};
