//! The system's proxy and PAC scripts, applied by the gateway.
//!
//! WebView2 applies the proxy settings of Windows and PAC scripts itself.
//! An engine that does not (Servo) is put behind the gateway instead, and
//! the gateway asks [`SystemResolver`] which way each connection goes - the
//! same answer Windows gives its own programs: the manual proxy and its
//! exceptions, automatic detection (WPAD) and a configuration script, all
//! through WinHTTP. A script may name several proxies; they are tried in
//! order. Only an answer of the script or the settings connects directly. When the
//! answer cannot be had (a script that cannot be fetched, say), nothing
//! connects: never directly in place of a proxy.
//!
//! Elsewhere (the Linux development shell) the system's proxy is the one of
//! the environment (`https_proxy`, `http_proxy`, `all_proxy`, `no_proxy`);
//! PAC scripts are not run there.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Where the way of a connection comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SystemSource {
    /// The system's proxy settings.
    System,
    /// The PAC script at this address.
    Pac(String),
}

/// One way a connection may take, as the system or a script names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemRoute {
    Direct,
    /// An HTTP proxy (`CONNECT`).
    Http {
        host: String,
        port: u16,
    },
    /// A SOCKS proxy (version 5; names resolved by the proxy).
    Socks {
        host: String,
        port: u16,
    },
}

/// Answers which ways a connection to `url` may take, in order of
/// preference. Blocking: it may fetch a script.
pub trait SystemResolver: Send + Sync {
    fn resolve(&self, source: &SystemSource, url: &str) -> Result<Vec<SystemRoute>, String>;
}

/// The address a resolver is asked about for a connection to `host:port`:
/// what the browser asks for is a tunnel, whose scheme the gateway does not
/// see; port 80 is taken for `http:`, anything else for `https:`.
pub fn url_for(host: &str, port: u16, plain_http: bool) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match (plain_http || port == 80, port) {
        (true, 80) => format!("http://{host}/"),
        (true, port) => format!("http://{host}:{port}/"),
        (false, 443) => format!("https://{host}/"),
        (false, port) => format!("https://{host}:{port}/"),
    }
}

fn split_url(url: &str) -> (&str, &str) {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(inner) = authority.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
    };
    (scheme, host)
}

/// `host:port` (or `[v6]:port`, or `scheme://host:port`), with `default`
/// when no port is given.
fn endpoint(text: &str, default: u16) -> Option<(String, u16)> {
    let text = text.trim();
    let text = text.split_once("://").map_or(text, |(_, rest)| rest);
    let text = text.trim_end_matches('/');
    if text.is_empty() {
        return None;
    }
    if let Some(inner) = text.strip_prefix('[') {
        let (host, rest) = inner.split_once(']')?;
        let port = match rest.strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None if rest.is_empty() => default,
            None => return None,
        };
        return Some((host.to_string(), port));
    }
    match text.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => Some((host.to_string(), port.parse().ok()?)),
        Some(_) => None,
        None => Some((text.to_string(), default)),
    }
}

/// Does `host` match an exception of the manual proxy (`*.corp.example`,
/// `10.*`, `<local>`: a name without a dot)?
fn bypassed(host: &str, bypass: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host == "::1" || host.starts_with("127.") {
        return true;
    }
    bypass
        .split([';', ',', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .any(|pattern| {
            if pattern.eq_ignore_ascii_case("<local>") {
                return !host.contains('.') && !host.contains(':');
            }
            let pattern = pattern.split_once("://").map_or(pattern, |(_, rest)| rest);
            let pattern = pattern.to_ascii_lowercase();
            // `.example.com` stands for the domain and what is under it.
            if let Some(domain) = pattern.strip_prefix('.') {
                return host == domain || host.ends_with(&format!(".{domain}"));
            }
            glob(&pattern, &host)
        })
}

fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(after) = rest.strip_prefix(part) else {
                return false;
            };
            rest = after;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(at) => rest = &rest[at + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// The way the manual proxy of the system (`proxy` as Windows keeps it:
/// `host:port`, or `http=a:1;https=b:2;socks=c:3`) gives `url`, with its
/// exceptions `bypass`.
pub fn manual_route(proxy: &str, bypass: &str, url: &str) -> Vec<SystemRoute> {
    let (scheme, host) = split_url(url);
    if proxy.trim().is_empty() || bypassed(host, bypass) {
        return vec![SystemRoute::Direct];
    }
    let mut all = None;
    let mut by_scheme = None;
    let mut socks = None;
    for item in proxy
        .split([';', ' ', '\t'])
        .filter(|item| !item.trim().is_empty())
    {
        match item.split_once('=') {
            Some((name, value)) => {
                let name = name.trim().to_ascii_lowercase();
                if name == scheme {
                    by_scheme = endpoint(value, 80);
                } else if name == "socks" {
                    socks = endpoint(value, 1080);
                }
            }
            None => all = all.or_else(|| endpoint(item, 80)),
        }
    }
    if let Some((host, port)) = by_scheme.or(all) {
        vec![SystemRoute::Http { host, port }]
    } else if let Some((host, port)) = socks {
        vec![SystemRoute::Socks { host, port }]
    } else {
        // The settings name a proxy for other schemes only.
        vec![SystemRoute::Direct]
    }
}

/// The resolver of this platform, keeping its answers a short while: one
/// for the whole program (WinHTTP keeps the scripts it fetched).
pub fn platform() -> Arc<dyn SystemResolver> {
    static PLATFORM: std::sync::OnceLock<Arc<dyn SystemResolver>> = std::sync::OnceLock::new();
    PLATFORM
        .get_or_init(|| Arc::new(Cached::new(platform_resolver())))
        .clone()
}

#[cfg(windows)]
fn platform_resolver() -> Box<dyn SystemResolver> {
    Box::new(windows::WinHttp::default())
}

#[cfg(not(windows))]
fn platform_resolver() -> Box<dyn SystemResolver> {
    Box::new(Environment)
}

/// An answer, and when it was given.
type Answer = (Instant, Vec<SystemRoute>);

/// Answers kept for a minute per source and address (a script is asked
/// once per site, not for every connection), at most [`Cached::LIMIT`].
pub struct Cached {
    inner: Box<dyn SystemResolver>,
    answers: Mutex<HashMap<(SystemSource, String), Answer>>,
}

impl Cached {
    const KEEP: Duration = Duration::from_secs(60);
    const LIMIT: usize = 512;

    pub fn new(inner: Box<dyn SystemResolver>) -> Cached {
        Cached {
            inner,
            answers: Mutex::new(HashMap::new()),
        }
    }
}

impl SystemResolver for Cached {
    fn resolve(&self, source: &SystemSource, url: &str) -> Result<Vec<SystemRoute>, String> {
        let key = (source.clone(), url.to_string());
        if let Ok(answers) = self.answers.lock() {
            if let Some((at, routes)) = answers.get(&key) {
                if at.elapsed() < Self::KEEP {
                    return Ok(routes.clone());
                }
            }
        }
        // Failures are not kept: the next connection asks again.
        let routes = self.inner.resolve(source, url)?;
        if let Ok(mut answers) = self.answers.lock() {
            if answers.len() >= Self::LIMIT {
                answers.retain(|_, (at, _)| at.elapsed() < Self::KEEP);
                if answers.len() >= Self::LIMIT {
                    answers.clear();
                }
            }
            answers.insert(key, (Instant::now(), routes.clone()));
        }
        Ok(routes)
    }
}

/// The proxy of the environment, as command-line programs take it.
#[cfg(not(windows))]
struct Environment;

#[cfg(not(windows))]
impl SystemResolver for Environment {
    fn resolve(&self, source: &SystemSource, url: &str) -> Result<Vec<SystemRoute>, String> {
        let SystemSource::System = source else {
            return Err("PAC scripts are applied on Windows only".into());
        };
        let var = |name: &str| {
            std::env::var(name)
                .or_else(|_| std::env::var(name.to_ascii_uppercase()))
                .unwrap_or_default()
        };
        let (scheme, _) = split_url(url);
        let proxy = match scheme {
            "https" => var("https_proxy"),
            _ => var("http_proxy"),
        };
        let all = var("all_proxy");
        let setting = if !proxy.is_empty() {
            proxy
        } else if all.starts_with("socks") {
            format!(
                "socks={}",
                all.split_once("://").map_or(&*all, |(_, rest)| rest)
            )
        } else {
            all
        };
        Ok(manual_route(&setting, &var("no_proxy"), url))
    }
}

#[cfg(windows)]
mod windows {
    use std::sync::Mutex;

    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl,
        WinHttpOpen, WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY,
        WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS,
        WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A,
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO,
    };

    use super::{manual_route, SystemResolver, SystemRoute, SystemSource};

    /// A string WinHTTP gave, read and freed.
    fn take(text: PWSTR) -> String {
        if text.is_null() {
            return String::new();
        }
        // SAFETY: WinHTTP hands a NUL-terminated string allocated with
        // GlobalAlloc, which is the caller's to free once read.
        unsafe {
            let read = text.to_string().unwrap_or_default();
            let _ = GlobalFree(Some(HGLOBAL(text.0 as _)));
            read
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// WinHTTP's session for scripts: it keeps a script it fetched.
    #[derive(Default)]
    pub struct WinHttp {
        session: Mutex<usize>,
    }

    impl Drop for WinHttp {
        fn drop(&mut self) {
            if let Ok(session) = self.session.lock() {
                if *session != 0 {
                    // SAFETY: a handle WinHttpOpen gave, closed once.
                    unsafe {
                        let _ = WinHttpCloseHandle(*session as *mut _);
                    }
                }
            }
        }
    }

    impl WinHttp {
        /// The way the script (`config_url`) or automatic detection gives.
        fn by_script(
            &self,
            config_url: Option<&str>,
            url: &str,
        ) -> Result<Vec<SystemRoute>, String> {
            let mut session = self.session.lock().map_err(|_| "WinHTTP is unusable")?;
            if *session == 0 {
                let agent = wide("Velocity");
                // SAFETY: plain call with a NUL-terminated agent name.
                let handle = unsafe {
                    WinHttpOpen(
                        PCWSTR(agent.as_ptr()),
                        WINHTTP_ACCESS_TYPE_NO_PROXY,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        0,
                    )
                };
                if handle.is_null() {
                    return Err(format!(
                        "WinHTTP cannot be opened: {}",
                        windows::core::Error::from_thread()
                    ));
                }
                *session = handle as usize;
            }
            let script = config_url.map(wide);
            let mut options = WINHTTP_AUTOPROXY_OPTIONS::default();
            match &script {
                Some(script) => {
                    options.dwFlags = WINHTTP_AUTOPROXY_CONFIG_URL;
                    options.lpszAutoConfigUrl = PCWSTR(script.as_ptr());
                }
                None => {
                    options.dwFlags = WINHTTP_AUTOPROXY_AUTO_DETECT;
                    options.dwAutoDetectFlags =
                        WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
                }
            }
            options.fAutoLogonIfChallenged = true.into();
            let address = wide(url);
            let mut info = WINHTTP_PROXY_INFO::default();
            // SAFETY: the session is open, the strings outlive the call, and
            // the strings WinHTTP puts in `info` are freed by `take`.
            let asked = unsafe {
                WinHttpGetProxyForUrl(
                    *session as *mut _,
                    PCWSTR(address.as_ptr()),
                    &mut options,
                    &mut info,
                )
            };
            let proxy = take(info.lpszProxy);
            let bypass = take(info.lpszProxyBypass);
            asked.map_err(|err| format!("the proxy script gave no answer: {err}"))?;
            if info.dwAccessType == WINHTTP_ACCESS_TYPE_NO_PROXY {
                return Ok(vec![SystemRoute::Direct]);
            }
            if info.dwAccessType != WINHTTP_ACCESS_TYPE_NAMED_PROXY || proxy.trim().is_empty() {
                return Err("the proxy script gave no usable answer".into());
            }
            // A list of proxies, tried in order (WinHTTP leaves out the
            // ways it cannot take itself).
            let mut routes = Vec::new();
            for item in proxy
                .split([';', ' '])
                .filter(|item| !item.trim().is_empty())
            {
                for route in manual_route(item, &bypass, url) {
                    if !routes.contains(&route) {
                        routes.push(route);
                    }
                }
            }
            Ok(routes)
        }
    }

    impl SystemResolver for WinHttp {
        fn resolve(&self, source: &SystemSource, url: &str) -> Result<Vec<SystemRoute>, String> {
            if let SystemSource::Pac(script) = source {
                return self.by_script(Some(script), url);
            }
            let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
            // SAFETY: fills `config`; its strings are freed by `take`.
            let read = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) };
            let script = take(config.lpszAutoConfigUrl);
            let proxy = take(config.lpszProxy);
            let bypass = take(config.lpszProxyBypass);
            read.map_err(|err| format!("the system's proxy settings cannot be read: {err}"))?;
            // As Windows does: a script first, then detection, then the
            // manual proxy - each only where it gives an answer.
            if !script.is_empty() {
                if let Ok(routes) = self.by_script(Some(&script), url) {
                    return Ok(routes);
                }
            }
            if config.fAutoDetect.as_bool() {
                if let Ok(routes) = self.by_script(None, url) {
                    return Ok(routes);
                }
            }
            if !proxy.is_empty() {
                return Ok(manual_route(&proxy, &bypass, url));
            }
            if !script.is_empty() {
                return Err("the system's proxy script gave no answer".into());
            }
            // Detection found nothing to apply, and no proxy is set.
            Ok(vec![SystemRoute::Direct])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_asked_about_follows_the_port() {
        assert_eq!(url_for("example.com", 443, false), "https://example.com/");
        assert_eq!(url_for("example.com", 80, false), "http://example.com/");
        assert_eq!(
            url_for("example.com", 8443, false),
            "https://example.com:8443/"
        );
        assert_eq!(
            url_for("example.com", 8080, true),
            "http://example.com:8080/"
        );
        assert_eq!(url_for("::1", 443, false), "https://[::1]/");
    }

    #[test]
    fn the_manual_proxy_takes_the_scheme_s_entry() {
        let http = |host: &str, port| SystemRoute::Http {
            host: host.into(),
            port,
        };
        assert_eq!(
            manual_route("proxy.corp:8080", "", "https://example.com/"),
            vec![http("proxy.corp", 8080)]
        );
        let split = "http=web.corp:80;https=tls.corp:8443;socks=s.corp:1081";
        assert_eq!(
            manual_route(split, "", "https://example.com/"),
            vec![http("tls.corp", 8443)]
        );
        assert_eq!(
            manual_route(split, "", "http://example.com/"),
            vec![http("web.corp", 80)]
        );
        assert_eq!(
            manual_route("socks=s.corp:1081", "", "https://example.com/"),
            vec![SystemRoute::Socks {
                host: "s.corp".into(),
                port: 1081
            }]
        );
        assert_eq!(
            manual_route("ftp=f.corp:21", "", "https://example.com/"),
            vec![SystemRoute::Direct]
        );
        assert_eq!(
            manual_route("", "", "https://example.com/"),
            vec![SystemRoute::Direct]
        );
    }

    #[test]
    fn exceptions_of_the_manual_proxy_connect_directly() {
        let bypass = "<local>;*.intranet.corp;10.*;.lan.example";
        let through = |url: &str| manual_route("proxy.corp:8080", bypass, url);
        assert_eq!(through("https://wiki/"), vec![SystemRoute::Direct]);
        assert_eq!(
            through("https://a.intranet.corp/"),
            vec![SystemRoute::Direct]
        );
        assert_eq!(through("http://10.1.2.3/"), vec![SystemRoute::Direct]);
        assert_eq!(through("https://lan.example/"), vec![SystemRoute::Direct]);
        assert_eq!(through("https://x.lan.example/"), vec![SystemRoute::Direct]);
        assert_eq!(
            through("https://localhost:8443/"),
            vec![SystemRoute::Direct]
        );
        assert_eq!(
            through("https://intranet.corp.evil.example/"),
            vec![SystemRoute::Http {
                host: "proxy.corp".into(),
                port: 8080
            }]
        );
        assert_eq!(
            through("https://example.com/"),
            vec![SystemRoute::Http {
                host: "proxy.corp".into(),
                port: 8080
            }]
        );
    }

    struct Counting(std::sync::atomic::AtomicUsize);

    impl SystemResolver for Counting {
        fn resolve(&self, _: &SystemSource, _: &str) -> Result<Vec<SystemRoute>, String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![SystemRoute::Direct])
        }
    }

    #[test]
    fn answers_are_kept_per_source_and_address() {
        let inner = Arc::new(Counting(Default::default()));
        struct Shared(Arc<Counting>);
        impl SystemResolver for Shared {
            fn resolve(&self, s: &SystemSource, u: &str) -> Result<Vec<SystemRoute>, String> {
                self.0.resolve(s, u)
            }
        }
        let cached = Cached::new(Box::new(Shared(inner.clone())));
        let pac = SystemSource::Pac("http://wpad/proxy.pac".into());
        for _ in 0..3 {
            cached.resolve(&SystemSource::System, "https://a/").unwrap();
            cached.resolve(&pac, "https://a/").unwrap();
            cached.resolve(&pac, "https://b/").unwrap();
        }
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
}
