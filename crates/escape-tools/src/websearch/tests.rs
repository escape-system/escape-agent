use std::time::Duration;

use reqwest::Client;

use super::search::{read_bounded_text, search_searxng};
use super::{
    DEFAULT_NUM_RESULTS, DEFAULT_TIMEOUT_SECONDS, MAX_NUM_RESULTS, MAX_SEARCH_BODY_BYTES,
    MAX_TIMEOUT_SECONDS, parse_ddg_html, parse_search_args, parse_searxng_json,
};

#[test]
fn parse_search_args_treats_zero_as_defaults_and_rejects_out_of_range() {
    let (query, count, timeout) = parse_search_args(&serde_json::json!({
        "query": "  rust async  ",
        "numResults": 0,
        "timeout": 0
    }))
    .expect("zero optional bounds fall back to defaults");
    assert_eq!(query, "rust async");
    assert_eq!(count, DEFAULT_NUM_RESULTS);
    assert_eq!(timeout, Duration::from_secs(DEFAULT_TIMEOUT_SECONDS));

    assert!(
        parse_search_args(&serde_json::json!({
            "query": "rust",
            "numResults": MAX_NUM_RESULTS + 1
        }))
        .is_err()
    );
    assert!(
        parse_search_args(&serde_json::json!({
            "query": "rust",
            "timeout": MAX_TIMEOUT_SECONDS + 1
        }))
        .is_err()
    );
    assert!(parse_search_args(&serde_json::json!({ "query": "   " })).is_err());
}

#[test]
fn parses_duckduckgo_html_and_unwraps_uddg_links() {
    let html = r#"
        <div class="results">
          <div class="result results_links results_links_deep web-result">
            <h2 class="result__title">
              <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&amp;rut=abc">Rust Programming Language</a>
            </h2>
            <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F">A language empowering everyone to build <b>reliable</b> and efficient software.</a>
          </div>
          <div class="result results_links results_links_deep web-result">
            <h2 class="result__title">
              <a rel="nofollow" class="result__a" href="https://tokio.rs">Tokio &amp; Async Rust</a>
            </h2>
            <div class="result__snippet">An event-driven, non-blocking I/O platform.</div>
          </div>
        </div>
        "#;
    let hits = parse_ddg_html(html, 5);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].title, "Rust Programming Language");
    assert_eq!(hits[0].url, "https://www.rust-lang.org/");
    assert_eq!(
        hits[0].snippet,
        "A language empowering everyone to build reliable and efficient software."
    );
    assert_eq!(hits[1].title, "Tokio & Async Rust");
    assert_eq!(hits[1].url, "https://tokio.rs");
    assert_eq!(
        hits[1].snippet,
        "An event-driven, non-blocking I/O platform."
    );
}

#[test]
fn parses_searxng_json_results() {
    let body = r#"{
            "query": "rust",
            "results": [
                {
                    "title": "Rust Docs",
                    "url": "https://doc.rust-lang.org",
                    "content": "Official <em>Rust</em> documentation."
                }
            ]
        }"#;
    let hits = parse_searxng_json(body, 5).expect("valid searxng json");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Rust Docs");
    assert_eq!(hits[0].url, "https://doc.rust-lang.org");
    assert_eq!(hits[0].snippet, "Official Rust documentation.");
}

#[tokio::test]
async fn search_searxng_rejects_cross_origin_redirect_and_read_bounded_caps_size() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        for idx in 0..2 {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                if idx == 0 {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: http://169.254.169.254/latest\r\nContent-Length: 0\r\n\r\n",
                        )
                        .await;
                } else {
                    let payload = vec![b'a'; MAX_SEARCH_BODY_BYTES + 4096];
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                }
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            }
        }
    });

    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("client");
    let err = search_searxng(
        &client,
        &format!("http://{addr}"),
        "rust",
        5,
        Duration::from_secs(2),
    )
    .await
    .expect_err("SSRF redirect target must fail");
    assert!(
        err.message.contains("blocked") || err.message.contains("redirected"),
        "{}",
        err.message
    );

    let resp = client
        .get(format!("http://{addr}/big"))
        .send()
        .await
        .expect("send");
    let text = read_bounded_text(resp, "test").await.expect("bounded");
    assert_eq!(MAX_SEARCH_BODY_BYTES, 1024 * 1024);
    assert_eq!(text.len(), MAX_SEARCH_BODY_BYTES);
    let _ = server.await;
}
