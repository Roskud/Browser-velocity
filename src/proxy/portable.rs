//! Plain or password-protected transfer between independent installations.
//! This is an allow-list, not a copy of the database. Subscription entries
//! contain only the original URL and group. The receiving installation must
//! obtain its own profiles, with local consent and normal provider checks.

use super::{
    keys,
    model::{ProxyInput, ProxyKind},
    store, subscriptions,
};
use crate::{
    security::{Secret, SecretVault},
    storage::{self, Error, Result},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    num::NonZeroU32,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const PLAIN: &str = "VELOCITY-PROXY-PLAIN-1:";
const MAGIC: &str = "VELOCITY-PROXY-1:";
pub const MAX_FILE: usize = 1_500_000; // Below the 2 MiB IPC frame even with JSON overhead.
const MAX_PROXIES: usize = 2000;
const SALT: usize = 16;
const PREFIX: usize = SALT + aead::NONCE_LEN;

fn invalid() -> Error {
    Error::Invalid("invalid or unavailable proxy file".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: i64,
    pub countries: Option<BTreeSet<String>>,
}

fn valid_codes(codes: &BTreeSet<String>) -> bool {
    !codes.is_empty()
        && codes.len() <= 250
        && codes
            .iter()
            .all(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()))
}

pub fn check_selection(ids: &[i64], subscriptions: &[Selection]) -> bool {
    let mut seen = HashSet::new();
    let mut sources = HashSet::new();
    !(ids.is_empty() && subscriptions.is_empty())
        && ids.len() <= MAX_PROXIES
        && subscriptions.len() <= subscriptions::MAX_SUBSCRIPTIONS as usize
        && ids.iter().all(|id| *id > 0 && seen.insert(*id))
        && subscriptions.iter().all(|s| {
            s.id > 0 && sources.insert(s.id) && s.countries.as_ref().is_none_or(valid_codes)
        })
}

pub fn valid_password(password: &str) -> bool {
    password.len() <= 1024 && password.trim().chars().count() >= 12
}

// Only fields explicitly marked with this adapter may put a Secret in the
// transfer file. Do not make Secret serializable globally.
mod sensitive {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        secret: &Secret,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(secret.expose())
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<Secret, D::Error> {
        String::deserialize(d).map(Secret::new)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proxy {
    name: String,
    kind: ProxyKind,
    host: String,
    port: u16,
    username: String,
    #[serde(with = "sensitive")]
    password: Secret,
    group: String,
    favorite: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    #[serde(with = "sensitive")]
    url: Secret,
    group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    countries: Option<BTreeSet<String>>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    proxies: Vec<Proxy>,
    subscriptions: Vec<Link>,
}

pub fn collect(
    conn: &Connection,
    vault: &dyn SecretVault,
    ids: &[i64],
    links: &[Selection],
) -> Result<Archive> {
    if !check_selection(ids, links) {
        return Err(invalid());
    }
    let mut archive = Archive::default();
    for &id in ids {
        let (p, password) = store::portable_profile(conn, vault, id)?;
        if p.has_password && password.is_empty() {
            return Err(invalid());
        }
        archive.proxies.push(Proxy {
            name: p.name,
            kind: p.kind,
            host: p.host,
            port: p.port,
            username: p.username,
            password,
            group: p.group,
            favorite: p.favorite,
        });
    }
    for selection in links {
        let id = selection.id;
        let stored: Option<String> = conn.query_row(
            "SELECT vless_countries FROM proxy_subscriptions WHERE id=?1",
            [id],
            |row| row.get(0),
        )?;
        let previous = stored.map(|s| s.split(',').map(str::to_owned).collect::<BTreeSet<_>>());
        let countries = selection.countries.clone().or_else(|| previous.clone());
        if let Some(codes) = &countries {
            if !valid_codes(codes) || previous.is_some_and(|old| !codes.is_subset(&old)) {
                return Err(invalid());
            }
        }
        let source = subscriptions::source(conn, vault, id)?.ok_or_else(invalid)?;
        archive.subscriptions.push(Link {
            url: source.url,
            group: source.group,
            countries,
        });
    }
    Ok(archive)
}

// v1: magic || base64(salt[16] || nonce[12] || ciphertext || GCM tag).
// Work factor is fixed by the version, never supplied by an input file.
fn key(password: &Secret, salt: &[u8]) -> Result<aead::LessSafeKey> {
    if !valid_password(password.expose()) {
        return Err(invalid());
    }
    let mut raw = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(600_000).unwrap(),
        salt,
        password.expose().as_bytes(),
        raw.as_mut(),
    );
    aead::UnboundKey::new(&aead::AES_256_GCM, raw.as_ref())
        .map(aead::LessSafeKey::new)
        .map_err(|_| invalid())
}

impl Archive {
    /// Plain transfer is an explicit choice, never a decryption fallback.
    pub fn encode(&self, password: Option<&Secret>) -> Result<Zeroizing<String>> {
        if let Some(password) = password {
            return self.seal(password).map(Zeroizing::new);
        }
        let mut text = Zeroizing::new(String::from(PLAIN));
        let body = Zeroizing::new(serde_json::to_string(self).map_err(|_| invalid())?);
        text.push_str(&body);
        // Allow room for JSON escaping when the file is returned over IPC.
        if text.len() > MAX_FILE
            || text.len() + text.bytes().filter(|b| matches!(*b, b'"' | b'\\')).count() > 2_000_000
        {
            return Err(invalid());
        }
        Ok(text)
    }

    pub fn decode(text: &str, password: Option<&Secret>) -> Result<Self> {
        if let Some(password) = password {
            return Self::open(text, password);
        }
        if text.len() > MAX_FILE {
            return Err(invalid());
        }
        Self::parse(text.strip_prefix(PLAIN).ok_or_else(invalid)?.as_bytes())
    }

    pub fn seal(&self, password: &Secret) -> Result<String> {
        let mut prefix = [0; PREFIX];
        SystemRandom::new()
            .fill(&mut prefix)
            .map_err(|_| invalid())?;
        let nonce =
            aead::Nonce::try_assume_unique_for_key(&prefix[SALT..]).map_err(|_| invalid())?;
        let mut body = Zeroizing::new(serde_json::to_vec(self).map_err(|_| invalid())?);
        if body.len() > MAX_FILE {
            return Err(invalid());
        }
        key(password, &prefix[..SALT])?
            .seal_in_place_append_tag(nonce, aead::Aad::from(MAGIC.as_bytes()), &mut *body)
            .map_err(|_| invalid())?;
        let mut data = prefix.to_vec();
        data.extend_from_slice(&body);
        let text = format!("{MAGIC}{}", STANDARD.encode(data));
        if text.len() > MAX_FILE {
            return Err(invalid());
        }
        Ok(text)
    }

    pub fn open(text: &str, password: &Secret) -> Result<Self> {
        if text.len() > MAX_FILE {
            return Err(invalid());
        }
        let mut bytes = Zeroizing::new(
            STANDARD
                .decode(text.strip_prefix(MAGIC).ok_or_else(invalid)?)
                .map_err(|_| invalid())?,
        );
        if bytes.len() <= PREFIX + aead::AES_256_GCM.tag_len() {
            return Err(invalid());
        }
        let (prefix, body) = bytes.split_at_mut(PREFIX);
        let nonce =
            aead::Nonce::try_assume_unique_for_key(&prefix[SALT..]).map_err(|_| invalid())?;
        let plain = key(password, &prefix[..SALT])?
            .open_in_place(nonce, aead::Aad::from(MAGIC.as_bytes()), body)
            .map_err(|_| invalid())?;
        Self::parse(plain)
    }

    fn parse(plain: &[u8]) -> Result<Self> {
        let archive: Self = serde_json::from_slice(plain).map_err(|_| invalid())?;
        if archive.proxies.len() > MAX_PROXIES
            || archive.subscriptions.len() > subscriptions::MAX_SUBSCRIPTIONS as usize
            || (archive.proxies.is_empty() && archive.subscriptions.is_empty())
        {
            return Err(invalid());
        }
        Ok(archive)
    }

    pub fn restore(
        self,
        conn: &mut Connection,
        vault: &dyn SecretVault,
        local_device: bool,
    ) -> Result<Restored> {
        let tx = conn.transaction()?;
        let mut result = Restored::default();
        for p in self.proxies {
            if !p.kind.has_form() {
                return Err(invalid());
            }
            let draft = ProxyInput {
                name: p.name,
                kind: Some(p.kind),
                host: p.host,
                port: p.port.into(),
                username: p.username,
                password: Some(p.password.expose().to_owned()),
                group: p.group,
                favorite: p.favorite,
                ..Default::default()
            }
            .validate()
            .map_err(|_| invalid())?;
            if store::find_identity(&tx, draft.kind, &draft.host, draft.port, &draft.username)?
                .is_some()
            {
                result.existing += 1;
                continue;
            }
            // No imported server should silently join an active rotation.
            let id = store::insert(&tx, vault, &draft)?;
            store::set_enabled(&tx, &[id], false)?;
            result.proxies += 1;
        }
        for link in self.subscriptions {
            let address = keys::subscription_address(link.url.expose()).ok_or_else(invalid)?;
            if subscriptions::find(&tx, vault, address.as_str())?.is_some() {
                result.existing += 1;
                continue;
            }
            let id = subscriptions::remember(
                &tx,
                vault,
                &subscriptions::NewSubscription {
                    url: address.as_str(),
                    group: &link.group,
                    device: local_device && address.scheme() == "https",
                    allow_insecure: false,
                    trusted: None,
                },
                storage::now_ms(),
            )?;
            if let Some(codes) = link.countries {
                if !valid_codes(&codes) {
                    return Err(invalid());
                }
                let value = codes.into_iter().collect::<Vec<_>>().join(",");
                tx.execute(
                    "UPDATE proxy_subscriptions SET vless_countries=?1 WHERE id=?2",
                    rusqlite::params![value, id],
                )?;
            }
            subscriptions::set_auto_update(&tx, id, false)?;
            result.subscriptions += 1;
        }
        tx.commit()?;
        Ok(result)
    }
}

#[derive(Default, Serialize, Debug, PartialEq, Eq)]
pub struct Restored {
    pub proxies: usize,
    pub subscriptions: usize,
    pub existing: usize,
}

pub fn save(folder: &Path, text: &str) -> std::io::Result<PathBuf> {
    use std::{fs, io::Write};
    fs::create_dir_all(folder)?;
    let stamp = storage::now_ms();
    for n in 0..20 {
        let path = folder.join(format!("velocity-{stamp}-{n}.vproxy"));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        return Ok(path);
    }
    Err(std::io::Error::other("no free file name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        security::vault::MemoryVault,
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    fn all(id: i64) -> Selection {
        Selection {
            id,
            countries: None,
        }
    }

    fn db() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    fn sample() -> (Connection, MemoryVault, i64, i64) {
        let c = db();
        let v = MemoryVault::new();
        let proxy = store::insert(
            &c,
            &v,
            &ProxyInput {
                kind: Some(ProxyKind::Socks5),
                host: "proxy.example".into(),
                port: 1080,
                name: "Дом".into(),
                username: "user".into(),
                password: Some("test-only-secret".into()),
                group: "test".into(),
                favorite: true,
                ..Default::default()
            }
            .validate()
            .unwrap(),
        )
        .unwrap();
        let sub = subscriptions::remember(
            &c,
            &v,
            &subscriptions::NewSubscription {
                url: "https://sub.example/token-not-in-logs",
                group: "VPN",
                device: true,
                allow_insecure: true,
                trusted: Some("old-fingerprint"),
            },
            1,
        )
        .unwrap();
        (c, v, proxy, sub)
    }

    #[test]
    fn protected_round_trip_to_another_vault_requires_local_activation() {
        let (c, v, p, s) = sample();
        let a = collect(&c, &v, &[p], &[all(s)]).unwrap();
        let contents = serde_json::to_value(&a).unwrap();
        assert_eq!(
            contents["subscriptions"][0],
            serde_json::json!({"url":"https://sub.example/token-not-in-logs","group":"VPN"})
        );
        let pass = Secret::new("temporary test phrase");
        let text = a.seal(&pass).unwrap();
        assert_ne!(text, a.seal(&pass).unwrap());
        for clear in [
            "temporary",
            "secret",
            "proxy.example",
            "sub.example",
            "old-fingerprint",
            "token-not-in-logs",
        ] {
            assert!(!text.contains(clear));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = save(dir.path(), &text).unwrap();
        let file = std::fs::read_to_string(path).unwrap();
        assert!(Archive::open(&file, &Secret::new("another test phrase")).is_err());
        let mut tampered = file.clone();
        tampered.replace_range(65..66, if &file[65..66] == "A" { "B" } else { "A" });
        assert!(Archive::open(&tampered, &pass).is_err());
        let mut dest = db();
        let local = MemoryVault::new();
        let b = Archive::open(&file, &pass).unwrap();
        assert_eq!(
            b.restore(&mut dest, &local, false).unwrap(),
            Restored {
                proxies: 1,
                subscriptions: 1,
                existing: 0
            }
        );
        let proxy = store::list(&dest).unwrap().pop().unwrap();
        assert_eq!(proxy.name, "Дом");
        assert!(proxy.favorite && !proxy.enabled);
        let upstream = store::upstream(&dest, &local, proxy.id)
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            upstream.credentials.unwrap().password.expose(),
            "test-only-secret"
        );
        let sub = subscriptions::list(&dest).unwrap().pop().unwrap();
        assert!(!sub.auto_update && sub.keys == 0);
        assert!(subscriptions::due(&dest, storage::now_ms(), true)
            .unwrap()
            .is_empty());
        let source = subscriptions::source(&dest, &local, sub.id)
            .unwrap()
            .unwrap();
        assert!(!source.device && !source.allow_insecure && source.trusted.is_none());
        assert_eq!(source.url.expose(), "https://sub.example/token-not-in-logs");
        assert_eq!(a.restore(&mut dest, &local, true).unwrap().existing, 2);
        assert!(
            !subscriptions::source(&dest, &local, sub.id)
                .unwrap()
                .unwrap()
                .device
        );
    }

    #[test]
    fn links_only_uses_local_opt_in_and_does_not_restore_server_credentials() {
        let (c, v, _, s) = sample();
        let a = collect(&c, &v, &[], &[all(s)]).unwrap();
        let mut dest = db();
        let local = MemoryVault::new();
        a.restore(&mut dest, &local, true).unwrap();
        assert_eq!(store::count(&dest).unwrap(), 0);
        let sub = subscriptions::list(&dest).unwrap().pop().unwrap();
        let src = subscriptions::source(&dest, &local, sub.id)
            .unwrap()
            .unwrap();
        assert!(src.device && !src.allow_insecure && src.trusted.is_none());
        assert!(!sub.auto_update);
    }

    #[test]
    fn malformed_entry_rolls_back_proxies_and_unreadable_secrets_abort_export() {
        let (c, v, p, s) = sample();
        let mut a = collect(&c, &v, &[p], &[all(s)]).unwrap();
        a.subscriptions[0].url = Secret::new("file:///bad");
        let mut dest = db();
        assert!(a.restore(&mut dest, &v, false).is_err());
        assert_eq!(store::count(&dest).unwrap(), 0);
        assert!(collect(&c, &MemoryVault::new(), &[p], &[]).is_err());
        assert!(collect(&c, &v, &[], &[]).is_err());
        assert!(collect(&c, &v, &[p, p], &[]).is_err());
        assert!(collect(&c, &v, &[], &[all(s + 1)]).is_err());
        assert!(!valid_password("    short    "));
        assert!(Archive::open(MAGIC, &Secret::new("a long test phrase")).is_err());
        assert!(Archive::open(&"a".repeat(MAX_FILE + 1), &Secret::default()).is_err());
    }
    #[test]
    fn vless_selection_survives_transfer_and_refresh_without_expanding() {
        let (c, v, _, id) = sample();
        let wanted = BTreeSet::from(["DE".into(), "NL".into()]);
        let selection = Selection {
            id,
            countries: Some(wanted.clone()),
        };
        let archive = collect(&c, &v, &[], &[selection]).unwrap();
        let password = Secret::new("temporary file password");
        let text = archive.seal(&password).unwrap();
        let mut dest = db();
        let local = MemoryVault::new();
        Archive::open(&text, &password)
            .unwrap()
            .restore(&mut dest, &local, false)
            .unwrap();
        let sub = subscriptions::list(&dest).unwrap().pop().unwrap();
        assert_eq!(sub.vless_countries.unwrap(), ["DE", "NL"]);
        let copied = collect(&dest, &local, &[], &[all(sub.id)]).unwrap();
        assert_eq!(copied.subscriptions[0].countries, Some(wanted));
        let bad = Selection {
            id: sub.id,
            countries: Some(BTreeSet::from(["US".into()])),
        };
        assert!(collect(&dest, &local, &[], &[bad]).is_err());
        let keys = |names: &[&str]| {
            let mut lines=names.iter().enumerate().map(|(i,name)|format!("vless://b831381d-6324-4d53-ad4f-8cda48b30811@edge{i}.example:443?encryption=none&security=tls&sni=edge{i}.example&type=tcp#{name}")).collect::<Vec<_>>();
            lines.push("hy2://pass@hy.example:443#Germany".into());
            let keys = keys::read(&lines.join("\n"), false)
                .into_iter()
                .map(|k| k.outcome.unwrap())
                .collect::<Vec<_>>();
            assert_eq!(keys.len(), names.len() + 1);
            keys
        };
        let apply = |conn: &mut Connection, names: &[&str]| {
            subscriptions::apply(
                conn,
                &local,
                sub.id,
                &keys(names),
                0,
                &Default::default(),
                "",
                123,
            )
            .unwrap()
        };
        assert_eq!(
            apply(
                &mut dest,
                &["Germany", "🇳🇱NL", "Japan", "🇩🇪LTE%201", "Special"]
            )
            .unwrap()
            .added,
            2
        );
        assert_eq!(apply(&mut dest, &["Japan"]).unwrap_err(), "no_countries");
        let saved = store::list(&dest).unwrap();
        assert_eq!(saved.len(), 2);
        assert!(saved
            .iter()
            .all(|p| !p.subscription_missing && p.kind == ProxyKind::Vless));
        assert_eq!(
            apply(&mut dest, &["Germany", "🇳🇱NL", "USA", "[DE]-2", "France"])
                .unwrap()
                .added,
            1
        );
        assert_eq!(store::count(&dest).unwrap(), 3);
        assert!(subscriptions::list(&dest).unwrap()[0].last_error.is_none());
    }

    #[test]
    fn invalid_country_selection_never_means_every_host() {
        for codes in [vec![], vec!["*"], vec!["DE,US"], vec!["ru"]] {
            let item = Selection {
                id: 1,
                countries: Some(codes.into_iter().map(str::to_string).collect()),
            };
            assert!(!check_selection(&[], &[item]));
        }
        assert!(!check_selection(&[], &[all(1), all(1)]));
    }
    #[test]
    fn plain_file_keeps_selection_without_password_or_encrypted_fallback() {
        let (c, v, p, id) = sample();
        let selection = Selection {
            id,
            countries: Some(BTreeSet::from(["DE".into(), "FR".into()])),
        };
        let archive = collect(&c, &v, &[p], &[selection]).unwrap();
        let text = archive.encode(None).unwrap();
        assert!(text.starts_with(PLAIN) && text.contains("test-only-secret"));
        let pass = Secret::new("temporary test phrase");
        assert!(Archive::decode(&text, Some(&pass)).is_err());
        assert!(Archive::decode(&archive.seal(&pass).unwrap(), None).is_err());
        assert!(archive.encode(Some(&Secret::default())).is_err());
        let mut dest = db();
        let local = MemoryVault::new();
        let dir = tempfile::tempdir().unwrap();
        let path = save(dir.path(), &text).unwrap();
        let contents = std::fs::read_to_string(path).unwrap();
        Archive::decode(&contents, None)
            .unwrap()
            .restore(&mut dest, &local, false)
            .unwrap();
        let sub = subscriptions::list(&dest).unwrap().pop().unwrap();
        assert_eq!(sub.vless_countries.unwrap(), ["DE", "FR"]);
        assert!(!sub.auto_update);
        let proxy = store::list(&dest).unwrap().pop().unwrap();
        assert!(proxy.has_password && !proxy.enabled);
    }
}
