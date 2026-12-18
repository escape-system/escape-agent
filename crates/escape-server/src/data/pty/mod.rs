//! `/api/pty` HTTP routes and the PTY WebSocket attach.
//!
//! The manager is [`escape_pty::PtyManager`]; this module only shapes it for the
//! wire. Every handler answers `503 ServiceUnavailableError` when the manager
//! is not attached rather than pretending a terminal exists.
//!
//! Terminals are scoped to the location recorded at creation: a request that
//! resolves to another directory cannot list, read, update, delete or mint a
//! connect ticket for them (foreign ids answer `404 PtyNotFoundError`). The
//! connect ticket is bound to the terminal's stored location.
//!
//! # HTTP
//!
//! - `GET /api/pty` → location envelope with the `Pty[]` list (exited
//!   terminals stay listed until removed, like upstream).
//! - `POST /api/pty` → `CreatePty` (`command` → shell, `cwd` defaults to the
//!   request location, `size` defaults to 80×24) and `pty.created`.
//! - `GET /api/pty/:id` → one `Pty`, 404 `PtyNotFoundError` when unknown.
//! - `PUT /api/pty/:id` → title (`title`) and/or viewport resize (`size`),
//!   then the updated `Pty`; both fields apply when both are present.
//! - `DELETE /api/pty/:id` → terminate, wait up to three seconds for the exit,
//!   remove, publish `pty.exited` then `pty.deleted`, answer 204.
//! - `POST /api/pty/:id/connect-token` → `{ticket, expires_in: 60}` guarded by
//!   the `x-escape-ticket: 1` header. Unknown terminals are 404, every other
//!   request is 403.
//!
//! # WebSocket
//!
//! `GET /api/pty/:id/connect?ticket=&cursor=&location[directory]=` bypasses
//! Basic auth because the single-use ticket is the credential. Unknown query
//! parameters (`role`, `attachment_id`, …) are ignored. `cursor` is `-1` for
//! the live tail, a non-negative byte offset, or absent for the oldest retained
//! byte; the manager clamps an evicted cursor to the oldest retained byte.
//!
//! After the ticket is consumed atomically the socket sends the retained
//! backlog as binary frames of at most 64 KiB, then one control frame
//! (`0x00` followed by JSON `{"cursor":<n>}`). Live output follows as binary
//! frames. Inbound text and binary frames are written to the PTY verbatim when
//! they are valid UTF-8; invalid UTF-8 is dropped and nothing is ever passed
//! through a shell. On `Exited` the final retained bytes are flushed and the
//! socket closes with code 4404; the terminal itself stays observable until
//! `DELETE`.

mod handlers;
mod tickets;
mod types;
mod websocket;
mod wire;

pub use handlers::{connect_token, create, get, list, remove, update};
// Kept at the original module path even though it is only used inside `tickets`.
#[allow(unused_imports)]
pub(crate) use tickets::TICKET_TTL;
pub(crate) use tickets::TicketStore;
pub use types::{ConnectParams, CreatePayload, Size, UpdatePayload};
pub use websocket::connect;
