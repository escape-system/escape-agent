use escape_observer::RepairOutcome;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::observer::repair::RepairCommand;
use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Drain repair commands and answer each one with the runtime's verdict.
    pub(crate) async fn observer_repair_loop(
        &self,
        mut receiver: UnboundedReceiver<RepairCommand>,
    ) {
        loop {
            let command = tokio::select! {
                biased;
                () = self.inner.shutdown.cancelled() => return,
                command = receiver.recv() => command,
            };
            let Some(mut command) = command else {
                return;
            };
            // Take the receipt before applying: the sender answers once, and a
            // panic in `apply` then still drops it rather than leaving the
            // caller waiting for the full ack timeout.
            let reply = command.take_reply();
            let result = self.apply_repair_command(&command).await;
            if let Some(reply) = reply {
                // Forward exactly what the runtime decided: a verdict, or the
                // reason it could not reach one. A dropped receiver means the
                // observer stopped waiting; the engine then reports the repair
                // as unconfirmed, never as applied.
                let answer = match &result {
                    Ok(outcome) => Ok(outcome.clone()),
                    Err(error) => Err(error.to_string()),
                };
                if reply.send(answer).is_err() {
                    tracing::debug!("observer repair receipt dropped: the caller stopped waiting");
                }
            }
            if let Err(error) = result {
                tracing::warn!(error = %error, "observer repair failed");
            }
        }
    }

    /// Apply one repair command and report what actually happened.
    ///
    /// `Ok(applied: true)` is reserved for commands the runtime performed.
    /// Every skip path returns `Ok(applied: false)` with the reason, so the
    /// observer can no longer audit a queued-but-unapplied repair as a success.
    /// `Err` means the runtime could not reach a decision at all (store
    /// failure, internal error); the worker forwards it as a failed receipt.
    async fn apply_repair_command(
        &self,
        command: &RepairCommand,
    ) -> Result<RepairOutcome, RuntimeError> {
        match command {
            RepairCommand::Interrupt { session_id, .. } => self.apply_interrupt(session_id).await,
            RepairCommand::CancelTool { tool_call_id, .. } => {
                self.apply_cancel_tool(tool_call_id).await
            }
            RepairCommand::RestartSubagent {
                session_id, note, ..
            } => self.apply_restart_subagent(session_id, note).await,
            RepairCommand::Notify {
                session_id, text, ..
            } => self.apply_notify(session_id, text).await,
            RepairCommand::Steer {
                session_id, text, ..
            } => self.apply_steer(session_id, text).await,
            RepairCommand::Requeue { target, note, .. } => self.apply_requeue(target, note).await,
            RepairCommand::Checkpoint { session_id, .. } => self.apply_checkpoint(session_id).await,
            RepairCommand::Compact { session_id, .. } => self.apply_compact(session_id).await,
            RepairCommand::SwitchModel {
                session_id, model, ..
            } => self.apply_switch_model(session_id, model).await,
            RepairCommand::Repost {
                session_id, text, ..
            } => self.apply_repost(session_id, text).await,
            RepairCommand::RequestBudgetExtension {
                session_id, steps, ..
            } => self.apply_budget_extension(session_id, *steps).await,
        }
    }
}
