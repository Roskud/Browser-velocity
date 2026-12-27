//! `vless://` share links ("VPN keys").
//!
//! A link carries everything needed to reach one VLESS server:
//!
//! ```text
//! vless://<id>@<host>:<port>?type=tcp&security=reality&pbk=…&sid=…&sni=…&flow=xtls-rprx-vision#name
//! ```
//!
//! Only the variants the browser can actually speak are accepted; every
//! other variant is refused with a reason that names what is unsupported,
//! rather than being imported and then failing to connect. Options that
//! weaken the connection (`allowInsecure`) are accepted only with the user's
//! explicit consent, and options that ask for a check this implementation
//! cannot perform (`pqv`, `pcs`, `ech`) are refused instead of being quietly
//! dropped.

use std::fmt;

use base64::Engine;

use crate::proxy::model::normalize_host;

/// The longest link accepted (links with every option stay well below).
pub const MAX_LINK_BYTES: usize = 4096;

/// How the payload is carried inside the outer connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// The VLESS stream as it is.
    Plain,
    /// `xtls-rprx-vision`: the first packets are padded and, once the inner
    /// connection turns out to be TLS 1.3, its records are sent as they are.
    Vision,
}

impl Flow {
    pub const fn as_str(self) -> &'static str {
        match self {
            Flow::Plain => "",
            Flow::Vision => "xtls-rprx-vision",
        }
    }
}

/// How the VLESS stream is carried to the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Directly: the stream as it is (TCP).
    Tcp,
    /// gRPC: the stream in messages of a bidirectional gRPC call over
    /// HTTP/2, under `/<service_name>/Tun` (Xray's `grpc` transport).
    Grpc {
        service_name: String,
        /// The `:authority` of the calls, if the link names one.
        authority: Option<String>,
    },
    /// XHTTP in its stream-one form (Xray's `splithttp`), over HTTP/2.
    Xhttp {
        /// The path of the server's inbound, with its query if any.
        path: String,
        /// The host the requests name, if the link names one.
        host: Option<String>,
        /// The requests carry no gRPC content type (`noGRPCHeader`).
        no_grpc_header: bool,
    },
    /// WebSocket (Xray's `ws`): the stream in binary messages, after an
    /// HTTP/1.1 upgrade request to `path`.
    Ws {
        path: String,
        /// The `Host` of the upgrade request, if the link names one.
        host: Option<String>,
    },
    /// Xray's `httpupgrade`: the same upgrade request, then the stream as
    /// it is.
    HttpUpgrade { path: String, host: Option<String> },
}

/// What protects the connection to the server.
#[derive(Clone, PartialEq, Eq)]
pub enum Security {
    /// Nothing: the VLESS stream travels in the clear. VLESS has no
    /// encryption of its own, so this is only private on a trusted network.
    None,
    /// TLS 1.3 with a certificate verified against the system's roots.
    Tls {
        server_name: String,
        alpn: Vec<String>,
        /// The link asked for the certificate not to be verified and the
        /// user agreed to that.
        allow_insecure: bool,
    },
    /// REALITY: TLS 1.3 towards a server that proves it holds the private
    /// half of `public_key` instead of presenting a certificate of its own.
    Reality {
        server_name: String,
        public_key: [u8; 32],
        short_id: [u8; 8],
    },
}

impl fmt::Debug for Security {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The REALITY key and short id identify the user's access; they are
        // not printed.
        match self {
            Security::None => f.write_str("None"),
            Security::Tls {
                server_name,
                allow_insecure,
                ..
            } => write!(f, "Tls({server_name}, insecure: {allow_insecure})"),
            Security::Reality { server_name, .. } => write!(f, "Reality({server_name})"),
        }
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        if let Security::Reality {
            public_key,
            short_id,
            ..
        } = self
        {
            zeroize::Zeroize::zeroize(public_key);
            zeroize::Zeroize::zeroize(short_id);
        }
    }
}

/// A parsed link.
#[derive(Clone, PartialEq, Eq)]
pub struct VlessConfig {
    /// The user id sent to the server: the secret of the link.
    pub id: [u8; 16],
    pub host: String,
    pub port: u16,
    pub flow: Flow,
    pub security: Security,
    pub transport: Transport,
    /// The name after `#`, if any.
    pub name: String,
}

impl Drop for VlessConfig {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.id);
    }
}

impl fmt::Debug for VlessConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VlessConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("flow", &self.flow)
            .field("security", &self.security)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl VlessConfig {
    /// A short description for lists: what protects the connection and how
    /// the payload is carried. Contains nothing secret.
    pub fn summary(&self) -> String {
        let security = match &self.security {
            Security::None => "no encryption",
            Security::Tls {
                allow_insecure: true,
                ..
            } => "TLS, certificate not verified",
            Security::Tls { .. } => "TLS",
            Security::Reality { .. } => "REALITY",
        };
        let carried = match self.transport {
            Transport::Tcp => security.to_string(),
            Transport::Grpc { .. } => format!("{security} + gRPC"),
            Transport::Xhttp { .. } => format!("{security} + XHTTP"),
            Transport::Ws { .. } => format!("{security} + WebSocket"),
            Transport::HttpUpgrade { .. } => format!("{security} + HTTPUpgrade"),
        };
        match self.flow {
            Flow::Plain => carried,
            Flow::Vision => format!("{carried} + Vision"),
        }
    }

    /// The name the server is addressed by in TLS, if TLS is used.
    pub fn server_name(&self) -> Option<&str> {
        match &self.security {
            Security::None => None,
            Security::Tls { server_name, .. } | Security::Reality { server_name, .. } => {
                Some(server_name)
            }
        }
    }
}

/// Why a link was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("this is not a vless:// link")]
    NotVless,
    #[error("the link is too long")]
    TooLong,
    #[error("the link has no user id before '@'")]
    MissingId,
    #[error("the user id in the link is not valid")]
    BadId,
    #[error("the server address in the link is not valid")]
    BadHost,
    #[error("the server port in the link is not valid")]
    BadPort,
    #[error("the link uses the transport '{0}', which is not supported (tcp, grpc and xhttp are)")]
    UnsupportedTransport(String),
    #[error("the link uses the security '{0}', which is not supported")]
    UnsupportedSecurity(String),
    #[error("the link uses the flow '{0}', which is not supported")]
    UnsupportedFlow(String),
    #[error("the link uses the encryption '{0}', which is not supported (only none is)")]
    UnsupportedEncryption(String),
    #[error("the link asks for '{0}', which is not supported")]
    UnsupportedOption(&'static str),
    #[error("the flow xtls-rprx-vision needs TLS or REALITY")]
    VisionWithoutTls,
    #[error("a REALITY link needs the server name (sni)")]
    MissingServerName,
    #[error("the server name (sni) in the link is not valid")]
    BadServerName,
    #[error("the REALITY public key (pbk) in the link is missing or not valid")]
    BadPublicKey,
    #[error("the REALITY short id (sid) in the link is not valid")]
    BadShortId,
    #[error("the link switches off the verification of the server's certificate")]
    InsecureNeedsConsent,
}

impl LinkError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            LinkError::NotVless => "not_vless",
            LinkError::TooLong => "too_long",
            LinkError::MissingId | LinkError::BadId => "bad_id",
            LinkError::BadHost => "bad_host",
            LinkError::BadPort => "bad_port",
            LinkError::UnsupportedTransport(_) => "unsupported_transport",
            LinkError::UnsupportedSecurity(_) => "unsupported_security",
            LinkError::UnsupportedFlow(_) => "unsupported_flow",
            LinkError::UnsupportedEncryption(_) => "unsupported_encryption",
            LinkError::UnsupportedOption(_) => "unsupported_option",
            LinkError::VisionWithoutTls => "vision_without_tls",
            LinkError::MissingServerName | LinkError::BadServerName => "bad_server_name",
            LinkError::BadPublicKey => "bad_public_key",
            LinkError::BadShortId => "bad_short_id",
            LinkError::InsecureNeedsConsent => "insecure_needs_consent",
        }
    }

    /// What the unsupported thing is, for messages that name it.
    pub fn subject(&self) -> Option<&str> {
        match self {
            LinkError::UnsupportedTransport(what)
            | LinkError::UnsupportedSecurity(what)
            | LinkError::UnsupportedFlow(what)
            | LinkError::UnsupportedEncryption(what) => Some(what),
            LinkError::UnsupportedOption(what) => Some(what),
            _ => None,
        }
    }
}

/// Does `text` look like a VLESS link? (For telling keys from proxy lists.)
pub fn looks_like_link(text: &str) -> bool {
    text.trim_start()
        .get(..8)
        .is_some_and(|start| start.eq_ignore_ascii_case("vless://"))
}

/// Parses a link. `allow_insecure` is the user's consent to a link that
/// switches off certificate verification; without it such a link is refused.
pub fn parse(link: &str, allow_insecure: bool) -> Result<VlessConfig, LinkError> {
    let link = link.trim();
    if link.len() > MAX_LINK_BYTES {
        return Err(LinkError::TooLong);
    }
    if !looks_like_link(link) {
        return Err(LinkError::NotVless);
    }
    let rest = &link[8..];
    let (rest, fragment) = match rest.split_once('#') {
        Some((rest, fragment)) => (rest, fragment),
        None => (rest, ""),
    };
    let (authority, query) = match rest.split_once('?') {
        Some((authority, query)) => (authority, query),
        None => (rest, ""),
    };
    let authority = authority.trim_end_matches('/');
    let (id, endpoint) = authority.rsplit_once('@').ok_or(LinkError::MissingId)?;
    let decoded_id = zeroize::Zeroizing::new(decode(id));
    let id = zeroize::Zeroizing::new(parse_id(&decoded_id)?);
    drop(decoded_id);
    let (host, port) = split_endpoint(endpoint)?;
    let host = normalize_host(&host).map_err(|_| LinkError::BadHost)?;

    let params = Params::parse(query);

    match params.get("encryption").unwrap_or("none") {
        "" | "none" => {}
        other => return Err(LinkError::UnsupportedEncryption(shorten(other))),
    }
    match params.get("headerType").unwrap_or("none") {
        "" | "none" => {}
        _ => return Err(LinkError::UnsupportedOption("headerType")),
    }
    // Security checks the link asks for that are not implemented: carrying on
    // without them would give the user less protection than the link promises.
    for (option, name) in [("pqv", "pqv"), ("pcs", "pcs"), ("ech", "ech")] {
        if params
            .get_ignore_ascii_case(option)
            .is_some_and(|value| !value.is_empty())
        {
            return Err(LinkError::UnsupportedOption(name));
        }
    }
    if let Some(mask) = params.get("fm") {
        check_final_mask(mask)?;
    }
    let flow = match params.get("flow").unwrap_or("") {
        "" | "none" => Flow::Plain,
        "xtls-rprx-vision" | "xtls-rprx-vision-udp443" => Flow::Vision,
        other => return Err(LinkError::UnsupportedFlow(shorten(other))),
    };

    let fronted_name = matches!(
        params.get("type").unwrap_or("tcp"),
        "ws" | "websocket" | "httpupgrade" | "xhttp" | "splithttp"
    )
    .then(|| params.get("host"))
    .flatten()
    .and_then(|host| host.split(',').map(str::trim).find(|h| !h.is_empty()))
    .filter(|host| host.parse::<std::net::IpAddr>().is_err())
    .and_then(|host| valid_server_name(host).ok());
    let server_name = |required: bool| -> Result<String, LinkError> {
        let named = params
            .get("sni")
            .or_else(|| params.get("peer"))
            .filter(|name| !name.is_empty());
        match named {
            Some(name) => valid_server_name(name),
            None if required => Err(LinkError::MissingServerName),
            None => match &fronted_name {
                // A transport that names the site it asks for (WebSocket,
                // HTTPUpgrade, XHTTP behind a CDN, typically reached at one
                // of the CDN's addresses) is reached by that name, as
                // v2rayN and v2rayNG read such links.
                Some(site) => Ok(site.clone()),
                // Without a name in the link the server is addressed by
                // what it is reached at: its name, or its address - a
                // certificate can be issued for an address too.
                None if host.parse::<std::net::IpAddr>().is_ok() => Ok(host.clone()),
                None => valid_server_name(&host),
            },
        }
    };

    let security = match params.get("security").unwrap_or("none") {
        "" | "none" => Security::None,
        "tls" => {
            let insecure = params.0.iter().any(|(key, value)| {
                (key.eq_ignore_ascii_case("allowinsecure") || key.eq_ignore_ascii_case("insecure"))
                    && matches!(value.as_str(), "1" | "true")
            });
            if insecure && !allow_insecure {
                return Err(LinkError::InsecureNeedsConsent);
            }
            Security::Tls {
                server_name: server_name(false)?,
                alpn: params
                    .get("alpn")
                    .unwrap_or("")
                    .split(',')
                    .map(str::trim)
                    .filter(|name| {
                        !name.is_empty() && name.len() <= 32 && !name.chars().any(char::is_control)
                    })
                    .take(4)
                    .map(str::to_string)
                    .collect(),
                allow_insecure: insecure,
            }
        }
        "reality" => {
            let public_key = zeroize::Zeroizing::new(
                params
                    .get("pbk")
                    .and_then(decode_public_key)
                    .ok_or(LinkError::BadPublicKey)?,
            );
            let short_id =
                zeroize::Zeroizing::new(decode_short_id(params.get("sid").unwrap_or(""))?);
            // A REALITY link names the site it borrows; one that does not
            // is read, as Xray reads it, as borrowing the server's own name.
            let named = params
                .get("sni")
                .or_else(|| params.get("peer"))
                .is_some_and(|name| !name.is_empty());
            let by_host = !named && host.parse::<std::net::IpAddr>().is_err();
            Security::Reality {
                server_name: server_name(!by_host)?,
                public_key: *public_key,
                short_id: *short_id,
            }
        }
        other => return Err(LinkError::UnsupportedSecurity(shorten(other))),
    };
    let transport = match params.get("type").unwrap_or("tcp") {
        "" | "tcp" | "raw" => Transport::Tcp,
        "grpc" => grpc_transport(&params)?,
        "xhttp" | "splithttp" => xhttp_transport(&params, &security)?,
        "ws" | "websocket" => {
            let (path, host) = upgrade_target(&params)?;
            Transport::Ws { path, host }
        }
        "httpupgrade" => {
            let (path, host) = upgrade_target(&params)?;
            Transport::HttpUpgrade { path, host }
        }
        other => return Err(LinkError::UnsupportedTransport(shorten(other))),
    };
    if flow == Flow::Vision && security == Security::None {
        return Err(LinkError::VisionWithoutTls);
    }
    if flow == Flow::Vision && transport != Transport::Tcp {
        return Err(LinkError::UnsupportedOption("flow with this transport"));
    }

    Ok(VlessConfig {
        id: *id,
        host,
        port,
        flow,
        security,
        transport,
        name: decode(fragment).trim().chars().take(80).collect(),
    })
}

/// The XHTTP settings of a link. Only the stream-one form is implemented.
/// Xray's clients use it for `auto` under REALITY; under TLS they would use
/// packet-up, but a server in `auto` mode takes the stream-one form too
/// (checked against Xray in tests/xhttp_tls_interop.rs), so `auto` under TLS
/// is accepted and sent as stream-one. The settings of the link that do not
/// change how that form works are accepted; anything else is refused by name.
fn xhttp_transport(params: &Params, security: &Security) -> Result<Transport, LinkError> {
    if matches!(security, Security::None) {
        return Err(LinkError::UnsupportedOption("xhttp without TLS or REALITY"));
    }
    match params.get("mode").unwrap_or("") {
        "" | "auto" | "stream-one" => {}
        _ => return Err(LinkError::UnsupportedOption("xhttp mode")),
    }
    let mut no_grpc_header = false;
    if let Some(extra) = params.get("extra").filter(|extra| !extra.is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(extra).map_err(|_| LinkError::UnsupportedOption("xhttp extra"))?;
        let settings = value
            .as_object()
            .ok_or(LinkError::UnsupportedOption("xhttp extra"))?;
        for (key, value) in settings {
            match key.as_str() {
                "noGRPCHeader" => {
                    no_grpc_header = value
                        .as_bool()
                        .ok_or(LinkError::UnsupportedOption("xhttp extra"))?;
                }
                // Only the sizes of packet-up and stream-up, and the
                // connection reuse of the client: nothing stream-one needs.
                "scMaxEachPostBytes" | "scMinPostsIntervalMs" | "scStreamUpServerSecs" | "xmux" => {
                }
                // The padding is fixed at what the server accepts.
                "xPaddingBytes" if value.as_str() == Some("100-1000") => {}
                _ => return Err(LinkError::UnsupportedOption("xhttp extra")),
            }
        }
    }
    let path = params.get("path").unwrap_or("");
    if path.len() > 512 || path.contains(['#', ' ', '\\']) || path.chars().any(char::is_control) {
        return Err(LinkError::UnsupportedOption("xhttp path"));
    }
    // Xray's path of an inbound always ends in a slash: its sessions are
    // placed in the path by default, and the path is then taken with one.
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
    };
    let mut route = if route.starts_with('/') {
        route.to_string()
    } else {
        format!("/{route}")
    };
    if !route.ends_with('/') {
        route.push('/');
    }
    let path = match query {
        Some(query) => format!("{route}?{query}"),
        None => route,
    };
    let host = params
        .get("host")
        .filter(|host| !host.is_empty())
        .map(str::to_string);
    if let Some(host) = &host {
        if host.len() > 255
            || host.contains(['/', '?', '#', ' '])
            || host.chars().any(char::is_control)
        {
            return Err(LinkError::UnsupportedOption("xhttp host"));
        }
    }
    Ok(Transport::Xhttp {
        path,
        host,
        no_grpc_header,
    })
}

/// The gRPC settings of a link: the service name, and the authority if the
/// link names one. Multi-mode and custom paths are not implemented.
fn grpc_transport(params: &Params) -> Result<Transport, LinkError> {
    match params.get("mode").unwrap_or("") {
        "" | "gun" => {}
        _ => return Err(LinkError::UnsupportedOption("grpc mode")),
    }
    let service_name = params.get("serviceName").unwrap_or("").to_string();
    let plain_name = service_name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if !plain_name || service_name.len() > 128 {
        return Err(LinkError::UnsupportedOption("serviceName"));
    }
    let authority = params
        .get("authority")
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string());
    if let Some(authority) = &authority {
        if authority.len() > 255
            || authority.contains(['/', '?', '#', ' '])
            || authority.chars().any(char::is_control)
        {
            return Err(LinkError::UnsupportedOption("authority"));
        }
    }
    Ok(Transport::Grpc {
        service_name,
        authority,
    })
}

/// The path and host of a WebSocket or HTTPUpgrade link.
fn upgrade_target(params: &Params) -> Result<(String, Option<String>), LinkError> {
    let path = params.get("path").unwrap_or("/").trim();
    if path.len() > 512 || path.contains(['#', ' ', '\\']) || path.chars().any(char::is_control) {
        return Err(LinkError::UnsupportedOption("path"));
    }
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    // Several hosts may be listed; the first is the one asked for.
    let host = params
        .get("host")
        .and_then(|host| host.split(',').map(str::trim).find(|h| !h.is_empty()))
        .map(str::to_string);
    if let Some(host) = &host {
        if host.len() > 255
            || host.contains(['/', '?', '#', ' '])
            || host.chars().any(char::is_control)
        {
            return Err(LinkError::UnsupportedOption("host"));
        }
    }
    Ok((path, host))
}

/// Xray's final masks (`fm`, a JSON object) that a client may leave out:
/// they change only how this side's packets look on the way (splitting the
/// TLS hello, noise before UDP data), and the server takes the connection
/// without them. Leaving them out only loses that disguise.
const CLIENT_SIDE_MASKS: &[&str] = &["fragment", "noise", "udphop", "filter", "realm"];

/// Accepts the final mask of a link if the server can be reached without
/// it. A mask the server expects as well (`header-custom`, `sudoku`,
/// `salamander` ...) would leave a key that is added but never connects.
/// Text that is not JSON is left to the client that wrote it, as before.
fn check_final_mask(mask: &str) -> Result<(), LinkError> {
    let value = serde_json::from_str::<serde_json::Value>(mask)
        .map_err(|_| LinkError::UnsupportedOption("fm"))?;
    for layer in ["tcp", "udp"] {
        let Some(list) = value.get(layer).and_then(|v| v.as_array()) else {
            continue;
        };
        for item in list {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if !kind.is_empty() && !CLIENT_SIDE_MASKS.contains(&kind) {
                return Err(LinkError::UnsupportedOption("fm"));
            }
        }
    }
    Ok(())
}

/// A link with the same meaning as `config` (for export). The name is not
/// part of it.
pub fn format(config: &VlessConfig) -> String {
    let id = format_id(&config.id);
    let host = if config.host.contains(':') {
        format!("[{}]", config.host)
    } else {
        config.host.clone()
    };
    let mut query = vec!["encryption=none".to_string()];
    match &config.transport {
        Transport::Tcp => query.push("type=tcp".into()),
        Transport::Grpc {
            service_name,
            authority,
        } => {
            query.push("type=grpc".into());
            query.push(format!("serviceName={}", encode(service_name)));
            if let Some(authority) = authority {
                query.push(format!("authority={}", encode(authority)));
            }
        }
        Transport::Xhttp {
            path,
            host,
            no_grpc_header,
        } => {
            query.push("type=xhttp".into());
            query.push("mode=stream-one".into());
            query.push(format!("path={}", encode(path)));
            if let Some(host) = host {
                query.push(format!("host={}", encode(host)));
            }
            if *no_grpc_header {
                query.push(format!("extra={}", encode(r#"{"noGRPCHeader":true}"#)));
            }
        }
        Transport::Ws { path, host } | Transport::HttpUpgrade { path, host } => {
            let kind = if matches!(config.transport, Transport::Ws { .. }) {
                "ws"
            } else {
                "httpupgrade"
            };
            query.push(format!("type={kind}"));
            query.push(format!("path={}", encode(path)));
            if let Some(host) = host {
                query.push(format!("host={}", encode(host)));
            }
        }
    }
    match &config.security {
        Security::None => query.push("security=none".into()),
        Security::Tls {
            server_name,
            alpn,
            allow_insecure,
        } => {
            query.push("security=tls".into());
            query.push(format!("sni={}", encode(server_name)));
            if !alpn.is_empty() {
                query.push(format!("alpn={}", encode(&alpn.join(","))));
            }
            if *allow_insecure {
                query.push("allowInsecure=1".into());
            }
        }
        Security::Reality {
            server_name,
            public_key,
            short_id,
        } => {
            query.push("security=reality".into());
            query.push(format!("sni={}", encode(server_name)));
            query.push(format!(
                "pbk={}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(public_key)
            ));
            // Each of the 8 bytes becomes exactly 2 hex digits, so
            // trimming trailing "00" pairs always leaves an even number
            // of them - whole bytes only, as `decode_short_id` requires.
            let sid: String = short_id.iter().map(|byte| format!("{byte:02x}")).collect();
            let sid = sid.trim_end_matches("00");
            query.push(format!("sid={sid}"));
        }
    }
    if config.flow == Flow::Vision {
        query.push(format!("flow={}", config.flow.as_str()));
    }
    format!("vless://{id}@{host}:{}?{}", config.port, query.join("&"))
}

/// The id as servers and other clients write it.
pub fn format_id(id: &[u8; 16]) -> String {
    let hex: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The user id of a link: a UUID, or - as the reference implementation
/// allows - any short text, which stands for the UUID derived from it.
fn parse_id(text: &str) -> Result<[u8; 16], LinkError> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Err(LinkError::MissingId);
    }
    if !(32..=36).contains(&bytes.len()) {
        if bytes.len() > 30 {
            return Err(LinkError::BadId);
        }
        // SHA-1 over sixteen zero bytes and the text, marked as a
        // name-based (version 5) UUID.
        let mut input = zeroize::Zeroizing::new(vec![0u8; 16]);
        input.extend_from_slice(bytes);
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &input);
        let mut id = [0u8; 16];
        id.copy_from_slice(&digest.as_ref()[..16]);
        id[6] = (id[6] & 0x0f) | 0x50;
        id[8] = (id[8] & 0x3f) | 0x80;
        return Ok(id);
    }
    let mut id = zeroize::Zeroizing::new([0u8; 16]);
    let mut digit_count = 0usize;
    let mut high = 0u8;
    for (index, &byte) in bytes.iter().enumerate() {
        if bytes.len() == 36 && matches!(index, 8 | 13 | 18 | 23) {
            if byte != b'-' {
                return Err(LinkError::BadId);
            }
            continue;
        }
        let nibble = hex_value(byte).ok_or(LinkError::BadId)?;
        if digit_count.is_multiple_of(2) {
            high = nibble;
        } else {
            id[digit_count / 2] = (high << 4) | nibble;
        }
        digit_count += 1;
    }
    if digit_count != 32 {
        return Err(LinkError::BadId);
    }
    Ok(*id)
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

fn split_endpoint(endpoint: &str) -> Result<(String, u16), LinkError> {
    let (host, port) = if let Some(rest) = endpoint.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or(LinkError::BadHost)?;
        (host, after.strip_prefix(':').ok_or(LinkError::BadPort)?)
    } else {
        let (host, port) = endpoint.rsplit_once(':').ok_or(LinkError::BadPort)?;
        if host.contains(':') {
            return Err(LinkError::BadHost);
        }
        (host, port)
    };
    if host.is_empty() {
        return Err(LinkError::BadHost);
    }
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(LinkError::BadPort);
    }
    let port: u16 = port.parse().map_err(|_| LinkError::BadPort)?;
    if port == 0 {
        return Err(LinkError::BadPort);
    }
    Ok((decode(host), port))
}

/// A name TLS can carry: a DNS name (no address literal, no port, nothing
/// that is not a letter, a digit, a dot or a hyphen).
fn valid_server_name(name: &str) -> Result<String, LinkError> {
    let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
    let well_formed = !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        });
    if !well_formed || name.parse::<std::net::IpAddr>().is_ok() {
        return Err(LinkError::BadServerName);
    }
    Ok(name)
}

/// The REALITY public key: 32 bytes in URL-safe base64, with or without
/// padding (the standard alphabet is accepted too).
fn decode_public_key(text: &str) -> Option<[u8; 32]> {
    let text = text.trim().trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(text))
        .ok()?;
    bytes.try_into().ok()
}

/// The REALITY short id: up to sixteen hexadecimal digits, an even number
/// of them; shorter ids are followed by zero bytes.
fn decode_short_id(text: &str) -> Result<[u8; 8], LinkError> {
    let digits = text.trim().as_bytes();
    if digits.len() > 16 || !digits.len().is_multiple_of(2) {
        return Err(LinkError::BadShortId);
    }
    let mut id = [0u8; 8];
    for (index, pair) in digits.chunks(2).enumerate() {
        let high = hex_value(pair[0]).ok_or(LinkError::BadShortId)?;
        let low = hex_value(pair[1]).ok_or(LinkError::BadShortId)?;
        id[index] = high << 4 | low;
    }
    Ok(id)
}

/// The query of a link: `key=value` pairs, percent-decoded. The first
/// occurrence of a key counts.
struct Params(Vec<(String, String)>);

impl Params {
    fn parse(query: &str) -> Params {
        Params(
            query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .take(64)
                .map(|pair| match pair.split_once('=') {
                    Some((key, value)) => (decode(key), decode(value)),
                    None => (decode(pair), String::new()),
                })
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn get_ignore_ascii_case(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }
}

/// Percent-decoding; `+` is left as it is (it occurs in base64 values).
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b',') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn shorten(text: &str) -> String {
    text.chars().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const PBK: &str = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";

    fn reality_link() -> String {
        format!("vless://{ID}@203.0.113.7:443?type=tcp&security=reality&pbk={PBK}&fp=chrome&sni=www.example.com&sid=6ba85179e30d4fc2&spx=%2F&flow=xtls-rprx-vision#Frankfurt%20%231")
    }

    #[test]
    fn a_reality_link_with_vision() {
        let config = parse(&reality_link(), false).unwrap();
        assert_eq!(format_id(&config.id), ID);
        assert_eq!(config.host, "203.0.113.7");
        assert_eq!(config.port, 443);
        assert_eq!(config.flow, Flow::Vision);
        assert_eq!(config.name, "Frankfurt #1");
        let Security::Reality {
            server_name,
            public_key,
            short_id,
        } = &config.security
        else {
            panic!("not REALITY: {:?}", config.security);
        };
        assert_eq!(server_name, "www.example.com");
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(public_key),
            PBK
        );
        assert_eq!(short_id, &[0x6b, 0xa8, 0x51, 0x79, 0xe3, 0x0d, 0x4f, 0xc2]);
        assert_eq!(config.summary(), "REALITY + Vision");
        assert_eq!(config.server_name(), Some("www.example.com"));
    }

    #[test]
    fn a_tls_link_takes_the_server_name_from_the_host() {
        let config = parse(
            &format!("VLESS://{ID}@vpn.example.org:8443?security=tls&alpn=h2%2Chttp%2F1.1"),
            false,
        )
        .unwrap();
        assert_eq!(config.host, "vpn.example.org");
        assert_eq!(config.port, 8443);
        assert_eq!(config.flow, Flow::Plain);
        assert_eq!(
            config.security,
            Security::Tls {
                server_name: "vpn.example.org".into(),
                alpn: vec!["h2".into(), "http/1.1".into()],
                allow_insecure: false,
            }
        );
        assert_eq!(config.summary(), "TLS");
        assert_eq!(config.name, "");
    }

    #[test]
    fn a_tls_link_to_an_address_is_verified_against_the_address() {
        let config = parse(
            &format!("vless://{ID}@198.51.100.1:443?security=tls"),
            false,
        )
        .unwrap();
        assert_eq!(config.server_name(), Some("198.51.100.1"));
        // A name given for an address is still what the server is asked for.
        let config = parse(
            &format!("vless://{ID}@198.51.100.1:443?security=tls&sni=vpn.example.org"),
            false,
        )
        .unwrap();
        assert_eq!(config.server_name(), Some("vpn.example.org"));
    }

    #[test]
    fn a_tls_link_behind_a_cdn_is_verified_against_the_site_it_asks_for() {
        // No sni, an address of the CDN, the site in `host`: the site is
        // the name, as v2rayN and v2rayNG read the link.
        for kind in ["ws", "httpupgrade"] {
            let config = parse(
                &format!(
                    "vless://{ID}@104.16.1.1:443?type={kind}&security=tls&host=site.example%2Cother.example&path=%2Fws"
                ),
                false,
            )
            .unwrap();
            assert_eq!(config.server_name(), Some("site.example"), "{kind}");
        }
        // A name given is kept; a plain TCP link has no such site.
        let config = parse(
            &format!("vless://{ID}@104.16.1.1:443?type=ws&security=tls&sni=named.example&host=site.example"),
            false,
        )
        .unwrap();
        assert_eq!(config.server_name(), Some("named.example"));
        let config = parse(
            &format!("vless://{ID}@104.16.1.1:443?type=tcp&security=tls&host=site.example"),
            false,
        )
        .unwrap();
        assert_eq!(config.server_name(), Some("104.16.1.1"));
    }

    #[test]
    fn a_link_without_security_is_plain() {
        let config = parse(&format!("vless://{ID}@[2001:db8::1]:1080"), false).unwrap();
        assert_eq!(config.host, "2001:db8::1");
        assert_eq!(config.security, Security::None);
        assert_eq!(config.summary(), "no encryption");
        assert_eq!(config.server_name(), None);
    }

    #[test]
    fn short_ids_may_be_short_or_empty() {
        for (sid, expected) in [
            ("", [0u8; 8]),
            ("ab", [0xab, 0, 0, 0, 0, 0, 0, 0]),
            (
                "0123456789abcdef",
                [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef],
            ),
        ] {
            let link = format!(
                "vless://{ID}@198.51.100.1:443?security=reality&pbk={PBK}&sni=a.example&sid={sid}"
            );
            let cfg = parse(&link, false).unwrap();
            let Security::Reality { short_id, .. } = &cfg.security else {
                panic!();
            };
            assert_eq!(*short_id, expected, "{sid}");
        }
        for sid in ["abc", "zz", "0123456789abcdef00"] {
            let link = format!(
                "vless://{ID}@198.51.100.1:443?security=reality&pbk={PBK}&sni=a.example&sid={sid}"
            );
            assert_eq!(parse(&link, false), Err(LinkError::BadShortId), "{sid}");
        }
    }

    #[test]
    fn a_text_id_stands_for_the_uuid_derived_from_it() {
        // The reference implementation maps the text "example" to this id.
        let config = parse("vless://example@198.51.100.1:443", false).unwrap();
        assert_eq!(
            format_id(&config.id),
            "feb54431-301b-52bb-a6dd-e1e93e81bb9e"
        );
        // And ids are accepted without dashes.
        let plain = ID.replace('-', "");
        let config = parse(&format!("vless://{plain}@198.51.100.1:443"), false).unwrap();
        assert_eq!(format_id(&config.id), ID);
    }

    #[test]
    fn an_xhttp_link_under_reality_is_accepted_and_round_trips() {
        let link = format!(
            "vless://{ID}@198.51.100.1:443?type=xhttp&path=%2Fxhttp&host=cdn.example&mode=auto&security=reality&pbk={PBK}&sid=6ba85179e30d4fc2&sni=www.example.com#xhttp"
        );
        let config = parse(&link, false).unwrap();
        assert_eq!(
            config.transport,
            Transport::Xhttp {
                path: "/xhttp/".into(),
                host: Some("cdn.example".into()),
                no_grpc_header: false,
            }
        );
        assert_eq!(config.summary(), "REALITY + XHTTP");
        let again = parse(&format(&config), false).unwrap();
        assert_eq!(again.transport, config.transport);
    }

    #[test]
    fn an_xhttp_link_over_tls_in_auto_mode_is_sent_as_stream_one() {
        // A subscription panel's key: XHTTP over TLS, mode auto (the default).
        let link = format!(
            "vless://{ID}@198.51.100.1:443?type=xhttp&path=%2Fxhttp&mode=auto&security=tls&sni=a.example&alpn=h2&fp=firefox"
        );
        let config = parse(&link, false).unwrap();
        assert!(matches!(config.security, Security::Tls { .. }));
        assert!(matches!(config.transport, Transport::Xhttp { .. }));
        // Without a mode, the link means auto.
        let no_mode = parse(
            &format!(
                "vless://{ID}@198.51.100.1:443?type=xhttp&path=%2Fxhttp&security=tls&sni=a.example"
            ),
            false,
        )
        .unwrap();
        assert_eq!(no_mode.transport, config.transport);
    }

    #[test]
    fn xhttp_settings_this_build_does_not_do_are_refused() {
        let base = format!("vless://{ID}@198.51.100.1:443?type=xhttp&security=reality&pbk={PBK}&sid=6ba85179e30d4fc2&sni=www.example.com");
        // Packet-up is not implemented, under TLS as under REALITY.
        assert_eq!(
            parse(
                &format!("vless://{ID}@198.51.100.1:443?type=xhttp&security=tls&sni=a.example&mode=packet-up"),
                false
            ),
            Err(LinkError::UnsupportedOption("xhttp mode"))
        );
        // Without any outer security there is no HTTP/2 to run it in.
        assert_eq!(
            parse(
                &format!("vless://{ID}@198.51.100.1:443?type=xhttp&path=%2Fx"),
                false
            ),
            Err(LinkError::UnsupportedOption("xhttp without TLS or REALITY"))
        );
        assert_eq!(
            parse(&format!("{base}&mode=stream-up"), false),
            Err(LinkError::UnsupportedOption("xhttp mode"))
        );
        assert_eq!(
            parse(
                &format!("{base}&extra=%7B%22downloadSettings%22%3A%7B%7D%7D"),
                false
            ),
            Err(LinkError::UnsupportedOption("xhttp extra"))
        );
        // The extra settings that do not change stream-one are accepted.
        assert!(parse(
            &format!("{base}&mode=stream-one&extra=%7B%22noGRPCHeader%22%3Atrue%2C%22xPaddingBytes%22%3A%22100-1000%22%7D"),
            false
        )
        .is_ok());
        // Client-side fragmentation hint `fm` (Happ/panels) is accepted.
        assert!(parse(&format!("{base}&fm=%7B%22tcp%22%3A%5B%5D%7D"), false).is_ok());
    }

    #[test]
    fn a_grpc_link_names_its_service_and_round_trips() {
        let link = format!(
            "vless://{ID}@198.51.100.1:443?type=grpc&serviceName=GunService&security=reality&pbk={PBK}&sid=6ba85179e30d4fc2&sni=www.example.com#belgium"
        );
        let config = parse(&link, false).unwrap();
        assert_eq!(
            config.transport,
            Transport::Grpc {
                service_name: "GunService".into(),
                authority: None,
            }
        );
        assert_eq!(config.summary(), "REALITY + gRPC");
        let again = parse(&format(&config), false).unwrap();
        assert_eq!(again.transport, config.transport);
        assert_eq!(again.security, config.security);
    }

    #[test]
    fn grpc_options_this_build_does_not_do_are_refused() {
        let base = format!("vless://{ID}@198.51.100.1:443?type=grpc&security=reality&pbk={PBK}&sid=6ba85179e30d4fc2&sni=www.example.com");
        assert_eq!(
            parse(&format!("{base}&mode=multi"), false),
            Err(LinkError::UnsupportedOption("grpc mode"))
        );
        assert_eq!(
            parse(&format!("{base}&serviceName=a%2Fb"), false),
            Err(LinkError::UnsupportedOption("serviceName"))
        );
        assert_eq!(
            parse(
                &format!("{base}&flow=xtls-rprx-vision&serviceName=GunService"),
                false
            ),
            Err(LinkError::UnsupportedOption("flow with this transport"))
        );
    }

    #[test]
    fn unsupported_variants_are_refused_by_name() {
        let base = format!("vless://{ID}@198.51.100.1:443");
        for (query, expected) in [
            (
                "type=kcp&security=tls",
                LinkError::UnsupportedTransport("kcp".into()),
            ),
            (
                "security=tls&fm=%7B%22tcp%22%3A%5B%7B%22type%22%3A%22sudoku%22%7D%5D%7D",
                LinkError::UnsupportedOption("fm"),
            ),
            (
                "security=xtls",
                LinkError::UnsupportedSecurity("xtls".into()),
            ),
            (
                "flow=xtls-rprx-direct&security=tls",
                LinkError::UnsupportedFlow("xtls-rprx-direct".into()),
            ),
            (
                "encryption=mlkem768x25519plus.native.0rtt.abc",
                LinkError::UnsupportedEncryption("mlkem768x25519plus.native.0rtt.a".into()),
            ),
            (
                "headerType=http",
                LinkError::UnsupportedOption("headerType"),
            ),
            (
                "security=tls&ech=AEX%2B",
                LinkError::UnsupportedOption("ech"),
            ),
            (
                "security=tls&pcs=abcdef",
                LinkError::UnsupportedOption("pcs"),
            ),
            ("flow=xtls-rprx-vision", LinkError::VisionWithoutTls),
            ("security=reality&sni=a.example", LinkError::BadPublicKey),
            (
                "security=reality&sni=a.example&pbk=short",
                LinkError::BadPublicKey,
            ),
        ] {
            assert_eq!(
                parse(&format!("{base}?{query}"), false),
                Err(expected),
                "{query}"
            );
        }
        let with_key = format!("{base}?security=reality&pbk={PBK}");
        assert_eq!(parse(&with_key, false), Err(LinkError::MissingServerName));
        assert_eq!(
            parse(&format!("{with_key}&sni=a.example&pqv=abcd"), false),
            Err(LinkError::UnsupportedOption("pqv"))
        );
        assert_eq!(
            parse(&format!("{with_key}&sni=203.0.113.9"), false),
            Err(LinkError::BadServerName)
        );
    }

    #[test]
    fn a_link_that_disables_verification_needs_consent() {
        let link = format!("vless://{ID}@vpn.example.org:443?security=tls&allowInsecure=1");
        assert_eq!(parse(&link, false), Err(LinkError::InsecureNeedsConsent));
        let config = parse(&link, true).unwrap();
        assert_eq!(config.summary(), "TLS, certificate not verified");
        assert!(matches!(
            config.security,
            Security::Tls {
                allow_insecure: true,
                ..
            }
        ));
        // Consent given for a link that does not ask for it changes nothing.
        let strict = format!("vless://{ID}@vpn.example.org:443?security=tls&allowInsecure=0");
        assert!(matches!(
            parse(&strict, true).unwrap().security,
            Security::Tls {
                allow_insecure: false,
                ..
            }
        ));
    }

    #[test]
    fn malformed_links() {
        for (link, expected) in [
            ("https://example.com", LinkError::NotVless),
            ("vless://198.51.100.1:443", LinkError::MissingId),
            ("vless://@198.51.100.1:443", LinkError::MissingId),
            (
                "vless://not-a-uuid-not-a-uuid-not-a-uuid-not-a-uuid@h.example:443",
                LinkError::BadId,
            ),
            (
                "vless://b831381d+6324-4d53-ad4f-8cda48b30811@h.example:443",
                LinkError::BadId,
            ),
            (
                "vless://b831381d-63244d53-ad4f-8cda-48b30811@h.example:443",
                LinkError::BadId,
            ),
            (
                "vless://b831381d-6324-4d53-ad4f-8cda48b30811@h.example",
                LinkError::BadPort,
            ),
            (
                "vless://b831381d-6324-4d53-ad4f-8cda48b30811@h.example:0",
                LinkError::BadPort,
            ),
            (
                "vless://b831381d-6324-4d53-ad4f-8cda48b30811@h.example:70000",
                LinkError::BadPort,
            ),
            (
                "vless://b831381d-6324-4d53-ad4f-8cda48b30811@:443",
                LinkError::BadHost,
            ),
            (
                "vless://b831381d-6324-4d53-ad4f-8cda48b30811@bad host:443",
                LinkError::BadHost,
            ),
        ] {
            assert_eq!(parse(link, false), Err(expected), "{link}");
        }
        let long = format!(
            "vless://{ID}@h.example:443?x={}",
            "a".repeat(MAX_LINK_BYTES)
        );
        assert_eq!(parse(&long, false), Err(LinkError::TooLong));
    }

    #[test]
    fn a_formatted_link_parses_back_to_the_same_configuration() {
        for link in [
            reality_link(),
            format!("vless://{ID}@vpn.example.org:8443?security=tls&alpn=h2,http/1.1&flow=xtls-rprx-vision"),
            format!("vless://{ID}@[2001:db8::1]:1080"),
            format!("vless://{ID}@198.51.100.1:443?security=reality&pbk={PBK}&sni=a.example&sid=ab"),
            format!("vless://{ID}@198.51.100.1:443?security=reality&pbk={PBK}&sni=a.example"),
        ] {
            let mut config = parse(&link, false).unwrap();
            config.name.clear();
            let again = parse(&format(&config), false).unwrap();
            assert_eq!(again, config, "{link}");
        }
        let insecure = parse(
            &format!("vless://{ID}@vpn.example.org:443?security=tls&insecure=1"),
            true,
        )
        .unwrap();
        // The exported link still says that verification is off.
        assert_eq!(
            parse(&format(&insecure), false),
            Err(LinkError::InsecureNeedsConsent)
        );
    }

    #[test]
    fn nothing_secret_is_printed() {
        let config = parse(&reality_link(), false).unwrap();
        let printed = format!("{config:?}");
        assert!(!printed.contains("b831381d"), "{printed}");
        assert!(!printed.contains(PBK), "{printed}");
        assert!(!printed.contains("6ba85179"), "{printed}");
        assert!(printed.contains("203.0.113.7"));
    }

    #[test]
    fn links_are_told_from_other_text() {
        assert!(looks_like_link("  vless://x@y:1"));
        assert!(looks_like_link("VLESS://x@y:1"));
        assert!(!looks_like_link("198.51.100.1:8080"));
        assert!(!looks_like_link("vless:/x"));
        assert!(!looks_like_link(""));
    }

    #[test]
    fn websocket_and_httpupgrade_links() {
        let id = "b831381d-6324-4d53-ad4f-8cda48b30811";
        let config = parse(
            &format!("vless://{id}@cdn.example:443?type=ws&security=tls&path=%2Fvless%3Fed%3D2048&host=a.example%2Cb.example#W"),
            false,
        )
        .unwrap();
        assert_eq!(
            config.transport,
            Transport::Ws {
                path: "/vless?ed=2048".into(),
                host: Some("a.example".into())
            }
        );
        assert_eq!(config.summary(), "TLS + WebSocket");
        // Written out and read again: the same server.
        let again = parse(&format(&config), false).unwrap();
        assert_eq!(again.transport, config.transport);

        let upgrade = parse(
            &format!("vless://{id}@cdn.example:80?type=httpupgrade&path=up"),
            false,
        )
        .unwrap();
        assert_eq!(
            upgrade.transport,
            Transport::HttpUpgrade {
                path: "/up".into(),
                host: None
            }
        );
    }

    #[test]
    fn final_masks_the_server_does_not_need_are_accepted() {
        let id = "b831381d-6324-4d53-ad4f-8cda48b30811";
        let base = format!("vless://{id}@a.example:443?security=tls");
        for mask in [
            r#"{"tcp":[{"type":"fragment","settings":{"packets":"tlshello"}}]}"#,
            r#"{"udp":[{"type":"noise"}],"quicParams":{}}"#,
        ] {
            let link = format!("{base}&fm={}", encode(mask));
            assert!(parse(&link, false).is_ok(), "{mask}");
        }
        let bad_fm = format!("{base}&fm={}", encode("not json at all"));
        assert_eq!(
            parse(&bad_fm, false),
            Err(LinkError::UnsupportedOption("fm"))
        );
    }

    #[test]
    fn xhttp_and_grpc_reject_crlf_at_import() {
        let id = "b831381d-6324-4d53-ad4f-8cda48b30811";
        let xhttp_path =
            format!("vless://{id}@a.example:443?security=tls&type=xhttp&path=%2Fok%0d%0aX:1");
        assert_eq!(
            parse(&xhttp_path, false),
            Err(LinkError::UnsupportedOption("xhttp path"))
        );
        let xhttp_host =
            format!("vless://{id}@a.example:443?security=tls&type=xhttp&host=a.example%0d%0aX:1");
        assert_eq!(
            parse(&xhttp_host, false),
            Err(LinkError::UnsupportedOption("xhttp host"))
        );
        let grpc_auth = format!("vless://{id}@a.example:443?security=tls&type=grpc&serviceName=Tun&authority=a.example%0aX:1");
        assert_eq!(
            parse(&grpc_auth, false),
            Err(LinkError::UnsupportedOption("authority"))
        );
        let ws_nul = format!("vless://{id}@a.example:443?security=tls&type=ws&path=%2Fok%00bad");
        assert_eq!(
            parse(&ws_nul, false),
            Err(LinkError::UnsupportedOption("path"))
        );
        let ws_host_tab =
            format!("vless://{id}@a.example:443?security=tls&type=ws&host=a.example%09evil");
        assert_eq!(
            parse(&ws_host_tab, false),
            Err(LinkError::UnsupportedOption("host"))
        );
        assert_eq!(
            parse(&format!("vless://{id}@a.example:+443"), false),
            Err(LinkError::BadPort)
        );
        assert_eq!(
            parse(&format!("vless://{id}@2001:db8::1:443"), false),
            Err(LinkError::BadHost)
        );
    }

    #[test]
    fn a_reality_link_without_a_name_borrows_its_host() {
        let id = "b831381d-6324-4d53-ad4f-8cda48b30811";
        let pbk = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";
        let named = parse(
            &format!("vless://{id}@www.example.com:443?security=reality&pbk={pbk}&sid=6ba85179"),
            false,
        )
        .unwrap();
        assert_eq!(named.server_name(), Some("www.example.com"));
        // An address names no site: still refused.
        assert_eq!(
            parse(
                &format!("vless://{id}@198.51.100.1:443?security=reality&pbk={pbk}"),
                false
            ),
            Err(LinkError::MissingServerName)
        );
    }

    #[test]
    fn security_flags_match_case_insensitively_and_uuid_rejects_bad_dashes() {
        let id = "b831381d-6324-4d53-ad4f-8cda48b30811";
        let compact = "b831381d63244d53ad4f8cda48b30811";
        assert_eq!(parse_id(id), parse_id(compact));
        assert_eq!(
            parse_id("b831381d-63244d53-ad4f-8cda48b30811"),
            Err(LinkError::BadId)
        );
        assert_eq!(
            parse_id("b831381d-6324-4d53-ad4f-8cda48b3081-"),
            Err(LinkError::BadId)
        );
        assert_eq!(
            parse(
                &format!("vless://{id}@a.example:443?security=tls&INSECURE=1"),
                false
            ),
            Err(LinkError::InsecureNeedsConsent)
        );
        assert_eq!(
            parse(
                &format!("vless://{id}@a.example:443?security=tls&allowInsecure=0&ALLOWINSECURE=1"),
                false
            ),
            Err(LinkError::InsecureNeedsConsent)
        );
        assert_eq!(
            parse(
                &format!("vless://{id}@a.example:443?security=tls&ECH=abc"),
                false
            ),
            Err(LinkError::UnsupportedOption("ech"))
        );
    }
}
