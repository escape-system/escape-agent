//! Single-use, location-scoped WebSocket tickets for `/api/pty/:id/connect`.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Ticket lifetime: upstream mints 60-second single-use tickets.
pub(crate) const TICKET_TTL: Duration = Duration::from_secs(60);
const TICKET_TTL_SECS: u64 = 60;

/// One unconsumed WebSocket ticket.
#[derive(Debug)]
struct Ticket {
    pty_id: String,
    directory: String,
    expires: Instant,
}

/// Single-use, location-scoped WebSocket tickets.
///
/// Consumption removes the ticket in the same critical section that checks its
/// scope, so two concurrent attaches cannot both win.
#[derive(Debug, Default)]
pub(crate) struct TicketStore {
    tickets: Mutex<HashMap<String, Ticket>>,
}

impl TicketStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Mint a ticket scoped to `pty_id` and `directory`.
    ///
    /// Returns the opaque token and its lifetime in seconds for the wire.
    pub(crate) fn issue(&self, pty_id: &str, directory: &str) -> (String, u64) {
        let mut bytes = [0_u8; 32];
        escape_types::random::fill_bytes(&mut bytes);
        let token = escape_types::hex::encode(bytes);
        let now = Instant::now();
        let mut tickets = lock(&self.tickets);
        tickets.retain(|_, ticket| ticket.expires > now);
        tickets.insert(
            token.clone(),
            Ticket {
                pty_id: pty_id.to_owned(),
                directory: directory.to_owned(),
                expires: now + TICKET_TTL,
            },
        );
        (token, TICKET_TTL_SECS)
    }

    /// Consume `token` when it matches both the terminal and the location.
    ///
    /// A mismatched scope does not burn the ticket: that mirrors upstream's
    /// `Cache.invalidateWhen`, which only invalidates on a match.
    pub(crate) fn consume(&self, token: &str, pty_id: &str, directory: &str) -> bool {
        let now = Instant::now();
        let mut tickets = lock(&self.tickets);
        tickets.retain(|_, ticket| ticket.expires > now);
        let Some(ticket) = tickets.get(token) else {
            return false;
        };
        if ticket.pty_id != pty_id || ticket.directory != directory {
            return false;
        }
        tickets.remove(token);
        true
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
