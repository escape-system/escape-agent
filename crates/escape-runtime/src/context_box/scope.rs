use escape_store::BoxQuery;
use escape_tools::ToolError;
use serde_json::Value;

use crate::runtime::Runtime;

use super::BOX_INDEX_QUERY_MAX;
use super::parse::store_error;

impl Runtime {
    /// Root session id for a tool call. Every box operation is scoped to the
    /// tree, so a subagent reads and writes the same boxes as its root.
    pub(crate) async fn box_root(&self, session: &str) -> Result<String, ToolError> {
        match self.inner.config.store.session_node(session).await {
            Ok(Some(node)) => Ok(node.root_id),
            Ok(None) => Ok(session.to_owned()),
            Err(error) => Err(store_error(&error)),
        }
    }

    /// Live `tree` and caller `session` boxes visible to `session_id`.
    pub(crate) async fn box_index_rows_for(
        &self,
        root_id: &str,
        session_id: &str,
    ) -> Result<Vec<Value>, ToolError> {
        self.inner
            .config
            .store
            .list_boxes(BoxQuery {
                root_id: root_id.to_owned(),
                session_id: Some(session_id.to_owned()),
                limit: BOX_INDEX_QUERY_MAX,
                ..BoxQuery::default()
            })
            .await
            .map(|page| page.items)
            .map_err(|error| store_error(&error))
    }

    /// Live cross-session `project` boxes belonging to `project_id`.
    pub(crate) async fn project_box_index_rows(
        &self,
        project_id: &str,
    ) -> Result<Vec<Value>, ToolError> {
        self.inner
            .config
            .store
            .list_boxes(BoxQuery {
                project_id: Some(project_id.to_owned()),
                scope: Some("project".to_owned()),
                limit: BOX_INDEX_QUERY_MAX,
                ..BoxQuery::default()
            })
            .await
            .map(|page| page.items)
            .map_err(|error| store_error(&error))
    }
}
