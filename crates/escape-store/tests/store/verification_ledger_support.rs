use escape_store::{NewEvent, Store};
use serde_json::Value;

pub(super) async fn append_event(
    store: &Store,
    id: &str,
    aggregate: &str,
    kind: &str,
    data: Value,
    created: i64,
) -> i64 {
    store
        .append_event(NewEvent {
            id: id.to_owned(),
            aggregate_id: aggregate.to_owned(),
            kind: kind.to_owned(),
            data,
            durable: true,
            version: 1,
            created,
        })
        .await
        .expect("append event")
}
