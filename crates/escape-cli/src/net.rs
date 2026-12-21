//! Listener binding with an incrementing-port fallback and a bounded
//! `AddrInUse` retry that covers the self-restart hand-over race.

use std::io;
use std::time::Duration;

use tokio::net::TcpListener;

/// Attempts to re-bind the requested port before falling back to the next free
/// port. During a restart the previous server process may hold the listener
/// briefly after shutdown begins; 20 × 50 ms gives it a one-second window.
pub(crate) const BIND_RETRY_ATTEMPTS: u32 = 20;
/// Extended exact-port retry budget used during planned self-restart / update
/// hand-overs (300 × 50 ms = 15 s) so clients never drift to `port + 1`.
pub(crate) const EXACT_BIND_RETRY_ATTEMPTS: u32 = 300;
/// Delay between `AddrInUse` retries of the requested port.
pub(crate) const BIND_RETRY_DELAY: Duration = Duration::from_millis(50);

pub(crate) async fn bind_with_fallback(hostname: &str, port: u16) -> io::Result<TcpListener> {
    bind_with_fallback_tuned(hostname, port, BIND_RETRY_ATTEMPTS, BIND_RETRY_DELAY).await
}

/// Bind the exact requested port (retrying up to `EXACT_BIND_RETRY_ATTEMPTS`),
/// returning `AddrInUse` instead of silently drifting to `port + 1`.
pub(crate) async fn bind_exact_with_retry(hostname: &str, port: u16) -> io::Result<TcpListener> {
    bind_exact_tuned(hostname, port, EXACT_BIND_RETRY_ATTEMPTS, BIND_RETRY_DELAY).await
}

pub(crate) async fn bind_exact_tuned(
    hostname: &str,
    port: u16,
    retries: u32,
    retry_delay: Duration,
) -> io::Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind((hostname, 0)).await;
    }
    let mut attempt = 0;
    loop {
        match TcpListener::bind((hostname, port)).await {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse && attempt < retries => {
                attempt += 1;
                tokio::time::sleep(retry_delay).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// [`bind_with_fallback`] with explicit retry bounds (tests use a short delay).
pub(crate) async fn bind_with_fallback_tuned(
    hostname: &str,
    port: u16,
    retries: u32,
    retry_delay: Duration,
) -> io::Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind((hostname, 0)).await;
    }
    let mut attempt = 0;
    loop {
        match TcpListener::bind((hostname, port)).await {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                if attempt < retries {
                    attempt += 1;
                    tokio::time::sleep(retry_delay).await;
                    continue;
                }
                return bind_next_free(hostname, port).await;
            }
            Err(error) => return Err(error),
        }
    }
}

async fn bind_next_free(hostname: &str, port: u16) -> io::Result<TcpListener> {
    let mut last_error = None;
    for candidate in port.saturating_add(1)..=u16::MAX {
        match TcpListener::bind((hostname, candidate)).await {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => last_error = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("no free port available at or above {port}"),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_skips_an_occupied_port_after_retries() {
        let occupied = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("occupy port");
        let port = occupied.local_addr().expect("addr").port();
        let listener = bind_with_fallback_tuned("127.0.0.1", port, 1, Duration::from_millis(1))
            .await
            .expect("fallback bind");
        assert_ne!(listener.local_addr().expect("addr").port(), port);
    }

    #[tokio::test]
    async fn bind_retries_the_requested_port_until_the_old_listener_releases_it() {
        let occupied = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("occupy port");
        let port = occupied.local_addr().expect("addr").port();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(occupied);
        });
        let listener = bind_with_fallback_tuned("127.0.0.1", port, 100, Duration::from_millis(5))
            .await
            .expect("retry bind");
        assert_eq!(
            listener.local_addr().expect("addr").port(),
            port,
            "restart hand-over must reclaim the requested port once it is released"
        );
        release.await.expect("release task");
    }

    #[tokio::test]
    async fn zero_port_requests_an_ephemeral_listener() {
        let listener = bind_with_fallback_tuned("127.0.0.1", 0, 0, Duration::from_millis(1))
            .await
            .expect("ephemeral bind");
        assert_ne!(listener.local_addr().expect("addr").port(), 0);
    }
}
