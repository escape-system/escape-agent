//! Hermetic fake `codex app-server` shell script harness for Unix tests.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::super::CodexAppServerDriver;
use crate::acp::manager::AcpManagerEvent;

pub(super) struct FakeCodex {
    _dir: tempfile::TempDir,
    pub(super) bin: PathBuf,
    rpc_log: PathBuf,
    pid_log: PathBuf,
}

impl FakeCodex {
    pub(super) fn new(unauth: bool) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("codex");
        let rpc_log = dir.path().join("rpc.jsonl");
        let pid_log = dir.path().join("pids.log");
        let unauth_flag = if unauth { "1" } else { "0" };
        let script = format!(
            r#"#!/bin/sh
set -u
RPC_LOG='{rpc_log}'
PID_LOG='{pid_log}'
UNAUTH='{unauth_flag}'
printf '%s\n' "$$" >> "$PID_LOG"
thread_seq=0
turn_seq=0
pending_thread=''
pending_exit=0
extract_id() {{
  printf '%s\n' "$1" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p' | head -n 1
}}
extract_str() {{
  printf '%s\n' "$1" | sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p" | head -n 1
}}
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$RPC_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      id=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"userAgent":"fake-codex"}}}}\n' "$id"
      ;;
    *'"method":"initialized"'*)
      ;;
    *'"method":"account/read"'*)
      id=$(extract_id "$line")
      if [ "$UNAUTH" = "1" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":null,"requiresOpenaiAuth":true}}}}\n' "$id"
      else
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"account":{{"type":"chatgpt"}},"requiresOpenaiAuth":false}}}}\n' "$id"
      fi
      ;;
    *'"method":"model/list"'*)
      id=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"data":[{{"id":"gpt-5-codex","model":"gpt-5-codex","displayName":"GPT-5 Codex","defaultReasoningEffort":"medium","supportedReasoningEfforts":[{{"reasoningEffort":"low","description":"Fast"}},{{"reasoningEffort":"high","description":"Deep"}}]}}]}}}}\n' "$id"
      ;;
    *'"method":"thread/start"'*)
      id=$(extract_id "$line")
      thread_seq=$((thread_seq + 1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"thread":{{"id":"thr_%s"}}}}}}\n' "$id" "$thread_seq"
      ;;
    *'"method":"turn/start"'*)
      id=$(extract_id "$line")
      tid=$(extract_str "$line" threadId)
      text=$(extract_str "$line" text)
      turn_seq=$((turn_seq + 1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"turn":{{"id":"turn_%s","status":"inProgress"}}}}}}\n' "$id" "$turn_seq"
      case "$text" in
        fail)
          printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"%s","turn":{{"id":"turn_%s","status":"failed","error":{{"message":"quota exceeded on backend","codexErrorInfo":"usageLimitExceeded"}}}}}}}}\n' "$tid" "$turn_seq"
          ;;
        approve|approve_exit)
          pending_thread="$tid"
          [ "$text" = "approve_exit" ] && pending_exit=1 || pending_exit=0
          printf '{{"jsonrpc":"2.0","id":900%s,"method":"item/commandExecution/requestApproval","params":{{"threadId":"%s","itemId":"cmd_%s","command":"echo hi"}}}}\n' "$turn_seq" "$tid" "$turn_seq"
          ;;
        stall)
          ;;
        *)
          printf '{{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{{"threadId":"%s","delta":"ok"}}}}\n' "$tid"
          printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"%s","turn":{{"id":"turn_%s","status":"completed"}}}}}}\n' "$tid" "$turn_seq"
          ;;
      esac
      ;;
    *'"method":"turn/interrupt"'*)
      id=$(extract_id "$line")
      tid=$(extract_str "$line" threadId)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"%s","turn":{{"id":"turn_%s","status":"interrupted"}}}}}}\n' "$tid" "$turn_seq"
      ;;
    *'"decision":'*)
      if [ -n "$pending_thread" ]; then
        printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"%s","turn":{{"id":"turn_%s","status":"completed"}}}}}}\n' "$pending_thread" "$turn_seq"
        pending_thread=''
        if [ "$pending_exit" = "1" ]; then
          exit 0
        fi
      fi
      ;;
  esac
done
"#,
            rpc_log = rpc_log.display(),
            pid_log = pid_log.display(),
        );
        std::fs::write(&bin, script).expect("write fake codex");
        let mut perms = std::fs::metadata(&bin).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod");
        Self {
            _dir: dir,
            bin,
            rpc_log,
            pid_log,
        }
    }

    pub(super) fn rpc_frames(&self) -> Vec<Value> {
        let Ok(text) = std::fs::read_to_string(&self.rpc_log) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect()
    }

    pub(super) fn pids(&self) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(&self.pid_log) else {
            return Vec::new();
        };
        text.lines().map(str::to_owned).collect()
    }
}

pub(super) fn frames_by_method(fake: &FakeCodex, method: &str) -> Vec<Value> {
    fake.rpc_frames()
        .into_iter()
        .filter(|f| f.get("method").and_then(Value::as_str) == Some(method))
        .collect()
}

pub(super) async fn wait_for_permission(
    events: &mut tokio::sync::broadcast::Receiver<AcpManagerEvent>,
) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(AcpManagerEvent::PermissionRequested { request }) = events.recv().await {
                return request.request_id;
            }
        }
    })
    .await
    .expect("permission event")
}

pub(super) async fn wait_for_disconnect(driver: &CodexAppServerDriver) {
    for _ in 0..100 {
        if !driver.is_live_connected().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("codex app-server reader did not disconnect");
}

pub(super) fn fake_driver(fake: &FakeCodex) -> Arc<CodexAppServerDriver> {
    Arc::new(CodexAppServerDriver::new(Some(fake.bin.clone())))
}
