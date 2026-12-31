use std::path::Path;

pub(crate) const FAKE_CHAT_ACP_PYTHON: &str = r#"#!/usr/bin/env python3
import json, sys, os

args = sys.argv[1:]
if "--version" in args:
    print("1.5.27")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({"status": "SUCCESS", "command": {"name": "usage", "data": {"groups": []}}}))
    sys.exit(0)

argv_log = os.environ.get("FAKE_ACP_ARGV_LOG")
if argv_log:
    with open(argv_log, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({"event": "argv", "argv": args}) + "\n")

selected_model = "gemini-2.5-pro"
session_seq = 0

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def default_options():
    return [
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": selected_model,
            "options": [
                {"value": "gemini-4-hydrogen-high", "name": "Gemini 4 Hydrogen (High)"},
                {"value": "gemini-4-hydrogen-xhigh", "name": "Gemini 4 Hydrogen (XHigh)"},
                {"value": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}
            ]
        },
        {
            "id": "thought_level",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": "medium",
            "options": [{"value": "low"}, {"value": "high"}, {"value": "xhigh"}]
        }
    ]

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method", "")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize" and mid is not None:
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.27"},
                "authMethods": [{"id": "oauth-personal", "name": "Google account"}]
            }
        })
    elif method == "session/new" and mid is not None:
        session_seq += 1
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": f"sess_chat_{session_seq}", "configOptions": default_options()}
        })
    elif method == "session/set_config_option" and mid is not None:
        if params.get("configId") == "model" and isinstance(params.get("value"), str):
            selected_model = params["value"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"configOptions": default_options()}})
    elif method in ("session/set_mode", "session/close") and mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "Thinking deeply... "}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc_read_1",
                    "name": "read",
                    "title": "Read Cargo.toml",
                    "status": "in_progress",
                    "rawInput": {"filePath": "Cargo.toml"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc_read_1",
                    "status": "completed",
                    "rawOutput": {"text": "workspace ok"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"Hydrogen reply ({selected_model})"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "usage_update", "used": 420, "size": 1048576}
            }
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "not found"}})
"#;

#[allow(clippy::too_many_lines)]
pub(crate) fn complex_script(log_path: &Path) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, sys, os

args = sys.argv[1:]
if "--version" in args:
    print("1.5.27")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({{"status": "SUCCESS", "command": {{"name": "usage", "data": {{"groups": []}}}}}}))
    sys.exit(0)

LOG_PATH = {log_path:?}
session_counter = 0

def log_event(obj):
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

log_event({{"event": "argv", "argv": args}})

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_response():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            continue
        return json.loads(line)

def next_options():
    return [{{
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": "gemini-4-hydrogen-xhigh",
        "options": [
            {{"value": "gemini-4-hydrogen-xhigh", "name": "Gemini 4 Hydrogen (XHigh)"}}
        ]
    }}]

while True:
    raw = sys.stdin.readline()
    if not raw:
        break
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method", "")
    mid = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize" and mid is not None:
        send({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "_meta": {{"antigravity": {{"systemPrompt": {{"append": True}}}}}}
                }},
                "agentInfo": {{"name": "Antigravity ACP Server", "version": "1.5.27"}},
                "authMethods": [{{"id": "oauth-personal", "name": "Google account"}}]
            }}
        }})
    elif method == "session/new" and mid is not None:
        session_counter += 1
        sid = f"sess_complex_{{session_counter}}"
        log_event({{"event": "session/new", "sid": sid, "params": params}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": sid, "configOptions": next_options()}}}})
    elif method in ("session/set_config_option", "session/set_mode", "session/close") and mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"configOptions": next_options()}} if method == "session/set_config_option" else {{}}}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        prompt_text = ""
        for blk in params.get("prompt") or []:
            if blk.get("type") == "text":
                prompt_text += blk.get("text", "")
        log_event({{"event": "session/prompt", "sid": sid, "prompt": prompt_text}})

        if sid == "sess_complex_2":
            # 1) Try native fs/read_text_file -> must be rejected by Complex Mode root policy!
            send({{
                "jsonrpc": "2.0",
                "id": 9001,
                "method": "fs/read_text_file",
                "params": {{"path": "Cargo.toml"}}
            }})
            fs_resp = read_response()
            log_event({{"event": "fs_read_resp", "resp": fs_resp}})

            # 2) Try native run_command permission -> must be rejected even with auto-allow!
            send({{
                "jsonrpc": "2.0",
                "id": 9002,
                "method": "session/request_permission",
                "params": {{
                    "sessionId": sid,
                    "toolCall": {{
                        "toolCallId": "tc_native_cmd",
                        "title": "Run shell command",
                        "kind": "execute",
                        "rawInput": {{"CommandLine": "git status"}}
                    }},
                    "options": [
                        {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}}
                    ]
                }}
            }})
            cmd_perm = read_response()
            log_event({{"event": "cmd_perm_resp", "resp": cmd_perm}})

            # 3) Request permission for escape-agent-orchestrator MCP subagent -> must be allowed!
            send({{
                "jsonrpc": "2.0",
                "id": 9003,
                "method": "session/request_permission",
                "params": {{
                    "sessionId": sid,
                    "toolCall": {{
                        "toolCallId": "tc_subagent_mcp",
                        "title": "Call subagent",
                        "kind": "other",
                        "rawInput": {{
                            "ServerName": "escape-agent-orchestrator",
                            "ToolName": "subagent",
                            "Arguments": {{"agent": "organizer", "description": "Investigate ticks", "prompt": "Audit"}}
                        }}
                    }},
                    "options": [
                        {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}}
                    ]
                }}
            }})
            mcp_perm = read_response()
            log_event({{"event": "mcp_perm_resp", "resp": mcp_perm}})

            # Emit unwrapped proxied MCP subagent tool_call
            send({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc_subagent_mcp",
                        "name": "Run subagent",
                        "title": "Run subagent",
                        "status": "completed",
                        "rawInput": {{
                            "ServerName": "escape-agent-orchestrator",
                            "ToolName": "subagent",
                            "Arguments": {{"agent": "organizer", "description": "Investigate ticks", "prompt": "Audit"}}
                        }},
                        "rawOutput": {{"text": "organizer spawned"}}
                    }}
                }}
            }})

        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": f"Done {{sid}}"}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
    elif mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32601, "message": "not found"}}}})
"#,
        log_path = log_path.display()
    )
}

pub(crate) fn fallback_script(log_path: &Path) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, sys, os

args = sys.argv[1:]
if "--version" in args:
    print("1.5.27")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({{"status": "SUCCESS", "command": {{"name": "usage", "data": {{"groups": []}}}}}}))
    sys.exit(0)

LOG_PATH = {log_path:?}

def log_event(obj):
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

log_event({{"event": "argv", "argv": args}})

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method", "")
    mid = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize" and mid is not None:
        # Deliberately omit _meta.antigravity.systemPrompt.append to test fallback
        send({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{"loadSession": True}},
                "agentInfo": {{"name": "Antigravity ACP Server", "version": "1.5.27"}},
                "authMethods": [{{"id": "oauth-personal", "name": "Google account"}}]
            }}
        }})
    elif method == "session/new" and mid is not None:
        log_event({{"event": "session/new", "params": params}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": "sess_fb_1", "configOptions": []}}}})
    elif method in ("session/set_config_option", "session/set_mode", "session/close", "session/set_model") and mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        prompt_text = ""
        for blk in params.get("prompt") or []:
            if blk.get("type") == "text":
                prompt_text += blk.get("text", "")
        log_event({{"event": "session/prompt", "sid": sid, "prompt": prompt_text}})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": "Fallback ok"}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
    elif mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32601, "message": "not found"}}}})
"#,
        log_path = log_path.display()
    )
}
