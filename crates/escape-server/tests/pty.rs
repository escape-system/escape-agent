//! `/api/pty` HTTP and WebSocket scenario tests.
//!
//! Terminal tests spawn a real `cmd.exe`/`sh`; when the platform cannot create
//! a PTY the test reports a skip instead of pretending to pass. All tests share
//! one lock because Windows `ConPTY` sessions contend for console resources.

#[path = "pty/http.rs"]
mod http;
#[path = "pty/scope.rs"]
mod scope;
#[path = "pty/support.rs"]
mod support;
#[path = "pty/websocket.rs"]
mod websocket;
