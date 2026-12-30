//! The forms a VPN subscription comes in, turned into one list of share
//! links (one `scheme://...` per line) that [`super::keys`] reads.
//!
//! Panels (Remnawave, Marzban, 3x-ui, Marzneshin ...) answer each client in
//! the form it understands, chosen by its `User-Agent`:
//!
//! - links, one per line, plain or in base64 (either alphabet, padded or
//!   not, wrapped or not) - v2rayN, v2rayNG, Happ, Streisand;
//! - Xray JSON: one configuration (`{"outbounds": [...]}`), a list of them
//!   (`[{"remarks": .., "outbounds": [..]}, ..]`, what Happ and Streisand
//!   get), or a bare list of outbounds;
//! - sing-box JSON (`{"outbounds": [{"type": "vless", "server": ..}]}`);
//! - Clash / Mihomo YAML (`proxies:` in block or flow style).
//!
//! Servers of a protocol this browser has no client for are kept as a line
//! `<protocol>://unsupported#<name>`, so that the user is told about them.
//! Lines of the list that start with `#` are comments (Happ puts the
//! subscription's title and traffic there).

use base64::Engine;
use serde_json::{Map, Value};

/// The list of links in `text`, whatever form it came in; `None` when it is
/// none of them (an HTML page, a notice, an empty answer).
pub fn links(text: &str) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() || text.starts_with('<') {
        return None;
    }
    if text.starts_with('{') || text.starts_with('[') {
        return json_links(text);
    }
    if has_link_line(text) {
        return Some(text.to_string());
    }
    if let Some(found) = yaml_links(text) {
        return Some(found);
    }
    let inner = zeroize::Zeroizing::new(decode_base64(text)?);
    let inner = inner.trim_start_matches('\u{feff}').trim();
    if inner.starts_with('{') || inner.starts_with('[') {
        return json_links(inner);
    }
    if has_link_line(inner) {
        return Some(inner.to_string());
    }
    yaml_links(inner)
}

/// A provider-declared Xray group. Member links may contain credentials;
/// use them only to resolve members during import, not as UI data or logs.
pub struct XrayPool {
    pub remarks: String,
    pub tag: String,
    pub members: Vec<String>,
}

/// A provider group in transit inside Rust. Do not send the fingerprints
/// to the page or store them on disk; resolve them to the subscription's IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedXrayPool {
    pub remarks: String,
    pub tag: String,
    pub routes: Vec<[u8; 32]>,
}

pub fn route_fingerprint(canonical: &str) -> [u8; 32] {
    // Display aliases are outside VLESS canonical links and in the fragment
    // for Hysteria2. Neither identifies the actual transport.
    let route = canonical
        .split_once('#')
        .map_or(canonical, |(route, _)| route);
    let digest = ring::digest::digest(&ring::digest::SHA256, route.as_bytes());
    let mut bytes = [0; 32];
    bytes.copy_from_slice(digest.as_ref());
    bytes
}

pub fn observed_xray_pools(text: &str) -> Option<Vec<ObservedXrayPool>> {
    let pools = xray_pools(text);
    if pools.is_empty() {
        return None;
    }
    let mut identities = std::collections::HashSet::new();
    let mut observed = Vec::new();
    for XrayPool {
        remarks,
        tag,
        members,
    } in pools
    {
        if !identities.insert((remarks.clone(), tag.clone())) {
            // Ambiguous labels are not enough to replace the saved memberships.
            return None;
        }
        let mut routes = Vec::new();
        for member in members {
            let member = zeroize::Zeroizing::new(member);
            for entry in super::keys::read(&member, true) {
                if let Ok(key) = entry.outcome {
                    let link = zeroize::Zeroizing::new(key.link());
                    routes.push(route_fingerprint(&link));
                }
            }
        }
        routes.sort_unstable();
        routes.dedup();
        if !routes.is_empty() {
            observed.push(ObservedXrayPool {
                remarks,
                tag,
                routes,
            });
        }
    }
    (!observed.is_empty()).then_some(observed)
}

/// Reads the groups separately from the legacy flat list, preserving a
/// server's membership in two pools even when its endpoint is deduplicated.
pub fn xray_pools(text: &str) -> Vec<XrayPool> {
    const MAX_POOLS: usize = 64;
    const MAX_SELECTORS: usize = 128;
    if text.len() > super::keys::MAX_TEXT_BYTES {
        return Vec::new();
    }
    let text = text.trim_start_matches('\u{feff}').trim();
    let decoded;
    let text = if text.starts_with(['{', '[']) {
        text
    } else if text.contains(':') {
        // Plain links and YAML cannot be base64-encoded JSON.
        return Vec::new();
    } else if let Some(value) = decode_base64(text) {
        decoded = zeroize::Zeroizing::new(value);
        decoded.trim_start_matches('\u{feff}').trim()
    } else {
        return Vec::new();
    };
    let mut configs = Vec::new();
    for document in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        let Ok(value) = document else {
            return Vec::new();
        };
        match value {
            Value::Array(items) => configs.extend(items),
            other => configs.push(other),
        }
    }
    let mut pools = Vec::new();
    let mut total_members = 0;
    for config in configs {
        let Some(outbounds) = config.get("outbounds").and_then(Value::as_array) else {
            continue;
        };
        let Some(balancers) = config
            .pointer("/routing/balancers")
            .and_then(Value::as_array)
        else {
            continue;
        };
        let remarks = s(config.get("remarks")).trim();
        for balancer in balancers {
            let tag = s(balancer.get("tag")).trim();
            if tag.is_empty() || tag.len() > 160 || remarks.len() > 480 {
                continue;
            }
            let Some(selectors) = balancer.get("selector").and_then(Value::as_array) else {
                continue;
            };
            if selectors.len() > MAX_SELECTORS
                || outbounds.len() > super::keys::MAX_KEYS
                || pools.len() >= MAX_POOLS
            {
                return Vec::new();
            }
            let selects = |name: &str| {
                selectors
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|s| !s.is_empty() && name.starts_with(s))
            };
            let mut members = Vec::new();
            for outbound in outbounds {
                let protocol = s(outbound.get("protocol"));
                if matches!(protocol, "vless" | "hysteria" | "hysteria2")
                    && selects(s(outbound.get("tag")))
                {
                    outbound_link(outbound, "", &mut members);
                }
            }
            if !members.is_empty() {
                total_members += members.len();
                if total_members > super::keys::MAX_KEYS {
                    return Vec::new();
                }
                pools.push(XrayPool {
                    remarks: remarks.to_owned(),
                    tag: tag.to_owned(),
                    members,
                });
            }
        }
    }
    pools
}

/// What the body itself says about the subscription: Happ's comment lines
/// `#profile-title: ..` and `#subscription-userinfo: ..`, in the list or in
/// its base64.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BodyMeta {
    pub title: Option<String>,
    pub userinfo: Option<String>,
    /// `#profile-update-interval: <hours>` - how often the panel asks
    /// clients to fetch the list again.
    pub update_interval: Option<String>,
}

pub fn body_meta(text: &str) -> BodyMeta {
    let text = text.trim_start_matches('\u{feff}').trim();
    let decoded;
    let list = if has_link_line(text) || text.starts_with('#') {
        text
    } else {
        match decode_base64(text) {
            Some(inner) => {
                decoded = zeroize::Zeroizing::new(inner);
                decoded.as_str()
            }
            None => text,
        }
    };
    let mut meta = BodyMeta::default();
    for line in list.lines().take(64) {
        let Some(comment) = line.trim().strip_prefix('#') else {
            continue;
        };
        let Some((key, value)) = comment.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let key = key.trim();
        if key.eq_ignore_ascii_case("profile-title") && meta.title.is_none() {
            meta.title = Some(value.to_string());
        } else if key.eq_ignore_ascii_case("subscription-userinfo") && meta.userinfo.is_none() {
            meta.userinfo = Some(value.to_string());
        } else if key.eq_ignore_ascii_case("profile-update-interval")
            && meta.update_interval.is_none()
        {
            meta.update_interval = Some(value.to_string());
        }
    }
    meta
}

/// Does a line of `text` start with a share link (`vless://`, `hy2://`,
/// `ss://` ...)? Addresses of web pages are not share links.
pub fn has_link_line(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        let Some((scheme, rest)) = line.split_once("://") else {
            return false;
        };
        !rest.is_empty()
            && (2..=16).contains(&scheme.len())
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && !scheme.eq_ignore_ascii_case("http")
            && !scheme.eq_ignore_ascii_case("https")
    })
}

fn decode_base64(text: &str) -> Option<String> {
    let owned;
    let compact = if text.contains(char::is_whitespace) {
        owned = zeroize::Zeroizing::new(
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        );
        owned.as_str()
    } else {
        text
    };
    let compact = compact.trim_end_matches('=');
    if compact.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(compact)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(compact))
        .ok()?;
    String::from_utf8(bytes)
        .map_err(|err| {
            use zeroize::Zeroize;
            err.into_bytes().zeroize();
        })
        .ok()
}

// ------------------------------------------------------------------ links --

fn pct(raw: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn host_port(host: &str, port: u64) -> String {
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// A share link from its parts; empty values are left out.
fn link(
    scheme: &str,
    user: &str,
    host: &str,
    port: u64,
    params: &[(&str, String)],
    name: &str,
) -> String {
    let query = params
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", pct(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut out = format!("{scheme}://{}@{}", pct(user), host_port(host, port));
    if !query.is_empty() {
        out.push('?');
        out.push_str(&query);
    }
    if !name.is_empty() {
        out.push('#');
        out.push_str(&pct(name));
    }
    out
}

fn unsupported(protocol: &str, name: &str) -> String {
    let protocol: String = protocol
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    if name.is_empty() {
        format!("{protocol}://unsupported")
    } else {
        format!("{protocol}://unsupported#{}", pct(name))
    }
}

/// Outbounds that only route (no server): left out without a word.
fn is_routing_only(kind: &str) -> bool {
    [
        "freedom",
        "blackhole",
        "dns",
        "direct",
        "block",
        "selector",
        "urltest",
        "loopback",
    ]
    .iter()
    .any(|name| kind.eq_ignore_ascii_case(name))
}

// ------------------------------------------------------------------- JSON --

fn json_links(text: &str) -> Option<String> {
    let mut lines = Vec::new();
    // Some panels stream one complete configuration per line. Reject a
    // broken document as a whole instead of treating a prefix as a refresh.
    for document in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        let root = document.ok()?;
        let items = match &root {
            Value::Array(items) => items.as_slice(),
            Value::Object(_)
                if root.get("outbounds").is_none() && root.get("configs").is_some() =>
            {
                root["configs"].as_array()?.as_slice()
            }
            Value::Object(_) => std::slice::from_ref(&root),
            _ => return None,
        };
        for item in items {
            if lines.len() > super::keys::MAX_KEYS {
                // Keep validating any remaining NDJSON documents without
                // building extra links past the truncation sentinel.
                break;
            }
            if item.get("outbounds").is_some() {
                config_links(item, &mut lines);
            } else {
                outbound_link(item, "", &mut lines);
            }
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The servers of one configuration. Its `remarks` names them when the
/// outbounds have only generic tags ("proxy").
fn config_links(config: &Value, lines: &mut Vec<String>) {
    let Some(outbounds) = config.get("outbounds").and_then(Value::as_array) else {
        return;
    };
    let remarks = config.get("remarks").and_then(Value::as_str).unwrap_or("");
    let servers: Vec<&Value> = outbounds
        .iter()
        .filter(|ob| {
            let kind = ob
                .get("protocol")
                .or_else(|| ob.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            !kind.is_empty() && !is_routing_only(&kind)
        })
        .collect();
    // A full Xray configuration can include unrelated helper outbounds.
    // Selectors match tag prefixes, not just exact tags. Keep helpers as
    // individual links, without inheriting the country from remarks.
    let selectors: Vec<_> = config
        .pointer("/routing/balancers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| b.get("selector")?.as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let single = servers.len() == 1;
    for ob in servers {
        let tag = ob.get("tag").and_then(Value::as_str).unwrap_or("");
        let helper =
            !selectors.is_empty() && !selectors.iter().any(|prefix| tag.starts_with(prefix));
        let name = if remarks.is_empty() || helper {
            tag.to_string()
        } else if single || tag.is_empty() || tag == "proxy" {
            remarks.to_string()
        } else {
            format!("{remarks} {tag}")
        };
        outbound_link(ob, &name, lines);
    }
}

fn outbound_link(ob: &Value, name: &str, lines: &mut Vec<String>) {
    let name = if name.is_empty() {
        ob.get("tag").and_then(Value::as_str).unwrap_or("")
    } else {
        name
    };
    if let Some(protocol) = ob.get("protocol").and_then(Value::as_str) {
        if is_routing_only(protocol) {
            return;
        }
        if protocol.eq_ignore_ascii_case("vless") {
            xray_servers(ob, name, true, lines);
        } else if protocol.eq_ignore_ascii_case("hysteria")
            || protocol.eq_ignore_ascii_case("hysteria2")
            || protocol.eq_ignore_ascii_case("hy2")
        {
            xray_servers(ob, name, false, lines);
        } else {
            lines.push(unsupported(&protocol.to_ascii_lowercase(), name));
        }
    } else if let Some(kind) = ob.get("type").and_then(Value::as_str) {
        if is_routing_only(kind) {
            return;
        }
        if kind.eq_ignore_ascii_case("vless") {
            if let Some(line) = singbox_vless(ob, name) {
                lines.push(line);
            }
        } else if kind.eq_ignore_ascii_case("hysteria2") || kind.eq_ignore_ascii_case("hy2") {
            if let Some(line) = singbox_hysteria2(ob, name) {
                lines.push(line);
            }
        } else {
            lines.push(unsupported(&kind.to_ascii_lowercase(), name));
        }
    }
}

fn s(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

fn parse_port_str(raw: &str) -> Option<u64> {
    let p = raw.trim();
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    p.parse::<u64>().ok().filter(|p| (1..=65535).contains(p))
}

fn port_of(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(parse_port_str))
        .filter(|p| (1..=65535).contains(p))
}

// Xray accepts both a flat endpoint and arrays of servers and users.
// Keep one extra link for the importer's truncation notice. A large shared
// transport configuration must not be copied without a byte limit.
fn xray_servers(ob: &Value, name: &str, vless: bool, lines: &mut Vec<String>) {
    let Some(settings) = ob.get("settings") else {
        return;
    };
    let field = if vless { "vnext" } else { "servers" };
    let mut remaining = super::keys::MAX_TEXT_BYTES;
    for server in entries(settings, field) {
        let users = if vless {
            entries(server, "users")
        } else {
            std::slice::from_ref(server)
        };
        for user in users {
            if lines.len() > super::keys::MAX_KEYS {
                return;
            }
            let line = if vless {
                xray_vless(ob, name, server, user)
            } else {
                xray_hysteria(ob, name, server)
            };
            if let Some(line) = line {
                let Some(left) = remaining.checked_sub(line.len()) else {
                    return;
                };
                remaining = left;
                lines.push(line);
            }
        }
    }
}

fn entries<'a>(parent: &'a Value, field: &str) -> &'a [Value] {
    match parent.get(field) {
        Some(Value::Array(items)) if !items.is_empty() => items,
        _ => std::slice::from_ref(parent),
    }
}

fn xray_vless(ob: &Value, name: &str, server: &Value, user: &Value) -> Option<String> {
    let address = s(server.get("address"));
    let port = port_of(server.get("port"))?;
    let id = s(user.get("id"));
    if address.is_empty() || id.is_empty() {
        return None;
    }
    let mut params: Vec<(&str, String)> = Vec::new();
    params.push(("encryption", s(user.get("encryption")).to_string()));
    params.push(("flow", s(user.get("flow")).to_string()));
    let empty = Value::Object(Map::new());
    let stream = ob.get("streamSettings").unwrap_or(&empty);
    let network = match s(stream.get("network")) {
        "" | "raw" => "tcp",
        "splithttp" => "xhttp",
        other => other,
    };
    params.push(("type", network.to_string()));
    let security = match s(stream.get("security")) {
        "" => "none",
        other => other,
    };
    params.push(("security", security.to_string()));
    let is_reality = security == "reality";
    if let Some(tls) = stream.get("tlsSettings") {
        if !is_reality {
            params.push(("sni", s(tls.get("serverName")).to_string()));
            params.push(("fp", s(tls.get("fingerprint")).to_string()));
            params.push(("alpn", string_list(tls.get("alpn"))));
            if tls.get("allowInsecure").and_then(Value::as_bool) == Some(true) {
                params.push(("allowInsecure", "1".into()));
            }
        }
        for key in ["pqv", "pcs", "ech"] {
            let value = s(tls.get(key));
            if !value.is_empty() {
                params.push((key, value.to_string()));
            }
        }
    }
    if let Some(reality) = stream.get("realitySettings") {
        params.push(("sni", s(reality.get("serverName")).to_string()));
        params.push(("fp", s(reality.get("fingerprint")).to_string()));
        // Current Xray client configs also call the public key password.
        let public = s(reality.get("publicKey"));
        let public = if public.is_empty() {
            s(reality.get("password"))
        } else {
            public
        };
        params.push(("pbk", public.to_string()));
        params.push(("sid", s(reality.get("shortId")).to_string()));
        params.push(("spx", s(reality.get("spiderX")).to_string()));
        for key in ["pqv", "pcs", "ech"] {
            let value = s(reality.get(key));
            if !value.is_empty() {
                params.push((key, value.to_string()));
            }
        }
    }
    if let Some(grpc) = stream.get("grpcSettings") {
        params.push(("serviceName", s(grpc.get("serviceName")).to_string()));
        params.push(("authority", s(grpc.get("authority")).to_string()));
        if grpc.get("multiMode").and_then(Value::as_bool) == Some(true) {
            params.push(("mode", "multi".into()));
        }
    }
    for key in ["xhttpSettings", "splithttpSettings"] {
        if let Some(xhttp) = stream.get(key) {
            params.push(("path", s(xhttp.get("path")).to_string()));
            params.push(("host", s(xhttp.get("host")).to_string()));
            params.push(("mode", s(xhttp.get("mode")).to_string()));
            if let Some(extra) = xhttp.get("extra").filter(|e| e.is_object()) {
                params.push(("extra", extra.to_string()));
            }
        }
    }
    for key in ["wsSettings", "httpupgradeSettings"] {
        if let Some(ws) = stream.get(key) {
            params.push(("path", s(ws.get("path")).to_string()));
            params.push(("host", transport_host(ws, true)));
        }
    }
    if let Some(mask) = stream.get("finalmask").filter(|m| !m.is_null()) {
        params.push(("fm", mask.to_string()));
    }
    Some(link("vless", id, address, port, &params, name))
}

fn xray_hysteria(ob: &Value, name: &str, server: &Value) -> Option<String> {
    let address = s(server.get("address"));
    let port = port_of(server.get("port"))?;
    let password = {
        let p = s(server.get("password"));
        if p.is_empty() {
            s(server.get("auth"))
        } else {
            p
        }
    };
    if address.is_empty() || password.is_empty() {
        return None;
    }
    let empty = Value::Object(Map::new());
    let stream = ob.get("streamSettings").unwrap_or(&empty);
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(tls) = stream.get("tlsSettings") {
        params.push(("sni", s(tls.get("serverName")).to_string()));
        if tls.get("allowInsecure").and_then(Value::as_bool) == Some(true) {
            params.push(("insecure", "1".into()));
        }
        let pin = string_list(tls.get("pinnedPeerCertSha256"));
        if !pin.is_empty() {
            params.push(("pinSHA256", pin));
        }
    }
    if let Some(obfs) = stream
        .get("obfs")
        .or_else(|| ob.get("settings").and_then(|st| st.get("obfs")))
        .or_else(|| server.get("obfs"))
    {
        if let Some(kind) = obfs.as_str() {
            if !kind.is_empty() {
                params.push(("obfs", kind.to_string()));
            }
        } else {
            let kind = s(obfs.get("type"));
            if !kind.is_empty() {
                params.push(("obfs", kind.to_string()));
            }
            let pw = s(obfs.get("password"));
            if !pw.is_empty() {
                params.push(("obfs-password", pw.to_string()));
            }
        }
    }
    Some(link("hysteria2", password, address, port, &params, name))
}

fn singbox_vless(ob: &Value, name: &str) -> Option<String> {
    let address = s(ob.get("server"));
    let port = port_of(ob.get("server_port"))?;
    let id = s(ob.get("uuid"));
    if address.is_empty() || id.is_empty() {
        return None;
    }
    let mut params: Vec<(&str, String)> = vec![("flow", s(ob.get("flow")).to_string())];
    let transport = ob.get("transport");
    let network = match s(transport.and_then(|t| t.get("type"))) {
        "" => "tcp",
        "http" => "h2",
        other => other,
    };
    params.push(("type", network.to_string()));
    let tls = ob
        .get("tls")
        .filter(|t| t.get("enabled").and_then(Value::as_bool) != Some(false));
    let reality = tls
        .and_then(|t| t.get("reality"))
        .filter(|r| r.get("enabled").and_then(Value::as_bool) != Some(false));
    let security = match (tls, reality) {
        (_, Some(_)) => "reality",
        (Some(_), None) => "tls",
        _ => "none",
    };
    params.push(("security", security.to_string()));
    if let Some(tls) = tls {
        params.push(("sni", s(tls.get("server_name")).to_string()));
        params.push(("fp", s(tls.pointer("/utls/fingerprint")).to_string()));
        params.push(("alpn", string_list(tls.get("alpn"))));
        if tls.get("insecure").and_then(Value::as_bool) == Some(true) {
            params.push(("allowInsecure", "1".into()));
        }
    }
    if let Some(reality) = reality {
        params.push(("pbk", s(reality.get("public_key")).to_string()));
        params.push(("sid", s(reality.get("short_id")).to_string()));
    }
    if let Some(t) = transport {
        params.push(("serviceName", s(t.get("service_name")).to_string()));
        params.push(("path", s(t.get("path")).to_string()));
        params.push((
            "host",
            transport_host(t, matches!(network, "ws" | "httpupgrade")),
        ));
    }
    Some(link("vless", id, address, port, &params, name))
}

fn singbox_hysteria2(ob: &Value, name: &str) -> Option<String> {
    let address = s(ob.get("server"));
    let port = port_of(ob.get("server_port")).unwrap_or(443);
    let password = s(ob.get("password"));
    if address.is_empty() || password.is_empty() {
        return None;
    }
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(tls) = ob.get("tls") {
        params.push(("sni", s(tls.get("server_name")).to_string()));
        if tls.get("insecure").and_then(Value::as_bool) == Some(true) {
            params.push(("insecure", "1".into()));
        }
    }
    if let Some(obfs) = ob.get("obfs") {
        params.push(("obfs", s(obfs.get("type")).to_string()));
        params.push(("obfs-password", s(obfs.get("password")).to_string()));
    }
    Some(link("hysteria2", password, address, port, &params, name))
}

// Host for the HTTP handshake can differ from both the server and TLS SNI.
// Xray/sing-box accept an explicit host or a case-insensitive HTTP header.
fn transport_host(settings: &Value, allow_header: bool) -> String {
    let host = string_list(settings.get("host"));
    if !host.is_empty() || !allow_header {
        return host;
    }
    let header = settings
        .get("headers")
        .and_then(Value::as_object)
        .and_then(|headers| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host")))
        .map(|(_, value)| value);
    string_list(header)
}

fn string_list(value: Option<&Value>) -> String {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

// ------------------------------------------------------------------- YAML --

fn unquote(raw: &str) -> String {
    let t = raw.trim();
    let t = if t.len() >= 2
        && ((t.starts_with('\'') && t.ends_with('\'')) || (t.starts_with('"') && t.ends_with('"')))
    {
        &t[1..t.len() - 1]
    } else {
        // A comment after a plain value.
        t.split(" #").next().unwrap_or(t).trim()
    };
    t.to_string()
}

/// Flattens a flow mapping (`{name: a, reality-opts: {public-key: b}}`)
/// into its `key: value` pairs, nested ones included. Lists (`[h2, http/1.1]`)
/// are kept whole, as their text.
fn flow_pairs(text: &str, out: &mut Vec<(String, String)>) {
    let mut part = String::new();
    let mut quote: Option<char> = None;
    let mut list_depth = 0usize;
    let flush = |part: &mut String, out: &mut Vec<(String, String)>| {
        if let Some((k, v)) = part.split_once(':') {
            let v = v.trim();
            if !v.is_empty() {
                out.push((k.trim().to_ascii_lowercase(), unquote(v)));
            }
        }
        part.clear();
    };
    for c in text.chars() {
        match quote {
            Some(q) => {
                part.push(c);
                if c == q {
                    quote = None;
                }
                continue;
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                part.push(c);
                continue;
            }
            None => {}
        }
        match c {
            '[' => {
                list_depth += 1;
                part.push(c);
            }
            ']' => {
                list_depth = list_depth.saturating_sub(1);
                part.push(c);
            }
            ',' if list_depth == 0 => flush(&mut part, out),
            '{' if list_depth == 0 => {
                // `key: {` opens a nested map: its key says nothing itself.
                part.clear();
            }
            '}' if list_depth == 0 => flush(&mut part, out),
            _ => part.push(c),
        }
    }
    flush(&mut part, out);
}

fn yaml_items(text: &str) -> Vec<Vec<(String, String)>> {
    const MAX_PAIRS_PER_ITEM: usize = 64;
    let max_items = super::keys::MAX_KEYS + 1;
    let mut items = Vec::new();
    let mut in_proxies = false;
    let mut item_indent: Option<usize> = None;
    let mut current: Option<Vec<(String, String)>> = None;
    let mut seq_key: Option<(String, usize)> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if !in_proxies {
            if indent == 0 && trimmed.starts_with("proxies:") {
                in_proxies = true;
                let rest = trimmed["proxies:".len()..].trim();
                // `proxies: [{..}, {..}]` on one line.
                if let Some(after_open) = rest.strip_prefix('[') {
                    let inner = after_open.strip_suffix(']').unwrap_or(after_open);
                    for chunk in inner.split("},") {
                        if items.len() >= max_items {
                            break;
                        }
                        let mut pairs = Vec::new();
                        flow_pairs(chunk, &mut pairs);
                        pairs.truncate(MAX_PAIRS_PER_ITEM);
                        items.push(pairs);
                    }
                    in_proxies = false;
                }
            }
            continue;
        }
        // The next top-level key ends the list.
        if indent == 0 && !trimmed.starts_with('-') {
            break;
        }
        let new_item = trimmed.starts_with('-') && item_indent.is_none_or(|i| i == indent);
        if new_item {
            item_indent = Some(indent);
            seq_key = None;
            if let Some(prev) = current.take() {
                items.push(prev);
                if items.len() >= max_items {
                    break;
                }
            }
            let rest = trimmed[1..].trim();
            let mut pairs = Vec::new();
            if rest.starts_with('{') {
                flow_pairs(rest, &mut pairs);
                pairs.truncate(MAX_PAIRS_PER_ITEM);
            } else if let Some((k, v)) = rest.split_once(':') {
                pairs.push((k.trim().to_ascii_lowercase(), unquote(v)));
            }
            current = Some(pairs);
        } else if let Some(pairs) = current.as_mut() {
            // Collect block-style sequence items (e.g. `alpn:\n  - h2`).
            if let Some(after_dash) = trimmed.strip_prefix('-') {
                if let Some((key, key_indent)) = seq_key.as_ref() {
                    if indent >= *key_indent {
                        let item = unquote(after_dash.trim());
                        if !item.is_empty() {
                            if let Some((_, existing)) = pairs.iter_mut().find(|(k, _)| k == key) {
                                existing.push(',');
                                existing.push_str(&item);
                            } else if pairs.len() < MAX_PAIRS_PER_ITEM {
                                pairs.push((key.clone(), item));
                            }
                        }
                        continue;
                    }
                }
            }
            seq_key = None;
            // A key of the item, or of a map nested in it (`reality-opts:`,
            // `ws-opts:` ...): read as if it were the item's own.
            let rest = trimmed.trim_start_matches('-').trim();
            if rest.contains('{') {
                flow_pairs(rest, pairs);
                pairs.truncate(MAX_PAIRS_PER_ITEM);
            } else if let Some((k, v)) = rest.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let v = unquote(v);
                if v.is_empty() {
                    seq_key = Some((key, indent));
                } else if pairs.len() < MAX_PAIRS_PER_ITEM {
                    pairs.push((key, v));
                }
            }
        }
    }
    if items.len() < max_items {
        if let Some(last) = current.take() {
            items.push(last);
        }
    }
    items
}

fn yaml_links(text: &str) -> Option<String> {
    if !text
        .lines()
        .any(|l| !l.starts_with(char::is_whitespace) && l.trim_start().starts_with("proxies:"))
    {
        return None;
    }
    let mut lines = Vec::new();
    for pairs in yaml_items(text) {
        let get = |key: &str| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        let kind = get("type");
        let name = get("name");
        if kind.is_empty() || is_routing_only(kind) {
            continue;
        }
        let server = get("server");
        let Some(port) = parse_port_str(get("port")) else {
            continue;
        };
        if server.is_empty() {
            continue;
        }
        let truthy = |key: &str| get(key) == "1" || get(key).eq_ignore_ascii_case("true");
        if kind.eq_ignore_ascii_case("vless") {
            let id = get("uuid");
            if id.is_empty() {
                continue;
            }
            let security = if !get("public-key").is_empty() {
                "reality"
            } else if truthy("tls") {
                "tls"
            } else {
                "none"
            };
            let sni = if get("servername").is_empty() {
                get("sni")
            } else {
                get("servername")
            };
            let raw_network = get("network");
            let network = if raw_network.is_empty() {
                "tcp".to_string()
            } else if raw_network.eq_ignore_ascii_case("http") {
                "h2".to_string()
            } else {
                raw_network.to_ascii_lowercase()
            };
            let mut params: Vec<(&str, String)> = vec![
                ("flow", get("flow").to_string()),
                ("type", network),
                ("security", security.to_string()),
                ("sni", sni.to_string()),
                ("fp", get("client-fingerprint").to_string()),
                ("pbk", get("public-key").to_string()),
                ("sid", get("short-id").to_string()),
                ("serviceName", get("grpc-service-name").to_string()),
                ("path", get("path").to_string()),
                ("host", get("host").to_string()),
            ];
            let raw_alpn = get("alpn");
            let alpn = raw_alpn
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(raw_alpn)
                .replace(' ', "");
            params.push(("alpn", alpn));
            if truthy("skip-cert-verify") {
                params.push(("allowInsecure", "1".into()));
            }
            lines.push(link("vless", id, server, port, &params, name));
        } else if kind.eq_ignore_ascii_case("hysteria2") || kind.eq_ignore_ascii_case("hy2") {
            let password = get("password");
            if password.is_empty() {
                continue;
            }
            let mut params: Vec<(&str, String)> = vec![
                ("sni", get("sni").to_string()),
                ("obfs", get("obfs").to_string()),
                ("obfs-password", get("obfs-password").to_string()),
                ("pinSHA256", get("fingerprint").to_string()),
            ];
            if truthy("skip-cert-verify") {
                params.push(("insecure", "1".into()));
            }
            lines.push(link("hysteria2", password, server, port, &params, name));
        } else {
            lines.push(unsupported(&kind.to_ascii_lowercase(), name));
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const PBK: &str = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";

    #[test]
    fn xray_keeps_all_servers_and_users_after_an_invalid_entry() {
        let config = serde_json::json!({
            "protocol": "vless", "tag": "Office",
            "settings": {"vnext": [
                {"address": "broken.example"},
                {"address": "a.example", "port": 443, "users": [
                    {"id": ID}, {"id": "fd950ec6-f2f7-4456-891c-d91140f205f5"}
                ]},
                {"address": "b.example", "port": "8443", "users": [{"id": ID}]}
            ]},
            "streamSettings": {"security": "tls"}
        });
        let result = links(&config.to_string()).unwrap();
        assert_eq!(result.lines().count(), 3);
        assert_eq!(result.matches("@a.example:443").count(), 2);
        assert!(result.contains("@b.example:8443"));
        assert_eq!(result.matches("security=tls").count(), 3);
        let config = serde_json::json!({"outbounds": [{
            "protocol": "hysteria2", "settings": {"servers": [
                {"address": "one.example", "port": 443, "password": "one"},
                {"address": "two.example", "port": 8443, "auth": "two"}
            ]}
        }]});
        let result = links(&config.to_string()).unwrap();
        assert_eq!(result.lines().count(), 2);
        assert!(result.contains("two@two.example:8443"));
    }

    #[test]
    fn plain_and_base64_lists() {
        let list = format!(
            "vless://{ID}@a.example:443?security=tls&sni=a.example#A\nhy2://pw@b.example:443#B"
        );
        assert_eq!(links(&list).as_deref(), Some(list.as_str()));
        let encoded = base64::engine::general_purpose::STANDARD.encode(&list);
        // Wrapped at 76 columns, as some panels send it.
        let wrapped: String = encoded
            .as_bytes()
            .chunks(76)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(links(&wrapped).as_deref(), Some(list.as_str()));
        let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&list);
        assert_eq!(links(&url_safe).as_deref(), Some(list.as_str()));
    }

    #[test]
    fn pages_and_notices_are_no_list() {
        for text in [
            "",
            "   ",
            "<!DOCTYPE html><html><a href=\"https://x.example\">x</a></html>",
            "\n  <html lang=\"ru\"><body>vless://looks-like-but-is-a-page</body></html>",
            "Subscription not found",
            "https://example.com/some/page",
            "{\"error\": \"not found\"}",
        ] {
            assert_eq!(links(text), None, "{text:?}");
        }
    }

    #[test]
    fn declared_xray_pools_keep_their_own_memberships() {
        let outbound = |tag: &str, host: &str| serde_json::json!({"tag":tag, "protocol":"vless", "settings":{"id":"00000000-0000-4000-8000-000000000001", "address":host, "port":443}});
        let config = serde_json::json!({"remarks":"Provider settings", "outbounds":[
            outbound("ai-1", "ai.example"), outbound("eu-1", "eu.example"),
            outbound("shared", "shared.example"), outbound("unused", "unused.example"),
            {"tag":"ai-direct", "protocol":"freedom"}
        ], "routing":{"balancers":[
            {"tag":"AI", "selector":["ai-", "shared"]},
            {"tag":"EU", "selector":["eu-", "shared"]}
        ]}})
        .to_string();
        let pools = xray_pools(&config);
        assert_eq!(
            pools
                .iter()
                .map(|pool| pool.tag.as_str())
                .collect::<Vec<_>>(),
            ["AI", "EU"]
        );
        assert_eq!(pools[0].remarks, "Provider settings");
        assert_eq!(pools[0].members.len(), 2);
        assert_eq!(pools[1].members.len(), 2);
        assert!(pools[0].members[0].contains("@ai.example:"));
        assert!(pools[1].members[0].contains("@eu.example:"));
        assert_eq!(pools[0].members[1], pools[1].members[1]);
        assert!(xray_pools("only share links here").is_empty());
        assert_eq!(links(&config).unwrap().lines().count(), 4);
    }

    #[test]
    fn only_balancer_members_inherit_the_country() {
        let outbound = |tag: &str| {
            serde_json::json!({"tag":tag, "protocol":"vless",
            "settings":{"id":"00000000-0000-4000-8000-000000000001","address":"server.example","port":443}})
        };
        let list = serde_json::json!([{"remarks":"🇩🇪 Germany","inbounds":[],
            "outbounds":[outbound("exit-1"),outbound("exit-2"),outbound("aux")],
            "routing":{"balancers":[{"selector":["exit-"],"strategy":{"type":"leastPing"}}]}}]);
        let names: Vec<_> = crate::proxy::keys::read(&list.to_string(), false)
            .into_iter()
            .map(|k| k.outcome.unwrap().name().to_owned())
            .collect();
        assert_eq!(names, ["🇩🇪 Germany exit-1", "🇩🇪 Germany exit-2", "aux"]);
    }

    #[test]
    fn xray_list_of_configurations_as_happ_gets_it() {
        // The form Remnawave gives Happ and Streisand: one configuration per
        // server, named by `remarks`, its server in the outbound "proxy",
        // with DNS servers whose addresses are https URLs.
        let json = format!(
            r#"[
              {{"remarks": "🇳🇱 Netherlands", "dns": {{"servers": ["https://1.1.1.1/dns-query"]}},
                "outbounds": [
                  {{"tag": "proxy", "protocol": "vless", "settings": {{"vnext": [{{"address": "nl.example", "port": 443, "users": [{{"id": "{ID}", "flow": "xtls-rprx-vision", "encryption": "none"}}]}}]}},
                    "streamSettings": {{"network": "raw", "security": "reality", "realitySettings": {{"serverName": "www.example.com", "fingerprint": "chrome", "publicKey": "{PBK}", "shortId": "6ba85179", "spiderX": "/"}},
                      "finalmask": {{"tcp": [{{"type": "fragment", "settings": {{"packets": "tlshello"}}}}]}}}}}},
                  {{"tag": "direct", "protocol": "freedom"}},
                  {{"tag": "block", "protocol": "blackhole"}}
                ]}},
              {{"remarks": "DE Trojan", "outbounds": [{{"tag": "proxy", "protocol": "trojan", "settings": {{}}}}]}}
            ]"#
        );
        let out = links(&json).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(
            lines[0].starts_with(&format!("vless://{ID}@nl.example:443?")),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("type=tcp"));
        assert!(lines[0].contains("security=reality"));
        assert!(lines[0].contains(&format!("pbk={PBK}")));
        assert!(lines[0].contains("fm=%7B"));
        assert!(lines[0].ends_with("#%F0%9F%87%B3%F0%9F%87%B1%20Netherlands"));
        assert_eq!(lines[1], "trojan://unsupported#DE%20Trojan");
    }

    #[test]
    fn singbox_configuration() {
        let json = format!(
            r#"{{"dns": {{"servers": [{{"address": "https://8.8.8.8/dns-query"}}]}},
               "outbounds": [
                 {{"type": "selector", "tag": "select", "outbounds": ["NL"]}},
                 {{"type": "vless", "tag": "NL", "server": "nl.example", "server_port": 443, "uuid": "{ID}", "flow": "xtls-rprx-vision",
                   "tls": {{"enabled": true, "server_name": "www.example.com", "utls": {{"enabled": true, "fingerprint": "chrome"}},
                            "reality": {{"enabled": true, "public_key": "{PBK}", "short_id": "6ba85179"}}}}}},
                 {{"type": "hysteria2", "tag": "FI", "server": "fi.example", "server_port": 8443, "password": "secret",
                   "tls": {{"enabled": true, "server_name": "cdn.example"}}}},
                 {{"type": "direct", "tag": "direct"}}
               ]}}"#
        );
        let out = links(&json).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(lines[0].contains("security=reality") && lines[0].ends_with("#NL"));
        assert_eq!(
            lines[1],
            "hysteria2://secret@fi.example:8443?sni=cdn.example#FI"
        );
    }

    #[test]
    fn clash_block_and_flow_styles_with_urls_elsewhere() {
        let yaml = format!(
            "mixed-port: 7890\n\
             dns:\n  nameserver:\n    - https://1.1.1.1/dns-query\n\
             proxies:\n\
             \x20 - name: \"NL\"\n\
             \x20   type: vless\n\
             \x20   server: nl.example\n\
             \x20   port: 443\n\
             \x20   uuid: {ID}\n\
             \x20   network: tcp\n\
             \x20   tls: true\n\
             \x20   alpn:\n\
             \x20     - h2\n\
             \x20   servername: www.example.com\n\
             \x20   client-fingerprint: chrome\n\
             \x20   reality-opts:\n\
             \x20     public-key: {PBK}\n\
             \x20     short-id: 6ba85179\n\
             \x20 - {{name: FI, type: hysteria2, server: fi.example, port: 8443, password: secret, sni: cdn.example}}\n\
             \x20 - {{name: 'SS, fast', type: ss, server: ss.example, port: 8388, cipher: aes-128-gcm, password: x}}\n\
             proxy-groups:\n  - name: auto\n    type: url-test\n\
             rule-providers:\n  r:\n    url: https://example.com/rules.yaml\n"
        );
        let out = links(&yaml).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert!(lines[0].contains("security=reality"), "{}", lines[0]);
        assert!(lines[0].contains("sni=www.example.com"));
        assert!(lines[0].contains("sid=6ba85179"));
        assert!(lines[0].ends_with("#NL"));
        assert_eq!(
            lines[1],
            "hysteria2://secret@fi.example:8443?sni=cdn.example#FI"
        );
        assert_eq!(lines[2], "ss://unsupported#SS%2C%20fast");
    }

    #[test]
    fn happ_comment_lines_carry_the_title() {
        let list = format!(
            "#profile-title: base64:0JzQvtC5IFZQTg==\n#subscription-userinfo: upload=1; download=2; total=3; expire=4\nvless://{ID}@a.example:443?security=tls&sni=a.example#A"
        );
        let meta = body_meta(&list);
        assert_eq!(meta.title.as_deref(), Some("base64:0JzQvtC5IFZQTg=="));
        assert_eq!(
            meta.userinfo.as_deref(),
            Some("upload=1; download=2; total=3; expire=4")
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(&list);
        assert_eq!(body_meta(&encoded), meta);
        assert!(links(&list).is_some());
    }
    #[test]
    fn ws_headers_keep_host_separate_from_tls_name() {
        for config in [
            serde_json::json!({"outbounds":[{"type":"vless","tag":"DE","server":"node.example","server_port":443,"uuid":ID,"tls":{"enabled":true,"server_name":"front.example"},"transport":{"type":"ws","path":"/socket","headers":{"hOSt":["ws.example"]}}}]}),
            serde_json::json!({"outbounds":[{"tag":"DE","protocol":"vless","settings":{"id":ID,"address":"node.example","port":443},"streamSettings":{"network":"ws","security":"tls","tlsSettings":{"serverName":"front.example"},"wsSettings":{"headers":{"host":"ws.example"},"path":"/socket"}}}]}),
        ] {
            let text = links(&config.to_string()).unwrap();
            assert!(text.contains("host=ws.example"), "{text}");
            assert!(text.contains("sni=front.example"));
            assert!(crate::proxy::keys::read(&text, false)[0].outcome.is_ok());
        }
    }

    #[test]
    fn short_hy2_alias_in_structured_subscriptions() {
        for config in [
            r#"{"outbounds":[{"type":"hy2","server":"fi.example","server_port":8443,"password":"secret"}]}"#,
            r#"{"outbounds":[{"protocol":"hy2","settings":{"servers":[{"address":"fi.example","port":8443,"password":"secret"}]}}]}"#,
            "proxies:\n  - {name: FI, type: hy2, server: fi.example, port: 8443, password: secret, sni: cdn.example}",
        ] {
            let text = links(config).unwrap();
            assert!(text.starts_with("hysteria2://secret@fi.example:8443"), "{text}");
            assert!(crate::proxy::keys::read(&text,false)[0].outcome.is_ok());
        }
    }

    #[test]
    fn xray_preserves_hy2_obfs_and_vless_pqv_and_yaml_parses_block_alpn() {
        let hy2 = serde_json::json!({
            "outbounds": [{
                "protocol": "hysteria2",
                "settings": {"servers": [{"address": "hy.example", "port": 443, "password": "pw", "obfs": {"type": "salamander", "password": "op"}}]},
                "streamSettings": {"tlsSettings": {"pinnedPeerCertSha256": "aa".repeat(32)}}
            }]
        });
        let text = links(&hy2.to_string()).unwrap();
        assert!(text.contains("obfs=salamander"), "{text}");
        assert!(text.contains("pinSHA256="), "{text}");
        assert!(crate::proxy::keys::read(&text, false)[0].outcome.is_err());

        let vless = serde_json::json!({
            "outbounds": [{
                "protocol": "vless",
                "settings": {"vnext": [{"address": "v.example", "port": 443, "users": [{"id": ID}]}]},
                "streamSettings": {
                    "security": "reality",
                    "tlsSettings": {"serverName": "wrong.example"},
                    "realitySettings": {"serverName": "right.example", "publicKey": PBK, "pqv": "deadbeef"}
                }
            }]
        });
        let text = links(&vless.to_string()).unwrap();
        assert!(text.contains("sni=right.example"), "{text}");
        assert!(!text.contains("sni=wrong.example"), "{text}");
        assert!(text.contains("pqv=deadbeef"), "{text}");

        let yaml = format!(
            "proxies:\n  - name: Node\n    type: vless\n    server: n.example\n    port: 443\n    uuid: {ID}\n    network: WS\n    tls: true\n    alpn:\n      - h2\n      - http/1.1\n"
        );
        let text = links(&yaml).unwrap();
        assert!(text.contains("type=ws"), "{text}");
        assert!(text.contains("alpn=h2%2Chttp%2F1.1"), "{text}");
    }

    #[test]
    fn yaml_boolean_case_preserves_tls_and_consent() {
        let config = format!("proxies:\n  - {{name: FI, type: vless, server: fi.example, port: 443, uuid: {ID}, tls: True, skip-cert-verify: TRUE}}");
        let text = links(&config).unwrap();
        assert!(text.contains("security=tls"));
        assert!(text.contains("allowInsecure=1"));
        assert!(crate::proxy::keys::read(&text, false)[0].outcome.is_err());
    }

    #[test]
    fn xray_pools_parses_ndjson_and_rejects_broken_trailing_document() {
        let cfg = |remarks: &str, tag: &str, host: &str| {
            serde_json::json!({
                "remarks": remarks,
                "outbounds": [{
                    "tag": "node-1",
                    "protocol": "vless",
                    "settings": {"vnext": [{"address": host, "port": 443, "users": [{"id": ID}]}]},
                    "streamSettings": {"network": "tcp", "security": "reality", "realitySettings": {"serverName": "example.com", "publicKey": PBK}}
                }],
                "routing": {"balancers": [{"tag": tag, "selector": ["node-"]}]}
            })
        };
        let ndjson = format!(
            "{}\n{}\n",
            cfg("Sub A", "auto-a", "198.51.100.1"),
            cfg("Sub B", "auto-b", "198.51.100.2"),
        );
        let pools = xray_pools(&ndjson);
        assert_eq!(pools.len(), 2);
        assert_eq!(pools[0].remarks, "Sub A");
        assert_eq!(pools[0].tag, "auto-a");
        assert_eq!(pools[1].remarks, "Sub B");
        assert_eq!(pools[1].tag, "auto-b");

        let broken = format!("{ndjson}{{\"unterminated\":");
        assert!(xray_pools(&broken).is_empty());
    }

    #[test]
    fn ports_reject_signs_yaml_items_are_bounded_and_trailing_ndjson_is_validated() {
        assert_eq!(parse_port_str("443"), Some(443));
        assert_eq!(parse_port_str("+443"), None);
        assert_eq!(parse_port_str("0"), None);
        assert_eq!(parse_port_str("65536"), None);
        assert_eq!(port_of(Some(&serde_json::json!("+443"))), None);
        assert_eq!(host_port("[2001:db8::1]", 443), "[2001:db8::1]:443");
        assert_eq!(host_port("[2001:db8::1", 443), "[[2001:db8::1]:443");

        let yaml_signed = format!(
            "proxies:\n  - {{name: Bad, type: vless, server: a.example, port: +443, uuid: {ID}}}"
        );
        assert_eq!(links(&yaml_signed), None);

        let many_yaml: String = std::iter::once("proxies:".to_string())
            .chain((0..(super::super::keys::MAX_KEYS + 20)).map(|i| {
                format!("  - {{name: N{i}, type: vless, server: a.example, port: 443, uuid: {ID}}}")
            }))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            yaml_items(&many_yaml).len(),
            super::super::keys::MAX_KEYS + 1
        );

        let over = (0..(super::super::keys::MAX_KEYS + 5))
            .map(|i| {
                serde_json::json!({
                    "protocol": "vless",
                    "settings": {"vnext": [{"address": format!("n{i}.example"), "port": 443, "users": [{"id": ID}]}]}
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(links(&over).is_some());
        assert_eq!(links(&format!("{over}\n{{broken")), None);
    }

    #[test]
    fn mixed_case_schemes_and_body_meta_skip_extra_allocations() {
        assert!(has_link_line("VLESS://id@host:443#n"));
        assert!(!has_link_line("HTTPS://panel.example/sub"));
        assert!(!has_link_line("Http://panel.example/sub"));
        let meta = body_meta("#PROFILE-TITLE: My VPN\n#Subscription-Userinfo: total=100\n#PROFILE-UPDATE-INTERVAL: 6\n");
        assert_eq!(meta.title.as_deref(), Some("My VPN"));
        assert_eq!(meta.userinfo.as_deref(), Some("total=100"));
        assert_eq!(meta.update_interval.as_deref(), Some("6"));
        assert!(is_routing_only("DIRECT"));
        assert!(is_routing_only("Freedom"));
        assert!(!is_routing_only("VLESS"));
        assert_eq!(
            pct("a-b_c.d~e /привет"),
            "a-b_c.d~e%20%2F%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82"
        );
        let yaml = format!(
            "proxies:\n  - {{name: Alpn, type: VLESS, server: a.example, port: 443, uuid: {ID}, tls: true, network: HTTP, alpn: [h2, http/1.1]}}"
        );
        let parsed = links(&yaml).unwrap();
        assert!(parsed.contains("type=h2"), "{parsed}");
        assert!(parsed.contains("alpn=h2%2Chttp%2F1.1"), "{parsed}");
    }
}
