use std::time::Duration;

use axum::http::{Method, StatusCode};
use escape_server::router;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::error::Error as WsError;

use crate::support::{call, create_pty, harness, mint};

const WAIT: Duration = Duration::from_secs(5);

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_frame(socket: &mut Socket) -> Message {
    timeout(WAIT, socket.next())
        .await
        .expect("frame within five seconds")
        .expect("socket open")
        .expect("valid frame")
}

/// Read backlog frames until the `0x00` control frame; returns the backlog
/// text and the cursor it reported.
async fn control_frame(socket: &mut Socket) -> (String, u64) {
    let mut output = Vec::new();
    loop {
        match next_frame(socket).await {
            Message::Binary(bytes) if bytes.first() == Some(&0) => {
                let meta: Value = serde_json::from_slice(&bytes[1..]).unwrap();
                let cursor = meta["cursor"].as_u64().expect("cursor");
                return (String::from_utf8_lossy(&output).into_owned(), cursor);
            }
            Message::Binary(bytes) => output.extend_from_slice(&bytes),
            Message::Text(text) => output.extend_from_slice(text.as_str().as_bytes()),
            Message::Close(frame) => panic!("closed before control frame: {frame:?}"),
            _ => {}
        }
    }
}

async fn output_until(socket: &mut Socket, mut seen: String, needle: &str) -> String {
    while !seen.contains(needle) && seen.len() <= 1 << 20 {
        match next_frame(socket).await {
            Message::Binary(bytes) => {
                if bytes.first() != Some(&0) {
                    seen.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
            Message::Text(text) => seen.push_str(text.as_str()),
            Message::Close(_) => break,
            _ => {}
        }
    }
    seen
}

async fn read_close(socket: &mut Socket) -> Option<u16> {
    loop {
        match timeout(WAIT, socket.next()).await.expect("close frame") {
            Some(Ok(Message::Close(frame))) => return frame.map(|frame| u16::from(frame.code)),
            Some(Ok(_)) => {}
            Some(Err(error)) => panic!("socket error before close: {error}"),
            None => return None,
        }
    }
}

#[tokio::test]
async fn websocket_attach_streams_and_closes_after_delete() {
    let harness = harness().await;
    let Some((id, _)) = create_pty(&harness).await else {
        return;
    };
    let Some((other, _)) = create_pty(&harness).await else {
        return;
    };
    let token = mint(&harness, &id).await;

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(harness.state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("ws://{addr}/api/pty/{id}/connect?ticket={token}");
    let (mut socket, response) = tokio_tungstenite::connect_async(&url).await.unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);

    let (backlog, cursor) = control_frame(&mut socket).await;
    assert!(!backlog.contains("hello"));

    // The same ticket cannot open a second socket.
    match tokio_tungstenite::connect_async(&url).await {
        Err(WsError::Http(response)) => assert_eq!(response.status(), StatusCode::FORBIDDEN),
        other => panic!("reused ticket was accepted: {other:?}"),
    }

    // A ticket minted for one terminal is rejected by another.
    let scoped = mint(&harness, &id).await;
    let wrong = format!("ws://{addr}/api/pty/{other}/connect?ticket={scoped}");
    match tokio_tungstenite::connect_async(&wrong).await {
        Err(WsError::Http(response)) => assert_eq!(response.status(), StatusCode::FORBIDDEN),
        other => panic!("ticket for another pty was accepted: {other:?}"),
    }

    socket
        .send(Message::Text("echo hello\r\n".into()))
        .await
        .unwrap();
    let seen = output_until(&mut socket, backlog, "hello").await;
    assert!(
        seen.contains("hello"),
        "output did not contain hello:\n{seen}"
    );

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(read_close(&mut socket).await, Some(4404), "cursor {cursor}");
}
