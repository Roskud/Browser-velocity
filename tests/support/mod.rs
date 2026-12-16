//! Shared fixtures for the opt-in Xray interoperability tests.

/// Permit the test's own echo and HTTP servers on loopback. Xray 26.11.9
/// reads finalRules, while older releases used the firewall setting.
pub fn loopback_outbound() -> serde_json::Value {
    let rules = serde_json::json!([{ "action": "allow", "ip": ["127.0.0.1/32"] }]);
    serde_json::json!({
        "protocol": "freedom",
        "settings": { "finalRules": rules, "firewall": rules }
    })
}
