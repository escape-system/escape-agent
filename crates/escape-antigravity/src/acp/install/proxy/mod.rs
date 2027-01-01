//! System and environment proxy discovery for the managed Antigravity installer.
//!
//! `reqwest`'s automatic system proxy detection only reads environment variables
//! on every platform and never reads the Windows `WinINET` registry. The installer
//! therefore builds an explicit [`ProxyPlan`] from:
//!
//! - environment variables `HTTP_PROXY`/`http_proxy`, `HTTPS_PROXY`/`https_proxy`,
//!   `ALL_PROXY`/`all_proxy`, and `NO_PROXY`/`no_proxy`;
//! - on Windows, `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`
//!   values `ProxyEnable` (DWORD), `ProxyServer` (`host:port` or
//!   `http=host:port;https=host:port;socks=...`), and `ProxyOverride` (semicolon
//!   list, including `<local>`);
//! - always-bypassed loopback hosts (`localhost`, `127.0.0.0/8`, `::1`).
//!
//! Environment variables override `WinINET` values per scheme. The pure parsing and
//! matching helpers are platform-agnostic and unit-tested on every host; only the
//! registry read itself is `cfg(windows)`.

include!("part_01.rs");
include!("part_02.rs");
