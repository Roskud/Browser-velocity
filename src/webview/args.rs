//! Chromium command-line arguments passed to WebView2 environments.
//!
//! WebView2 has no runtime API for proxy configuration or WebRTC IP policy;
//! both are browser arguments fixed when an environment (and its browser
//! process) is created. This module is the single place those arguments are
//! built, and [`check_args_are_safe`] guarantees that nothing here - today or
//! after a careless edit - weakens the engine's security.

use crate::settings::WebRtcPolicy;

/// How a network context reaches the internet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    /// Connect directly; ignore system proxy settings.
    Direct,
    /// Use the system (WinINET) proxy configuration.
    System,
    /// Send everything to the local Velocity gateway on this loopback port.
    Gateway { port: u16 },
    /// Evaluate this PAC script URL natively.
    PacUrl(String),
}

impl NetworkMode {
    /// Does traffic in this mode leave through a proxy chosen by Velocity?
    pub fn is_proxied(&self) -> bool {
        matches!(self, NetworkMode::Gateway { .. } | NetworkMode::PacUrl(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserArgsConfig {
    pub network: NetworkMode,
    pub webrtc: WebRtcPolicy,
    /// Mandatory-proxy mode: with `WebRtcPolicy::Auto`, also forbid WebRTC
    /// from sending UDP around the proxy.
    pub kill_switch: bool,
    pub hardware_acceleration: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    #[error("the PAC URL contains characters that cannot be passed safely")]
    UnsafePacUrl,
    #[error("refusing unsafe browser argument: {0}")]
    Forbidden(String),
}

/// Switches that must never reach the engine: each one disables a security
/// boundary (sandbox, same-origin policy, certificate validation, site
/// isolation) or opens a remote-control channel.
pub const FORBIDDEN_SWITCHES: &[&str] = &[
    "--no-sandbox",
    "--disable-sandbox",
    "--disable-gpu-sandbox",
    "--disable-seccomp-filter-sandbox",
    "--disable-setuid-sandbox",
    "--disable-web-security",
    "--disable-site-isolation-trials",
    "--disable-site-isolation-for-policy",
    "--ignore-certificate-errors",
    "--ignore-certificate-errors-spki-list",
    "--ignore-ssl-errors",
    "--ignore-urlfetcher-cert-requests",
    "--allow-running-insecure-content",
    "--allow-insecure-localhost",
    "--allow-file-access-from-files",
    "--disable-popup-blocking",
    "--remote-debugging-port",
    "--remote-debugging-pipe",
    "--remote-debugging-address",
    "--remote-allow-origins",
    "--user-data-dir",
    "--load-extension",
    "--disable-extensions-except",
    "--unsafely-treat-insecure-origin-as-secure",
    "--reduce-security-for-testing",
    "--enable-automation",
    "--host-resolver-rules",
    "--host-rules",
    "--ssl-key-log-file",
    "--single-process",
    "--in-process-gpu",
    "--renderer-cmd-prefix",
    "--utility-cmd-prefix",
    "--gpu-launcher",
    "--no-zygote",
];

/// Features that must not appear in `--disable-features`.
pub const FORBIDDEN_DISABLED_FEATURES: &[&str] = &[
    "IsolateOrigins",
    "site-per-process",
    "SitePerProcess",
    "msSmartScreenProtection",
    "NetworkServiceSandbox",
    "RendererAppContainer",
    "StrictOriginIsolation",
    "BlockInsecurePrivateNetworkRequests",
    "CertificateTransparencyEnforcement",
];

/// Chromium features turned off for every engine (see `build_browser_args`).
pub const ENGINE_SERVICES_OFF: &str = "MediaRouter,OptimizationHints,AutofillServerCommunication";

/// Verifies that a browser-argument string contains nothing forbidden.
pub fn check_args_are_safe(args: &str) -> Result<(), ArgsError> {
    for token in args.split_whitespace() {
        let name = token
            .split('=')
            .next()
            .unwrap_or(token)
            .to_ascii_lowercase();
        if FORBIDDEN_SWITCHES.contains(&name.as_str()) {
            return Err(ArgsError::Forbidden(name));
        }
        if name == "--disable-features" {
            let value = token.split_once('=').map(|(_, v)| v).unwrap_or("");
            for feature in value.trim_matches('"').split(',') {
                if FORBIDDEN_DISABLED_FEATURES
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(feature.trim()))
                {
                    return Err(ArgsError::Forbidden(format!(
                        "--disable-features={feature}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Every lookup the engine would make itself fails before it reaches the
/// network; only loopback names are left (the gateway's address, and pages
/// on this computer, which the engine reaches directly). Chromium's own
/// advice for a proxy that must not leak DNS. The switch is on the
/// forbidden list: this fixed rule is added by `build_browser_args` after
/// the check, so it cannot come in any other way.
const NO_ENGINE_LOOKUPS: &str = "--host-resolver-rules=\"MAP * ~NOTFOUND , EXCLUDE 127.0.0.1 , \
EXCLUDE localhost , EXCLUDE *.localhost , EXCLUDE ::1 , EXCLUDE [::1]\"";

/// A CEF process behind Velocity's fixed loopback gateway never needs to
/// resolve external web names itself. A guarded tab can be added after
/// startup, so the process must already have this rule when it starts.
#[cfg(all(windows, feature = "cef-engine"))]
pub(crate) fn guard_cef_gateway_dns(config: &BrowserArgsConfig, switches: &mut Vec<String>) {
    // Only block engine DNS lookups when the profile actually requires WebRTC
    // to stay off non-proxied UDP (`engine_lookups_blocked`). Direct browsing
    // or explicit `WebRtcPolicy::Default` behind the gateway needs STUN/TURN
    // name resolution for normal video calls.
    if engine_lookups_blocked(config)
        && !switches
            .iter()
            .any(|s| s.starts_with("--host-resolver-rules="))
    {
        switches.extend(split_browser_args(NO_ENGINE_LOOKUPS));
    }
}

/// Whether the engine is kept from looking up names itself. In the strict
/// mode - every request to the gateway, which has the proxy resolve names,
/// and WebRTC kept to the proxy - the engine has no name to look up, yet
/// WebRTC looked up the names of its STUN and TURN servers itself, by DNS,
/// around the proxy (the self-test's record of the engine showed it), and
/// went on to reach the TURN server through the proxy by name all the
/// same. Where the user has let WebRTC use UDP directly, its STUN servers
/// have to be found, so the rule is left out.
pub fn engine_lookups_blocked(config: &BrowserArgsConfig) -> bool {
    config.kill_switch
        && matches!(config.network, NetworkMode::Gateway { .. })
        && webrtc_is_guarded(config)
}

/// WebRTC IP handling policy value for the Chromium switch, if any.
fn webrtc_policy_value(config: &BrowserArgsConfig) -> Option<&'static str> {
    match config.webrtc {
        WebRtcPolicy::Default => None,
        WebRtcPolicy::PublicInterfaceOnly => Some("default_public_interface_only"),
        WebRtcPolicy::DisableNonProxiedUdp => Some("disable_non_proxied_udp"),
        WebRtcPolicy::Auto => {
            (config.kill_switch && config.network.is_proxied()).then_some("disable_non_proxied_udp")
        }
    }
}

/// Does an engine started with `config` keep WebRTC from sending UDP around
/// the proxy?
pub fn webrtc_is_guarded(config: &BrowserArgsConfig) -> bool {
    webrtc_policy_value(config) == Some("disable_non_proxied_udp")
}

/// Engine configuration of a profile's default context under `settings`,
/// given the network mode it is started with.
///
/// "Mandatory proxy" here follows the mode, not the network: the gateway is
/// also put in front of a profile that browses directly (so that a proxy can
/// be turned on later), and direct browsing must keep ordinary WebRTC.
pub fn default_context_config(
    settings: &crate::settings::Settings,
    network: NetworkMode,
) -> BrowserArgsConfig {
    BrowserArgsConfig {
        network,
        webrtc: settings.webrtc_policy,
        kill_switch: settings.effective_kill_switch() && settings.proxy_mode.is_proxied(),
        hardware_acceleration: settings.hardware_acceleration,
    }
}

/// The arguments as they may be written to the log: the address of a PAC
/// script can carry a user name, a password or a token, so only its host is
/// kept.
pub fn args_for_log(args: &str) -> String {
    args.split(' ')
        .map(|token| match token.strip_prefix("--proxy-pac-url=") {
            Some(url) => {
                let host = url::Url::parse(url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
                    .unwrap_or_default();
                format!("--proxy-pac-url=<script on {host}>")
            }
            None => token.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Builds the additional browser arguments for an environment.
pub fn build_browser_args(config: &BrowserArgsConfig) -> Result<String, ArgsError> {
    // Services of Chromium's that work in the background and reach out on
    // their own: Cast discovery (mDNS and SSDP on the local network, around
    // any proxy), Google's optimization hints, and form signatures sent to
    // Google's autofill servers. None of them is part of what Velocity offers.
    let mut args = vec![format!("--disable-features={ENGINE_SERVICES_OFF}")];

    match &config.network {
        NetworkMode::Direct => args.push("--no-proxy-server".into()),
        NetworkMode::System => {}
        NetworkMode::Gateway { port } => {
            // A fixed proxy: Chromium never falls back to a direct connection
            // for a `--proxy-server` configuration, so if the gateway refuses
            // a connection the request fails instead of leaking.
            args.push(format!("--proxy-server=http://127.0.0.1:{port}"));
            // QUIC (UDP) cannot be carried by the gateway; make sure it is
            // not attempted around it.
            args.push("--disable-quic".into());
        }
        NetworkMode::PacUrl(url) => {
            let safe = url.len() <= 2048
                && (url.starts_with("http://") || url.starts_with("https://"))
                && !url
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`'));
            if !safe {
                return Err(ArgsError::UnsafePacUrl);
            }
            args.push(format!("--proxy-pac-url={url}"));
        }
    }

    if let Some(policy) = webrtc_policy_value(config) {
        args.push(format!("--force-webrtc-ip-handling-policy={policy}"));
    }

    if !config.hardware_acceleration {
        args.push("--disable-gpu".into());
    }

    let mut joined = args.join(" ");
    check_args_are_safe(&joined)?;
    if engine_lookups_blocked(config) {
        joined.push(' ');
        joined.push_str(NO_ENGINE_LOOKUPS);
    }
    Ok(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(network: NetworkMode) -> BrowserArgsConfig {
        BrowserArgsConfig {
            network,
            webrtc: WebRtcPolicy::Auto,
            kill_switch: false,
            hardware_acceleration: true,
        }
    }

    #[test]
    fn direct_and_system() {
        assert_eq!(
            build_browser_args(&config(NetworkMode::Direct)).unwrap(),
            "--disable-features=MediaRouter,OptimizationHints,AutofillServerCommunication --no-proxy-server"
        );
        assert_eq!(
            build_browser_args(&config(NetworkMode::System)).unwrap(),
            "--disable-features=MediaRouter,OptimizationHints,AutofillServerCommunication"
        );
    }

    #[test]
    fn gateway_mode_pins_loopback_proxy() {
        let args = build_browser_args(&config(NetworkMode::Gateway { port: 54321 })).unwrap();
        assert!(args.contains("--proxy-server=http://127.0.0.1:54321"));
        assert!(args.contains("--disable-quic"));
        assert!(!args.contains("--no-proxy-server"));
        // No bypass list and no direct fallback entry.
        assert!(!args.contains("--proxy-bypass-list"));
        assert!(!args.contains("direct://"));
    }

    #[test]
    fn the_default_context_guards_webrtc_by_mode_not_by_network() {
        use crate::{proxy::config::ProxyMode, settings::Settings};
        let gateway = NetworkMode::Gateway { port: 1 };
        // Browsing directly behind the gateway (proxies exist but none is
        // in use): ordinary WebRTC, kill switch or not.
        let direct = Settings::default();
        assert!(direct.proxy_kill_switch);
        let config = default_context_config(&direct, gateway.clone());
        assert!(!webrtc_is_guarded(&config));
        assert!(!build_browser_args(&config)
            .unwrap()
            .contains("--force-webrtc-ip-handling-policy"));
        // A mandatory proxy: no UDP around it.
        let fixed = Settings {
            proxy_mode: ProxyMode::Fixed,
            ..Settings::default()
        };
        let config = default_context_config(&fixed, gateway.clone());
        assert!(webrtc_is_guarded(&config));
        assert!(build_browser_args(&config)
            .unwrap()
            .contains("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
        // The same proxy without the kill switch promises nothing.
        let optional = Settings {
            proxy_kill_switch: false,
            ..fixed.clone()
        };
        assert!(!webrtc_is_guarded(&default_context_config(
            &optional,
            gateway.clone()
        )));
        // An explicit choice of the user holds in every mode.
        let explicit = Settings {
            webrtc_policy: WebRtcPolicy::DisableNonProxiedUdp,
            ..Settings::default()
        };
        assert!(webrtc_is_guarded(&default_context_config(
            &explicit,
            NetworkMode::Direct
        )));
        let relaxed = Settings {
            webrtc_policy: WebRtcPolicy::Default,
            ..fixed
        };
        assert!(!webrtc_is_guarded(&default_context_config(
            &relaxed, gateway
        )));
    }

    #[test]
    fn only_the_strict_mode_keeps_the_engine_from_looking_up_names() {
        use crate::{proxy::config::ProxyMode, settings::Settings};
        let gateway = NetworkMode::Gateway { port: 1 };
        let blocked = |config: &BrowserArgsConfig| {
            let args = build_browser_args(config).unwrap();
            assert_eq!(
                args.contains("--host-resolver-rules"),
                engine_lookups_blocked(config),
                "{args}"
            );
            engine_lookups_blocked(config)
        };
        // A mandatory proxy, WebRTC kept to it: nothing to look up.
        let fixed = Settings {
            proxy_mode: ProxyMode::Fixed,
            ..Settings::default()
        };
        let strict = default_context_config(&fixed, gateway.clone());
        assert!(blocked(&strict));
        let args = build_browser_args(&strict).unwrap();
        assert!(args.ends_with(
            "--host-resolver-rules=\"MAP * ~NOTFOUND , EXCLUDE 127.0.0.1 , EXCLUDE localhost , \
             EXCLUDE *.localhost , EXCLUDE ::1 , EXCLUDE [::1]\""
        ));
        // A tab bound to a proxy is always strict.
        assert!(blocked(&BrowserArgsConfig {
            network: gateway.clone(),
            webrtc: WebRtcPolicy::Auto,
            kill_switch: true,
            hardware_acceleration: true,
        }));
        // Browsing directly behind the gateway, a proxy without the kill
        // switch, a PAC script (which may send a site directly), the
        // system's settings, a direct connection: lookups stay.
        assert!(!blocked(&default_context_config(
            &Settings::default(),
            gateway.clone()
        )));
        let optional = Settings {
            proxy_kill_switch: false,
            ..fixed.clone()
        };
        assert!(!blocked(&default_context_config(
            &optional,
            gateway.clone()
        )));
        for network in [
            NetworkMode::PacUrl("https://pac.example/proxy.pac".into()),
            NetworkMode::System,
            NetworkMode::Direct,
        ] {
            assert!(!blocked(&BrowserArgsConfig {
                network,
                webrtc: WebRtcPolicy::Auto,
                kill_switch: true,
                hardware_acceleration: true,
            }));
        }
        // WebRTC let onto UDP by the user needs its STUN servers found.
        let relaxed = Settings {
            webrtc_policy: WebRtcPolicy::Default,
            ..fixed
        };
        assert!(!blocked(&default_context_config(&relaxed, gateway)));
        // The switch still cannot come in any other way.
        assert!(check_args_are_safe("--host-resolver-rules=MAP * 1.2.3.4").is_err());
    }

    #[test]
    fn the_log_does_not_get_the_pac_address() {
        let args = build_browser_args(&config(NetworkMode::PacUrl(
            "https://alice:s3cret@pac.example.com/proxy.pac?token=abcdef".into(),
        )))
        .unwrap();
        assert!(args.contains("s3cret"));
        let logged = args_for_log(&args);
        assert!(!logged.contains("s3cret"), "{logged}");
        assert!(!logged.contains("alice"), "{logged}");
        assert!(!logged.contains("abcdef"), "{logged}");
        assert!(!logged.contains("proxy.pac"), "{logged}");
        assert!(logged.contains("--proxy-pac-url=<script on pac.example.com>"));
        // Everything else is logged as it is.
        assert!(logged.contains(
            "--disable-features=MediaRouter,OptimizationHints,AutofillServerCommunication"
        ));
        let plain = build_browser_args(&config(NetworkMode::Gateway { port: 4321 })).unwrap();
        assert_eq!(args_for_log(&plain), plain);
    }

    #[test]
    fn smartscreen_stays_enabled() {
        for network in [
            NetworkMode::Direct,
            NetworkMode::System,
            NetworkMode::Gateway { port: 1 },
        ] {
            let args = build_browser_args(&config(network)).unwrap();
            assert!(!args.contains("msSmartScreenProtection"));
        }
    }

    #[test]
    fn webrtc_policy_matrix() {
        let flag = "--force-webrtc-ip-handling-policy=";
        let mut c = config(NetworkMode::Gateway { port: 1 });
        assert!(
            !build_browser_args(&c).unwrap().contains(flag),
            "auto without kill switch"
        );
        c.kill_switch = true;
        assert!(build_browser_args(&c)
            .unwrap()
            .contains("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
        // Kill switch has no meaning without a proxy.
        let mut direct = config(NetworkMode::Direct);
        direct.kill_switch = true;
        assert!(!build_browser_args(&direct).unwrap().contains(flag));
        // Explicit choices apply in every mode.
        direct.webrtc = WebRtcPolicy::PublicInterfaceOnly;
        assert!(build_browser_args(&direct)
            .unwrap()
            .contains("=default_public_interface_only"));
        direct.webrtc = WebRtcPolicy::DisableNonProxiedUdp;
        assert!(build_browser_args(&direct)
            .unwrap()
            .contains("=disable_non_proxied_udp"));
        c.webrtc = WebRtcPolicy::Default;
        assert!(
            !build_browser_args(&c).unwrap().contains(flag),
            "explicit default wins"
        );
    }

    #[test]
    fn hardware_acceleration_toggle() {
        let mut c = config(NetworkMode::Direct);
        assert!(!build_browser_args(&c).unwrap().contains("--disable-gpu"));
        c.hardware_acceleration = false;
        assert!(build_browser_args(&c).unwrap().ends_with("--disable-gpu"));
    }

    #[test]
    fn pac_url_cannot_inject_switches() {
        let ok = build_browser_args(&config(NetworkMode::PacUrl(
            "https://pac.example/proxy.pac".into(),
        )));
        assert_eq!(
            ok.unwrap(),
            "--disable-features=MediaRouter,OptimizationHints,AutofillServerCommunication --proxy-pac-url=https://pac.example/proxy.pac"
        );
        for hostile in [
            "https://pac.example/x --no-sandbox",
            "https://pac.example/x\t--disable-web-security",
            "https://pac.example/x\" --remote-debugging-port=9222 \"",
            "https://pac.example/x\n--no-sandbox",
            "file:///C:/evil.pac",
            "javascript:alert(1)",
            "data:application/x-ns-proxy-autoconfig,function FindProxyForURL(){return 'DIRECT'}",
            "",
        ] {
            assert_eq!(
                build_browser_args(&config(NetworkMode::PacUrl(hostile.into()))),
                Err(ArgsError::UnsafePacUrl),
                "{hostile:?}"
            );
        }
    }

    #[test]
    fn every_generated_configuration_is_safe() {
        let networks = [
            NetworkMode::Direct,
            NetworkMode::System,
            NetworkMode::Gateway { port: 8080 },
            NetworkMode::PacUrl("http://pac.example/p.pac".into()),
        ];
        let policies = [
            WebRtcPolicy::Auto,
            WebRtcPolicy::Default,
            WebRtcPolicy::PublicInterfaceOnly,
            WebRtcPolicy::DisableNonProxiedUdp,
        ];
        for network in &networks {
            for webrtc in policies {
                for kill_switch in [false, true] {
                    for hardware_acceleration in [false, true] {
                        let config = BrowserArgsConfig {
                            network: network.clone(),
                            webrtc,
                            kill_switch,
                            hardware_acceleration,
                        };
                        let args = build_browser_args(&config).unwrap();
                        // The one forbidden switch the browser adds itself
                        // is its own fixed rule, only where it belongs and
                        // only once; everything else passes the check.
                        assert_eq!(
                            args.matches("--host-resolver-rules").count(),
                            usize::from(engine_lookups_blocked(&config)),
                            "{args}"
                        );
                        assert_eq!(
                            args.contains(NO_ENGINE_LOOKUPS),
                            engine_lookups_blocked(&config)
                        );
                        check_args_are_safe(&args.replace(NO_ENGINE_LOOKUPS, "")).unwrap();
                    }
                }
            }
        }
    }

    #[test]
    fn forbidden_switches_are_detected() {
        for args in [
            "--no-sandbox",
            "--proxy-server=http://127.0.0.1:1 --disable-web-security",
            "--IGNORE-CERTIFICATE-ERRORS",
            "--remote-debugging-port=9222",
            "--disable-features=MediaRouter,IsolateOrigins",
            "--disable-features=msSmartScreenProtection",
            "--disable-features=\"site-per-process\"",
            "--user-data-dir=C:\\x",
            "--host-resolver-rules=MAP * 1.2.3.4",
        ] {
            assert!(check_args_are_safe(args).is_err(), "{args}");
        }
        check_args_are_safe("--disable-features=MediaRouter,OptimizationHints,AutofillServerCommunication --disable-gpu").unwrap();
    }

    #[cfg(all(windows, feature = "cef-engine"))]
    #[test]
    fn cef_gateway_dns_guard_adds_rule_once_only_when_lookups_are_blocked() {
        // Direct browsing / non-kill-switch behind the gateway must keep DNS
        // resolution available for ordinary WebRTC STUN/TURN calls.
        let mut gateway = config(NetworkMode::Gateway { port: 8080 });
        gateway.kill_switch = false;
        let mut switches = split_browser_args(&build_browser_args(&gateway).unwrap());
        guard_cef_gateway_dns(&gateway, &mut switches);
        assert!(switches
            .iter()
            .all(|s| !s.starts_with("--host-resolver-rules=")));

        // Explicit WebRtcPolicy::Default even with kill_switch must keep DNS.
        let mut relaxed = config(NetworkMode::Gateway { port: 8080 });
        relaxed.kill_switch = true;
        relaxed.webrtc = WebRtcPolicy::Default;
        let mut switches = split_browser_args(&build_browser_args(&relaxed).unwrap());
        guard_cef_gateway_dns(&relaxed, &mut switches);
        assert!(switches
            .iter()
            .all(|s| !s.starts_with("--host-resolver-rules=")));

        // Mandatory proxy with guarded WebRTC keeps exactly one rule.
        let mut blocked = config(NetworkMode::Gateway { port: 8080 });
        blocked.kill_switch = true;
        blocked.webrtc = WebRtcPolicy::DisableNonProxiedUdp;
        assert!(engine_lookups_blocked(&blocked));
        let mut switches = split_browser_args(&build_browser_args(&blocked).unwrap());
        guard_cef_gateway_dns(&blocked, &mut switches);
        assert_eq!(
            switches
                .iter()
                .filter(|s| s.starts_with("--host-resolver-rules="))
                .count(),
            1
        );

        let direct = config(NetworkMode::Direct);
        let mut switches = split_browser_args(&build_browser_args(&direct).unwrap());
        guard_cef_gateway_dns(&direct, &mut switches);
        assert!(switches
            .iter()
            .all(|s| !s.starts_with("--host-resolver-rules=")));
    }
}

/// The arguments of [`build_browser_args`] one by one, as a process would get
/// them: split at spaces outside double quotes, the quotes taken away (CEF
/// takes each switch on its own; WebView2 takes the whole line).
pub fn split_browser_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in args.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            ' ' if !quoted => {
                if any || !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
                any = false;
            }
            c => current.push(c),
        }
    }
    if any || !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod split_tests {
    use super::split_browser_args;

    #[test]
    fn a_quoted_value_stays_one_argument() {
        assert_eq!(
            split_browser_args(
                "--disable-quic  --host-resolver-rules=\"MAP * ~NOTFOUND , EXCLUDE 127.0.0.1\" --x=1"
            ),
            vec![
                "--disable-quic".to_string(),
                "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1".to_string(),
                "--x=1".to_string(),
            ]
        );
    }
}
