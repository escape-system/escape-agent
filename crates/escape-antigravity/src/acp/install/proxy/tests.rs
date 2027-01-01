
#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("url")
    }

    #[test]
    fn parses_wininet_proxy_server_forms() {
        let single = parse_wininet_proxy_server("proxy.corp.example:8080");
        assert_eq!(single.http.as_deref(), Some("proxy.corp.example:8080"));
        assert_eq!(single.https.as_deref(), Some("proxy.corp.example:8080"));
        assert_eq!(single.socks, None);

        let per_scheme = parse_wininet_proxy_server(
            "HTTP=10.0.0.1:3128; https=10.0.0.1:8443;socks=10.0.0.2:1080;gopher=ignored",
        );
        assert_eq!(per_scheme.http.as_deref(), Some("10.0.0.1:3128"));
        assert_eq!(per_scheme.https.as_deref(), Some("10.0.0.1:8443"));
        assert_eq!(per_scheme.socks.as_deref(), Some("10.0.0.2:1080"));

        assert_eq!(
            parse_wininet_proxy_server("   "),
            ParsedWinInetProxy::default()
        );
        assert_eq!(
            parse_wininet_proxy_server("http=;https=;unknown=value"),
            ParsedWinInetProxy::default()
        );
    }

    #[test]
    fn parses_and_matches_no_proxy_overrides() {
        let rules = parse_no_proxy_rules(
            "<local>;*.corp.example;.internal.test;exact.example.com;192.168.1.0/24;10.1.2.3;2001:db8::/32;*",
        );
        assert_eq!(
            rules,
            vec![
                NoProxyRule::LocalOnly,
                NoProxyRule::Domain("corp.example".to_owned()),
                NoProxyRule::Domain("internal.test".to_owned()),
                NoProxyRule::Domain("exact.example.com".to_owned()),
                NoProxyRule::Cidr {
                    network: "192.168.1.0".parse().expect("v4"),
                    prefix: 24,
                },
                NoProxyRule::Ip("10.1.2.3".parse().expect("ip")),
                NoProxyRule::Cidr {
                    network: "2001:db8::".parse().expect("v6"),
                    prefix: 32,
                },
                NoProxyRule::MatchAll,
            ]
        );

        let local_only = parse_no_proxy_rules("<local>");
        assert!(host_is_bypassed("intranet", &local_only));
        assert!(!host_is_bypassed("intranet.example.com", &local_only));
        // Loopback is always direct even without rules.
        assert!(host_is_bypassed("localhost", &[]));
        assert!(host_is_bypassed("127.0.0.1", &[]));
        assert!(host_is_bypassed("127.8.9.10", &[]));
        assert!(host_is_bypassed("::1", &[]));
        assert!(!host_is_bypassed("8.8.8.8", &[]));

        let domains = parse_no_proxy_rules("*.corp.example,example.com,.internal.test,foo:8080");
        assert!(host_is_bypassed("api.corp.example", &domains));
        assert!(host_is_bypassed("corp.example", &domains));
        assert!(host_is_bypassed("example.com", &domains));
        assert!(host_is_bypassed("www.example.com", &domains));
        assert!(!host_is_bypassed("notexample.com", &domains));
        assert!(!host_is_bypassed("example.com.evil.test", &domains));
        assert!(host_is_bypassed("internal.test", &domains));
        assert!(host_is_bypassed("svc.internal.test", &domains));
        assert!(host_is_bypassed("foo", &domains));

        let networks = parse_no_proxy_rules("192.168.1.0/24,10.0.0.0/8,2001:db8::/32,::1");
        assert!(host_is_bypassed("192.168.1.55", &networks));
        assert!(!host_is_bypassed("192.168.2.55", &networks));
        assert!(host_is_bypassed("10.255.0.1", &networks));
        assert!(host_is_bypassed("2001:db8:abcd::1", &networks));
        assert!(!host_is_bypassed("2001:db9::1", &networks));

        let all = parse_no_proxy_rules("*");
        assert!(host_is_bypassed("anything.example", &all));
    }

    #[test]
    fn merges_environment_and_wininet_proxy_settings() {
        let env = EnvProxyValues {
            http: Some("env-http:8080".to_owned()),
            https: None,
            all: Some("http://all-proxy:3128".to_owned()),
            no_proxy: Some("env-direct.example".to_owned()),
        };
        let wininet = WinInetProxyValues {
            enabled: true,
            server: Some("http=win-http:1111;https=win-https:2222".to_owned()),
            override_list: Some("<local>;win-direct.example".to_owned()),
        };
        let plan = ProxyPlan::from_values(&env, Some(&wininet));
        assert_eq!(
            plan.http.as_ref().map(Url::as_str),
            Some("http://env-http:8080/")
        );
        // ALL_PROXY from the environment beats the WinINET HTTPS proxy.
        assert_eq!(
            plan.https.as_ref().map(Url::as_str),
            Some("http://all-proxy:3128/")
        );
        assert!(plan.warnings().is_empty());
        assert_eq!(plan.proxy_for_url(&url("http://example.com/a")), plan.http);
        assert_eq!(
            plan.proxy_for_url(&url("https://example.com/a")),
            plan.https
        );
        // Bypass rules from both sources apply.
        assert_eq!(plan.proxy_for_url(&url("http://env-direct.example/")), None);
        assert_eq!(plan.proxy_for_url(&url("http://win-direct.example/")), None);
        assert_eq!(plan.proxy_for_url(&url("http://intranet/")), None);
        assert_eq!(plan.proxy_for_url(&url("http://127.0.0.1:8080/")), None);
        // Unsupported URL schemes are never proxied.
        assert_eq!(plan.proxy_for_url(&url("ftp://example.com/file")), None);

        // Disabled WinINET settings are ignored entirely.
        let disabled = WinInetProxyValues {
            enabled: false,
            server: Some("win-http:1111".to_owned()),
            override_list: Some("<local>".to_owned()),
        };
        let plan = ProxyPlan::from_values(&EnvProxyValues::default(), Some(&disabled));
        assert_eq!(plan.http, None);
        assert_eq!(plan.https, None);
        assert_eq!(plan.proxy_for_url(&url("http://example.com/")), None);

        // WinINET per-scheme values are used when env has no proxy.
        let plan = ProxyPlan::from_values(&EnvProxyValues::default(), Some(&wininet));
        assert_eq!(
            plan.http.as_ref().map(Url::as_str),
            Some("http://win-http:1111/")
        );
        assert_eq!(
            plan.https.as_ref().map(Url::as_str),
            Some("http://win-https:2222/")
        );
        assert_eq!(plan.proxy_for_url(&url("http://intranet/")), None);

        // A single WinINET host:port applies to both http and https.
        let single = WinInetProxyValues {
            enabled: true,
            server: Some("proxy:3128".to_owned()),
            override_list: None,
        };
        let plan = ProxyPlan::from_values(&EnvProxyValues::default(), Some(&single));
        assert_eq!(
            plan.http.as_ref().map(Url::as_str),
            Some("http://proxy:3128/")
        );
        assert_eq!(
            plan.https.as_ref().map(Url::as_str),
            Some("http://proxy:3128/")
        );
    }

    #[test]
    fn warns_on_socks_and_invalid_proxies() {
        let env = EnvProxyValues {
            http: Some("not a url".to_owned()),
            https: Some("socks5://127.0.0.1:1080".to_owned()),
            all: None,
            no_proxy: None,
        };
        let wininet = WinInetProxyValues {
            enabled: true,
            server: Some("socks=127.0.0.1:1080".to_owned()),
            override_list: None,
        };
        let plan = ProxyPlan::from_values(&env, Some(&wininet));
        assert_eq!(plan.http, None);
        assert_eq!(plan.https, None);
        assert!(
            plan.warnings().len() >= 3,
            "warnings: {:?}",
            plan.warnings()
        );
        assert!(plan.warnings().iter().any(|w| w.contains("SOCKS")));
        assert!(plan.warnings().iter().any(|w| w.contains("HTTP_PROXY")));
        assert!(plan.warnings().iter().any(|w| w.contains("HTTPS_PROXY")));
    }
}
