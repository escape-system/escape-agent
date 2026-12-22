//! Building blocks for the log-only `session.request.envelope` event.
//!
//! The turn loop materialises one request as `base messages` (a pure function of
//! the `session_message` rows, via [`crate::prompt::messages_from_store`]) plus
//! a handful of volatile splices that cannot be recomputed from durable state.
//! This module renders the base messages canonically so the recorded
//! `base_digest` can be recomputed by any consumer from the rows alone, and it
//! collects the splices as `(kind, text)` pairs so they can be replayed
//! byte-for-byte.
//!
//! The canonical rendering is documented on
//! [`escape_types::payload::SessionRequestEnvelope`]'s module and implemented by
//! `render_message_into`; the two must stay in step. Rendering rules:
//!
//! | part | rendering |
//! |---|---|
//! | text | the text itself |
//! | image | `[image <media_type> <data.len()> bytes]` |
//! | document | `[document <media_type> <data.len()> bytes <filename or ->]` |
//! | tool call | `[tool_call <id> <name> <input json>]` |
//! | tool result | `[tool_result <tool_call_id> <name or -> <content> error=<bool>]` |
//!
//! The role name is the `Role` wire string (`user`, `assistant`, `tool`).
//! `render_message_into` writes directly into a pooled scratch buffer and the
//! digest is folded incrementally through
//! [`escape_types::payload::SequenceDigest`], so no per-message owned strings or
//! all-messages rendered vector are allocated.

use std::io::Write;

use escape_alloc::PooledBuf;
use escape_llm::{ContentPart, LlmMessage, Role};
use escape_types::payload::{RequestInjection, SequenceDigest};

/// Kind of the mid-epoch boxes/goal supplement splice.
pub(super) const KIND_EPOCH_SUPPLEMENT: &str = "epoch-supplement";
/// Kind of the output-limit continuation splice.
pub(super) const KIND_OUTPUT_CONTINUATION: &str = "output-continuation";
/// Kind of the empty-response / thinking-only continuation splice.
pub(super) const KIND_EMPTY_RESPONSE_CONTINUATION: &str = "empty-response-continuation";
/// Kind of the plugin `on_idle` stop-hook continuation splice.
pub(super) const KIND_STOP_HOOK_CONTINUATION: &str = "stop-hook-continuation";
/// Kind of the verification nudge splice.
pub(super) const KIND_VERIFY_NUDGE: &str = "verify-nudge";
/// Kind of the stall notice splice.
pub(super) const KIND_STALL_NOTICE: &str = "stall-notice";
/// Kind of the context-pressure reminder splice.
pub(super) const KIND_CONTEXT_PRESSURE: &str = "context-pressure";
/// Kind of the step-budget warning splice.
pub(super) const KIND_STEP_BUDGET: &str = "step-budget";
/// Kind of the tool-less final-call prompt splice ([`crate::prompt::MAX_STEPS_PROMPT`]).
pub(super) const KIND_MAX_STEPS: &str = "max-steps";

/// Everything the envelope needs that only the turn loop knows.
///
/// The request-building layers add the provider, model, tool order, system
/// digest and assistant id, so this seed is carried unchanged from `run_steps`
/// down to the single moment the request exists.
#[derive(Debug, Clone)]
pub(super) struct RequestEnvelopeSeed {
    /// Zero-based step ordinal inside this execution.
    pub(super) step: u32,
    /// How many messages the request derived from the durable rows.
    pub(super) base_messages: u32,
    /// Canonical digest of those messages, in order.
    pub(super) base_digest: String,
    /// The splices appended on top, in request order.
    pub(super) injections: Vec<RequestInjection>,
}

impl RequestEnvelopeSeed {
    /// Digest the base messages of one request.
    pub(super) fn new(step: u32, base: &[LlmMessage], injections: Vec<RequestInjection>) -> Self {
        let mut digest = SequenceDigest::new();
        let mut scratch = PooledBuf::with_capacity(256);
        for message in base {
            scratch.clear();
            render_message_into(message, &mut scratch);
            digest.update(scratch.as_slice());
        }
        Self {
            step,
            base_messages: u32::try_from(base.len()).unwrap_or(u32::MAX),
            base_digest: digest.finish(),
            injections,
        }
    }
}

/// Canonical rendering of one provider message, written into `out`.
fn render_message_into(message: &LlmMessage, out: &mut PooledBuf) {
    out.extend_from_slice(role_name(message.role).as_bytes());
    out.push(0x1e);
    for (index, part) in message.content.iter().enumerate() {
        if index > 0 {
            out.push(0x1f);
        }
        render_part_into(part, out);
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn render_part_into(part: &ContentPart, out: &mut PooledBuf) {
    match part {
        ContentPart::Text { text } => out.extend_from_slice(text.as_bytes()),
        ContentPart::Image { media_type, data } => {
            out.extend_from_slice(b"[image ");
            out.extend_from_slice(media_type.as_bytes());
            out.push(b' ');
            write_usize(out, data.len());
            out.extend_from_slice(b" bytes]");
        }
        ContentPart::Document {
            media_type,
            data,
            filename,
        } => {
            out.extend_from_slice(b"[document ");
            out.extend_from_slice(media_type.as_bytes());
            out.push(b' ');
            write_usize(out, data.len());
            out.extend_from_slice(b" bytes ");
            out.extend_from_slice(filename.as_deref().unwrap_or("-").as_bytes());
            out.push(b']');
        }
        ContentPart::ToolCall { id, name, input } => {
            out.extend_from_slice(b"[tool_call ");
            out.extend_from_slice(id.as_bytes());
            out.push(b' ');
            out.extend_from_slice(name.as_bytes());
            out.push(b' ');
            let start = out.len();
            if serde_json::to_writer(&mut *out, input).is_err() {
                out.truncate(start);
            }
            out.push(b']');
        }
        ContentPart::ToolResult {
            tool_call_id,
            name,
            content,
            is_error,
        } => {
            out.extend_from_slice(b"[tool_result ");
            out.extend_from_slice(tool_call_id.as_bytes());
            out.push(b' ');
            out.extend_from_slice(name.as_deref().unwrap_or("-").as_bytes());
            out.push(b' ');
            out.extend_from_slice(content.as_bytes());
            out.extend_from_slice(if *is_error {
                b" error=true]"
            } else {
                b" error=false]"
            });
        }
    }
}

fn write_usize(out: &mut PooledBuf, value: usize) {
    write!(&mut *out, "{value}").expect("writing to a pooled byte buffer cannot fail");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(text: &str) -> LlmMessage {
        LlmMessage::user(text)
    }

    fn canonical_message_of(message: &LlmMessage) -> String {
        let mut out = PooledBuf::new();
        render_message_into(message, &mut out);
        String::from_utf8(out.as_slice().to_vec()).expect("canonical rendering is valid UTF-8")
    }

    #[test]
    fn base_digest_changes_with_the_base_conversation_only() {
        let base = vec![user("hello"), LlmMessage::assistant("hi")];
        let seed = RequestEnvelopeSeed::new(0, &base, Vec::new());
        assert_eq!(seed.base_messages, 2);
        let same = RequestEnvelopeSeed::new(0, &base, Vec::new());
        assert_eq!(seed.base_digest, same.base_digest);

        let appended = RequestEnvelopeSeed::new(
            0,
            &base,
            vec![RequestInjection::new(KIND_STALL_NOTICE, "notice")],
        );
        assert_eq!(
            appended.base_messages, seed.base_messages,
            "a splice is not a base message"
        );
        assert_eq!(
            appended.base_digest, seed.base_digest,
            "the base digest covers the derived rows, not the splices"
        );

        let extended = vec![user("hello"), LlmMessage::assistant("hi"), user("more")];
        assert_ne!(
            RequestEnvelopeSeed::new(0, &extended, Vec::new()).base_digest,
            seed.base_digest
        );
    }

    #[test]
    fn base_digest_matches_canonical_message_sequence() {
        let base = vec![
            LlmMessage::new(
                Role::User,
                vec![
                    ContentPart::text("hi"),
                    ContentPart::image("image/png", "AAAA"),
                    ContentPart::document("application/pdf", "BBBBBB", Some("spec.pdf".to_owned())),
                ],
            ),
            LlmMessage::new(
                Role::Assistant,
                vec![
                    ContentPart::text("calling"),
                    ContentPart::tool_call("call_1", "read", json!({"path": "a.txt"})),
                ],
            ),
            LlmMessage::tool_result("call_1", Some("read".to_owned()), "ok", false),
            LlmMessage::tool_result("call_2", None, "failed", true),
        ];
        let rendered: Vec<String> = base.iter().map(canonical_message_of).collect();
        let sequential =
            escape_types::payload::digest_sequence(rendered.iter().map(String::as_str));
        let seed = RequestEnvelopeSeed::new(9, &base, Vec::new());
        assert_eq!(seed.step, 9);
        assert_eq!(seed.base_messages, 4);
        assert_eq!(
            seed.base_digest, sequential,
            "incremental pooled rendering must match the published digest"
        );
    }

    #[test]
    fn request_envelope_reuses_pooled_scratch_buffer() {
        let base = vec![user("hello"), LlmMessage::assistant("hi")];
        let before = escape_alloc::buffer_pool_stats();
        let first = RequestEnvelopeSeed::new(0, &base, Vec::new());
        let after_first = escape_alloc::buffer_pool_stats();
        let second = RequestEnvelopeSeed::new(0, &base, Vec::new());
        let after_second = escape_alloc::buffer_pool_stats();
        assert_eq!(first.base_digest, second.base_digest);
        assert!(
            after_first.returns > before.returns,
            "scratch buffer must be returned to the pool"
        );
        assert!(
            after_second.hits > after_first.hits,
            "next digest must reuse the pooled scratch buffer"
        );
    }

    #[test]
    fn canonical_rendering_is_stable_and_part_aware() {
        let message = LlmMessage::new(
            Role::Assistant,
            vec![
                ContentPart::text("hi"),
                ContentPart::tool_call("call_1", "read", json!({"path": "a.txt"})),
            ],
        );
        let rendered = canonical_message_of(&message);
        assert_eq!(
            rendered,
            "assistant\u{1e}hi\u{1f}[tool_call call_1 read {\"path\":\"a.txt\"}]"
        );
        assert_eq!(
            rendered,
            canonical_message_of(&message),
            "rendering is deterministic"
        );

        let tool = LlmMessage::tool_result("call_1", Some("read".to_owned()), "ok", false);
        assert_eq!(
            canonical_message_of(&tool),
            "tool\u{1e}[tool_result call_1 read ok error=false]"
        );
        let unlabelled = LlmMessage::tool_result("call_1", None, "ok", true);
        assert_eq!(
            canonical_message_of(&unlabelled),
            "tool\u{1e}[tool_result call_1 - ok error=true]"
        );
    }

    #[test]
    fn attachments_render_by_metadata_not_by_payload() {
        let message = LlmMessage::new(
            Role::User,
            vec![
                ContentPart::image("image/png", "AAAA"),
                ContentPart::document("application/pdf", "BBBBBB", Some("spec.pdf".to_owned())),
            ],
        );
        assert_eq!(
            canonical_message_of(&message),
            "user\u{1e}[image image/png 4 bytes]\u{1f}[document application/pdf 6 bytes spec.pdf]"
        );
    }
}
