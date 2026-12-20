//! Identifier generation, compatible with the upstream 26-character format.
//!
//! Upstream: 6 bytes of `(unix_ms * 0x1000 + counter)` rendered as 12 hex
//! characters, followed by 14 base62 characters. Sessions use the bitwise
//! complement so newer sessions sort first; events and messages do not.

use std::fmt;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::random;

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

static LAST_STAMP: Mutex<(u64, u16)> = Mutex::new((0, 0));

fn advance_stamp(state: &mut (u64, u16), wall_ms: u64) -> (u64, u16) {
    let (last_ms, counter) = *state;
    let next = if wall_ms > last_ms {
        (wall_ms, 0)
    } else if counter < 0x0fff {
        (last_ms, counter + 1)
    } else {
        (last_ms.saturating_add(1), 0)
    };
    *state = next;
    next
}

fn next_stamp(wall_ms: u64) -> (u64, u16) {
    let mut guard = LAST_STAMP.lock().unwrap_or_else(PoisonError::into_inner);
    advance_stamp(&mut guard, wall_ms)
}

fn raw(descending: bool) -> String {
    let wall_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let (millis, counter) = next_stamp(wall_ms);
    let value = millis.wrapping_mul(0x1000).wrapping_add(u64::from(counter));
    let value = if descending { !value } else { value };

    let mut out = String::with_capacity(26);
    write!(out, "{:012x}", value & 0xffff_ffff_ffff).expect("writing to a String cannot fail");

    for _ in 0..14 {
        let idx = random::random_index(BASE62.len());
        out.push(BASE62[idx] as char);
    }
    out
}

macro_rules! id_type {
    ($name:ident, $prefix:literal, $constructor:ident, $descending:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Generate a new identifier with this type's prefix.
            #[must_use]
            pub fn $constructor() -> Self {
                Self(format!("{}{}", $prefix, raw($descending)))
            }

            /// Construct from an already-prefixed wire value.
            #[must_use]
            pub fn from_wire(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// Borrow the wire representation.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Consume into the wire representation.
            #[must_use]
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

id_type!(EventId, "evt_", new, false);
id_type!(SessionId, "ses_", new, true);
id_type!(MessageId, "msg_", new, false);
id_type!(PermissionRequestId, "per_", new, false);
id_type!(SavedPermissionId, "psv_", new, true);
id_type!(ProjectId, "prj_", new, true);
id_type!(ObservationId, "obs_", new, false);
id_type!(GoalId, "gol_", new, true);
id_type!(MemoryId, "mem_", new, true);
id_type!(ContextBoxId, "box_", new, false);
id_type!(LaneId, "lan_", new, false);
id_type!(RepairId, "obr_", new, false);
id_type!(MissionId, "mis_", new, false);
id_type!(WaitId, "wait_", new, false);
id_type!(CheckpointId, "chk_", new, false);
id_type!(VerificationId, "ver_", new, false);
id_type!(PlanNodeId, "pln_", new, false);
id_type!(AutomationId, "aut_", new, false);

/// Message ids for event-backed messages are derived by replacing the prefix.
#[must_use]
pub fn message_id_from_event(event: &EventId) -> MessageId {
    let raw = event
        .as_str()
        .strip_prefix("evt_")
        .or_else(|| event.as_str().split_once('_').map(|(_, rest)| rest))
        .unwrap_or(event.as_str());
    MessageId::from_wire(format!("msg_{raw}"))
}

/// Stable project id derived from a canonical directory (FNV-1a, 16 hex).
#[must_use]
pub fn project_id_from_directory(directory: &str) -> ProjectId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in directory.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ProjectId::from_wire(format!("prj_{hash:016x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_26_chars_after_prefix() {
        assert_eq!(SessionId::new().as_str().len(), 30);
        assert_eq!(EventId::new().as_str().len(), 30);
        assert_eq!(MessageId::new().as_str().len(), 30);
        assert!(SessionId::new().as_str().starts_with("ses_"));
        assert!(EventId::new().as_str().starts_with("evt_"));
        assert!(ContextBoxId::new().as_str().starts_with("box_"));
    }

    #[test]
    fn repair_id_keeps_the_obr_shape() {
        // `notifier.rs` used to derive this by swapping the `evt_` prefix of a
        // freshly generated `EventId`. The typed id must produce the same
        // prefix and total length so persisted `observer_repair.id` values keep
        // their shape.
        let repair = RepairId::new();
        assert!(repair.as_str().starts_with("obr_"), "{repair}");
        assert_eq!(repair.as_str().len(), EventId::new().as_str().len());
        // Same suffix width: 26 characters after the prefix.
        assert_eq!(repair.as_str().len(), "obr_".len() + 26);
        assert!(
            repair.as_str()["obr_".len()..]
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
        );
        assert_ne!(RepairId::new(), RepairId::new());
    }

    #[test]
    fn ids_are_unique() {
        let a = SessionId::new();
        let b = SessionId::new();
        assert_ne!(a, b);
    }

    #[test]
    fn message_id_derives_from_event() {
        let event = EventId::from_wire("evt_0123456789abABCDEFGHIJKLMN");
        assert_eq!(
            message_id_from_event(&event).as_str(),
            "msg_0123456789abABCDEFGHIJKLMN"
        );
    }

    #[test]
    fn project_id_is_stable() {
        assert_eq!(
            project_id_from_directory("C:/work"),
            project_id_from_directory("C:/work")
        );
        assert_ne!(
            project_id_from_directory("C:/work"),
            project_id_from_directory("C:/other")
        );
    }

    #[test]
    fn ids_stay_monotonic_across_counter_rollover_and_clock_skew() {
        let mut state = (1_700_000_000_000_u64, 4094_u16);
        let mut stamps = Vec::with_capacity(11);
        for _ in 0..10 {
            stamps.push(advance_stamp(&mut state, 1_700_000_000_000));
        }
        // Backward wall clock jump must still advance monotonically.
        stamps.push(advance_stamp(&mut state, 1_699_999_999_000));
        for pair in stamps.windows(2) {
            assert!(
                pair[0] < pair[1],
                "stamps must stay strictly monotonic: {:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(stamps[0], (1_700_000_000_000, 4095));
        assert_eq!(stamps[1], (1_700_000_000_001, 0));
    }

    #[test]
    fn message_id_from_event_handles_missing_evt_prefix() {
        let foreign = EventId::from_wire("ses_0123456789abABCDEFGHIJKLMN");
        assert_eq!(
            message_id_from_event(&foreign).as_str(),
            "msg_0123456789abABCDEFGHIJKLMN"
        );
    }

    #[test]
    fn all_id_prefixes_match_expected_shapes() {
        assert!(PermissionRequestId::new().as_str().starts_with("per_"));
        assert!(SavedPermissionId::new().as_str().starts_with("psv_"));
        assert!(ProjectId::new().as_str().starts_with("prj_"));
        assert!(ObservationId::new().as_str().starts_with("obs_"));
        assert!(GoalId::new().as_str().starts_with("gol_"));
        assert!(MemoryId::new().as_str().starts_with("mem_"));
        assert!(LaneId::new().as_str().starts_with("lan_"));
        assert!(MissionId::new().as_str().starts_with("mis_"));
        assert!(WaitId::new().as_str().starts_with("wait_"));
        assert!(CheckpointId::new().as_str().starts_with("chk_"));
        assert!(VerificationId::new().as_str().starts_with("ver_"));
        assert!(PlanNodeId::new().as_str().starts_with("pln_"));
        assert!(AutomationId::new().as_str().starts_with("aut_"));
    }

    #[test]
    fn mission_runtime_ids_keep_the_shared_body_shape() {
        for id in [
            MissionId::new().as_str().to_owned(),
            WaitId::new().as_str().to_owned(),
            CheckpointId::new().as_str().to_owned(),
            VerificationId::new().as_str().to_owned(),
            PlanNodeId::new().as_str().to_owned(),
        ] {
            let (prefix, body) = id.split_once('_').expect("prefixed id");
            assert!(!prefix.is_empty());
            assert_eq!(body.len(), 26, "{id} must keep the 26-char body");
            assert!(
                body.chars()
                    .all(|character| character.is_ascii_alphanumeric()),
                "{id} body must be alphanumeric"
            );
        }
        assert_ne!(MissionId::new(), MissionId::new());
        assert_eq!(
            serde_json::to_value(WaitId::from_wire("wait_abc")).unwrap(),
            serde_json::json!("wait_abc")
        );
    }
}
