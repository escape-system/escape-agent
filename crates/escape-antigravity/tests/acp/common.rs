use std::time::Duration;

use escape_antigravity::acp::discovery::{AntigravityRuntime, RuntimeSource, RuntimeVersion};
use escape_antigravity::acp::process::RuntimeProcess;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn fake_runtime() -> AntigravityRuntime {
    // The fake agent is built as a test-only binary of this crate.
    let program = std::path::PathBuf::from(env!("CARGO_BIN_EXE_fake_acp_agent"));
    AntigravityRuntime {
        program,
        source: RuntimeSource::Configured,
        version: RuntimeVersion::new(1, 5, 22),
    }
}

pub(crate) fn spawn() -> RuntimeProcess {
    let cwd = std::env::current_dir().expect("cwd");
    // The fake binary ignores the `acp` argument the runtime appends.
    RuntimeProcess::spawn(&fake_runtime(), &cwd, &[]).expect("spawn")
}

pub(crate) fn drain_agent_chunks_without_replay(
    rx: &mut tokio::sync::broadcast::Receiver<escape_antigravity::acp::AcpManagerEvent>,
) -> String {
    use escape_antigravity::acp::AcpManagerEvent;
    use tokio::sync::broadcast::error::TryRecvError;

    let mut chunks = String::new();
    loop {
        match rx.try_recv() {
            Ok(AcpManagerEvent::SessionUpdate { update, .. }) => {
                assert_ne!(
                    update.get("sessionUpdate").and_then(|v| v.as_str()),
                    Some("user_message_chunk"),
                    "replayed chunk leaked into live updates: {update:?}"
                );
                if update.get("sessionUpdate").and_then(|v| v.as_str())
                    == Some("agent_message_chunk")
                    && let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str())
                {
                    chunks.push_str(text);
                }
            }
            Ok(_) | Err(TryRecvError::Lagged(_)) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
        }
    }
    chunks
}
