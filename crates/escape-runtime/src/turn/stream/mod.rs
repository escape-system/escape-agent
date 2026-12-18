//! Streaming one model step: request dispatch, credential rotation, event
//! projection onto the assistant row, and step lifecycle persistence.

mod attempts;
mod events;
mod lifecycle;
mod retry;
mod step;

pub(in crate::turn) use retry::{
    MAX_KEY_ATTEMPTS, TRANSPORT_MAX_ATTEMPTS, classified_provider_error, classify_llm_error,
    is_key_rotatable,
};
