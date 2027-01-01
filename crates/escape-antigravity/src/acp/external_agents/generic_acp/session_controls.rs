
impl GenericAcpDriver {
    async fn set_session_mode_inner(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary> {
        let mut sessions = self.shared.sessions.write().await;
        let Some(entry) = sessions.get_mut(session_id) else {
            return Err(AcpError::InvalidParams(format!(
                "unknown ACP session '{session_id}'"
            )));
        };
        mode_id.clone_into(&mut entry.mode_id);
        Ok(entry.summary(session_id))
    }

    async fn reply_permission_inner(&self, request_id: &str, option_id: Option<&str>) -> Result<()> {
        reply_permission_shared(&self.shared, request_id, option_id).await
    }

    async fn reply_question_inner(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        reply_question_shared(&self.shared, request_id, answers).await
    }

    async fn shutdown_inner(&self) {
        self.shared.clear_all_pending().await;
        self.pump.stop().await;
        let live = self.live.lock().await.take();
        if let Some(live) = live {
            match Arc::try_unwrap(live.client) {
                Ok(client) => client.shutdown().await,
                Err(shared) => shared.close().await,
            }
        }
        self.shared.sessions.write().await.clear();
        self.shared.clear_suppressed();
        self.verified_ready.store(false, Ordering::Release);
    }
    async fn close_session_inner(&self, session_id: &str) -> Result<()> {
        self.shared.clear_pending_for_session(session_id).await;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client));
        if let Some(client) = client
            && client.capabilities().can_close()
        {
            let _ = client
                .close_session(session_id, DEFAULT_REQUEST_TIMEOUT)
                .await;
        }
        self.shared.sessions.write().await.remove(session_id);
        Ok(())
    }

    async fn set_session_config_inner(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        let resp = client
            .set_config_option(session_id, config_id, value, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        let new_opts = resp
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut sessions = self.shared.sessions.write().await;
        let entry = sessions.get_mut(session_id).ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown ACP session '{session_id}'"))
        })?;
        if !new_opts.is_empty() {
            entry.config_options = new_opts;
        }
        Ok(entry.summary(session_id))
    }


}
