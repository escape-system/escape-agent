//! Location and project references.

use serde::{Deserialize, Serialize};

use crate::id::ProjectId;

/// Project identity as exposed on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRef {
    pub id: ProjectId,
    pub directory: String,
    pub canonical: String,
}

/// Full location reference used by `Location.response(...)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationRef {
    pub directory: String,
    pub project: ProjectRef,
}

/// Location as carried by events: directory only (upstream `PublicRef`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventLocation {
    pub directory: String,
}

/// `{ location, data }` envelope. The generated client does not unwrap it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationEnvelope<T> {
    pub location: LocationRef,
    pub data: T,
}

impl<T> LocationEnvelope<T> {
    #[must_use]
    pub fn new(location: LocationRef, data: T) -> Self {
        Self { location, data }
    }
}

/// `{ data }` envelope. The generated client unwraps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataEnvelope<T> {
    pub data: T,
}

impl<T> DataEnvelope<T> {
    #[must_use]
    pub fn new(data: T) -> Self {
        Self { data }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_and_data_envelopes_round_trip() {
        let project = ProjectRef {
            id: ProjectId::from_wire("prj_0123456789abABCDEFGHIJKLMN"),
            directory: "/work".to_owned(),
            canonical: "/work".to_owned(),
        };
        let loc_env = LocationEnvelope::new(
            LocationRef {
                directory: "/work".to_owned(),
                project,
            },
            42_u32,
        );
        let loc_val = serde_json::to_value(&loc_env).unwrap();
        assert_eq!(
            serde_json::from_value::<LocationEnvelope<u32>>(loc_val).unwrap(),
            loc_env
        );

        let data_env = DataEnvelope::new("ok".to_owned());
        let data_val = serde_json::to_value(&data_env).unwrap();
        assert_eq!(
            serde_json::from_value::<DataEnvelope<String>>(data_val).unwrap(),
            data_env
        );
    }
}
