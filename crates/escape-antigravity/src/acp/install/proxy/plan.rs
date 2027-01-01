use std::net::IpAddr;

use url::Url;

/// Raw `WinINET` proxy registry values (`ProxyEnable`, `ProxyServer`, `ProxyOverride`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct WinInetProxyValues {
    pub enabled: bool,
    pub server: Option<String>,
    pub override_list: Option<String>,
}

/// Raw proxy-related environment variables.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct EnvProxyValues {
    pub http: Option<String>,
    pub https: Option<String>,
    pub all: Option<String>,
    pub no_proxy: Option<String>,
}

/// Parsed `WinINET` `ProxyServer` value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ParsedWinInetProxy {
    pub http: Option<String>,
    pub https: Option<String>,
    pub socks: Option<String>,
}

/// One `NO_PROXY` / `WinINET` `ProxyOverride` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoProxyRule {
    /// `*` — bypass every host.
    MatchAll,
    /// `<local>` — bypass single-label hosts (no dot) that are not IP literals.
    LocalOnly,
    /// Host suffix (`example.com`, `.example.com`, `*.example.com`).
    Domain(String),
    /// Exact IP address.
    Ip(IpAddr),
    /// IP network in CIDR notation.
    Cidr { network: IpAddr, prefix: u8 },
}

/// Resolved proxy endpoints and bypass rules for the installer HTTP client.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ProxyPlan {
    http: Option<Url>,
    https: Option<Url>,
    rules: Vec<NoProxyRule>,
    warnings: Vec<String>,
}

impl ProxyPlan {
    /// Resolves the current process environment and (on Windows) `WinINET` registry.
    pub(crate) fn from_system() -> Self {
        let env = read_env_proxy_values();
        let wininet = read_system_proxy_values();
        Self::from_values(&env, wininet.as_ref())
    }

    /// Pure constructor merging environment and `WinINET` values.
    pub(crate) fn from_values(env: &EnvProxyValues, wininet: Option<&WinInetProxyValues>) -> Self {
        let mut warnings = Vec::new();
        let mut rules = Vec::new();
        if let Some(no_proxy) = env.no_proxy.as_deref() {
            rules.extend(parse_no_proxy_rules(no_proxy));
        }
        let wininet = wininet.filter(|values| values.enabled);
        let parsed_wininet = wininet
            .map(|values| parse_wininet_proxy_server(values.server.as_deref().unwrap_or("")))
            .unwrap_or_default();
        if let Some(values) = wininet {
            if let Some(override_list) = values.override_list.as_deref() {
                rules.extend(parse_no_proxy_rules(override_list));
            }
            if let Some(socks) = parsed_wininet.socks.as_deref() {
                warnings.push(format!(
                    "Windows system SOCKS proxy '{socks}' is ignored (the installer supports \
                     http/https proxies only; set HTTPS_PROXY/HTTP_PROXY instead)"
                ));
            }
        }

        let env_http = parse_proxy_url("HTTP_PROXY", env.http.as_deref(), &mut warnings);
        let env_https = parse_proxy_url("HTTPS_PROXY", env.https.as_deref(), &mut warnings);
        let env_all = parse_proxy_url("ALL_PROXY", env.all.as_deref(), &mut warnings);
        let win_http = parse_proxy_url(
            "Windows ProxyServer(http)",
            parsed_wininet.http.as_deref(),
            &mut warnings,
        );
        let win_https = parse_proxy_url(
            "Windows ProxyServer(https)",
            parsed_wininet.https.as_deref(),
            &mut warnings,
        );

        let http = env_http.or_else(|| env_all.clone()).or(win_http);
        let https = env_https.or(env_all).or(win_https);
        Self {
            http,
            https,
            rules,
            warnings,
        }
    }

    /// Returns the proxy URL that should be used for `url`, or `None` for direct access.
    pub(crate) fn proxy_for_url(&self, url: &Url) -> Option<Url> {
        let host = url.host_str()?;
        if host_is_bypassed(host, &self.rules) {
            return None;
        }
        match url.scheme() {
            "https" => self.https.clone(),
            "http" => self.http.clone(),
            _ => None,
        }
    }

    /// Non-fatal configuration warnings surfaced by the installer at creation.
    pub(crate) fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

fn read_env_proxy_values() -> EnvProxyValues {
    fn non_empty(name: &str) -> Option<String> {
        std::env::var_os(name)
            .map(|value| value.to_string_lossy().into_owned())
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
    fn no_proxy() -> Option<String> {
        let mut entries = Vec::new();
        for name in ["NO_PROXY", "no_proxy"] {
            if let Some(value) = non_empty(name) {
                entries.push(value);
            }
        }
        (!entries.is_empty()).then(|| entries.join(","))
    }
    EnvProxyValues {
        http: non_empty("HTTP_PROXY").or_else(|| non_empty("http_proxy")),
        https: non_empty("HTTPS_PROXY").or_else(|| non_empty("https_proxy")),
        all: non_empty("ALL_PROXY").or_else(|| non_empty("all_proxy")),
        no_proxy: no_proxy(),
    }
}

#[cfg(windows)]
fn read_system_proxy_values() -> Option<WinInetProxyValues> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    let enabled = key
        .get_value::<u32, _>("ProxyEnable")
        .is_ok_and(|value| value != 0);
    let server = key.get_value::<String, _>("ProxyServer").ok();
    let override_list = key.get_value::<String, _>("ProxyOverride").ok();
    Some(WinInetProxyValues {
        enabled,
        server,
        override_list,
    })
}

#[cfg(not(windows))]
fn read_system_proxy_values() -> Option<WinInetProxyValues> {
    None
}

/// Parses a `WinINET` `ProxyServer` string.
///
/// Accepts both the single `host:port` form (applies to HTTP and HTTPS) and the
/// per-scheme `http=host:port;https=host:port;socks=host:port` form.
pub(crate) fn parse_wininet_proxy_server(raw: &str) -> ParsedWinInetProxy {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedWinInetProxy::default();
    }
    if !trimmed.contains('=') {
        return ParsedWinInetProxy {
            http: Some(trimmed.to_owned()),
            https: Some(trimmed.to_owned()),
            socks: None,
        };
    }
    let mut parsed = ParsedWinInetProxy::default();
    for part in trimmed.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "http" => parsed.http = Some(value.to_owned()),
            "https" => parsed.https = Some(value.to_owned()),
            "socks" | "socks4" | "socks5" => parsed.socks = Some(value.to_owned()),
            _ => {}
        }
    }
    parsed
}

/// Parses a proxy override / `NO_PROXY` list (comma- or semicolon-separated).
pub(crate) fn parse_no_proxy_rules(raw: &str) -> Vec<NoProxyRule> {
    let mut rules = Vec::new();
    for part in raw.split([';', ',']) {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        let lower = entry.to_ascii_lowercase();
        if lower == "*" {
            rules.push(NoProxyRule::MatchAll);
            continue;
        }
        if lower == "<local>" {
            rules.push(NoProxyRule::LocalOnly);
            continue;
        }
        if lower == "<loopback>" {
            continue; // Loopback is always bypassed.
        }
        if let Some((addr, prefix)) = entry.split_once('/') {
            if let (Ok(network), Ok(prefix)) =
                (addr.trim().parse::<IpAddr>(), prefix.trim().parse::<u8>())
            {
                let max_prefix = if network.is_ipv4() { 32 } else { 128 };
                if prefix <= max_prefix {
                    rules.push(NoProxyRule::Cidr { network, prefix });
                }
            }
            continue;
        }
        if let Ok(ip) = entry.trim_matches(['[', ']']).parse::<IpAddr>() {
            rules.push(NoProxyRule::Ip(ip));
            continue;
        }
        // Strip an optional `:port` suffix (IPv6 literals were handled above).
        let host_part = if let Some((host, port)) = entry.rsplit_once(':') {
            if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) && !host.contains(':') {
                host
            } else {
                entry
            }
        } else {
            entry
        };
        let domain = host_part
            .trim()
            .trim_start_matches("*.")
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !domain.is_empty() {
            rules.push(NoProxyRule::Domain(domain));
        }
    }
    rules
}

/// True when `host` is a loopback host name or loopback IP literal (always direct).
pub(crate) fn host_is_loopback(host: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let lower = host.to_ascii_lowercase();
    if lower.ends_with(".localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// True when `host` matches any bypass rule or is a loopback host.
pub(crate) fn host_is_bypassed(host: &str, rules: &[NoProxyRule]) -> bool {
    if host_is_loopback(host) {
        return true;
    }
    let host = host.trim().trim_matches(['[', ']']);
    let lower = host.to_ascii_lowercase();
    rules.iter().any(|rule| match rule {
        NoProxyRule::MatchAll => true,
        NoProxyRule::LocalOnly => !lower.contains('.') && host.parse::<IpAddr>().is_err(),
        NoProxyRule::Domain(domain) => {
            lower == *domain
                || lower
                    .strip_suffix(domain.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }
        NoProxyRule::Ip(ip) => host.parse::<IpAddr>().is_ok_and(|parsed| parsed == *ip),
        NoProxyRule::Cidr { network, prefix } => host
            .parse::<IpAddr>()
            .is_ok_and(|parsed| ip_in_cidr(parsed, *network, *prefix)),
    })
}

fn ip_in_cidr(ip: IpAddr, network: IpAddr, prefix: u8) -> bool {
    match (ip, network) {
        (IpAddr::V4(ip), IpAddr::V4(network)) => {
            if prefix > 32 {
                return false;
            }
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(ip) & mask) == (u32::from(network) & mask)
        }
        (IpAddr::V6(ip), IpAddr::V6(network)) => {
            if prefix > 128 {
                return false;
            }
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(ip) & mask) == (u128::from(network) & mask)
        }
        _ => false,
    }
}

fn parse_proxy_url(label: &str, raw: Option<&str>, warnings: &mut Vec<String>) -> Option<Url> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let candidate = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    match Url::parse(&candidate) {
        Ok(url) => {
            if !matches!(url.scheme(), "http" | "https") {
                warnings.push(format!(
                    "{label} proxy '{raw}' uses unsupported scheme '{}' (only http/https proxies \
                     are supported); ignoring",
                    url.scheme()
                ));
                return None;
            }
            if url.host_str().is_none() {
                warnings.push(format!("{label} proxy '{raw}' is missing a host; ignoring"));
                return None;
            }
            Some(url)
        }
        Err(error) => {
            warnings.push(format!(
                "{label} proxy '{raw}' is invalid ({error}); ignoring"
            ));
            None
        }
    }
}
