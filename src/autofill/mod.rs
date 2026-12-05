//! Filling contact and address forms, for an engine that has no form
//! filling of its own (Servo; WebView2 fills them itself).
//!
//! Like saved passwords (`passwords::assist`), it rests on a page script
//! ([`page_script`]) and its messages ([`parse`]):
//!
//! * "this page has a form with these kinds of fields" - if anything is
//!   saved, the browser offers it in a bar of the tab; nothing is put into
//!   the page until the user picks an entry there ([`fill_script`]);
//! * "a form was sent with these values" - the browser offers to keep them,
//!   unless it keeps them already.
//!
//! Only contact and address fields are read ([`Field`]): never a password,
//! a payment card, a hidden field or one the page marks
//! `autocomplete="off"`. What is kept ([`Store`]) lies in a file of the
//! profile sealed by the system's vault (DPAPI on Windows), not in the
//! profile's database, whose schema the stable version shares; "clear
//! browsing data" with "autofill" deletes it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::security::{Secret, SecretVault};

/// The largest message of the page script accepted, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;
/// The most entries kept; the one used longest ago goes first.
pub const MAX_ENTRIES: usize = 20;
/// The longest value kept, in characters.
const MAX_VALUE: usize = 200;

/// A kind of field, by its `autocomplete` name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Field {
    #[serde(rename = "name")]
    Name,
    #[serde(rename = "given-name")]
    GivenName,
    #[serde(rename = "family-name")]
    FamilyName,
    #[serde(rename = "organization")]
    Organization,
    #[serde(rename = "email")]
    Email,
    #[serde(rename = "tel")]
    Tel,
    #[serde(rename = "street-address")]
    StreetAddress,
    #[serde(rename = "address-line1")]
    AddressLine1,
    #[serde(rename = "address-line2")]
    AddressLine2,
    #[serde(rename = "address-level2")]
    City,
    #[serde(rename = "address-level1")]
    Region,
    #[serde(rename = "postal-code")]
    PostalCode,
    #[serde(rename = "country-name")]
    Country,
}

impl Field {
    pub const ALL: [Field; 13] = [
        Field::Name,
        Field::GivenName,
        Field::FamilyName,
        Field::Organization,
        Field::Email,
        Field::Tel,
        Field::StreetAddress,
        Field::AddressLine1,
        Field::AddressLine2,
        Field::City,
        Field::Region,
        Field::PostalCode,
        Field::Country,
    ];

    /// Its `autocomplete` name.
    pub fn token(self) -> &'static str {
        match self {
            Field::Name => "name",
            Field::GivenName => "given-name",
            Field::FamilyName => "family-name",
            Field::Organization => "organization",
            Field::Email => "email",
            Field::Tel => "tel",
            Field::StreetAddress => "street-address",
            Field::AddressLine1 => "address-line1",
            Field::AddressLine2 => "address-line2",
            Field::City => "address-level2",
            Field::Region => "address-level1",
            Field::PostalCode => "postal-code",
            Field::Country => "country-name",
        }
    }

    pub fn from_token(token: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|field| field.token() == token)
    }
}

/// What the page script reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutofillMessage {
    /// The document has a form with fields of these kinds.
    Form(Vec<Field>),
    /// A form was sent with these values.
    Submitted(Values),
}

/// Values of a form, by kind of field.
pub type Values = BTreeMap<Field, String>;

/// Is `body` one of the page script's messages?
pub fn is_autofill_message(body: &str) -> bool {
    body.len() <= MAX_MESSAGE_BYTES && body.starts_with("{\"velocity_autofill\":")
}

/// Reads a message of the page script; what is not one of its two, or holds
/// a kind of field it does not read, or too much, is `None`.
pub fn parse(body: &str) -> Option<AutofillMessage> {
    if !is_autofill_message(body) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value.get("velocity_autofill")?;
    match message.get("kind")?.as_str()? {
        "form" => {
            let fields = message
                .get("fields")?
                .as_array()?
                .iter()
                .map(|field| Field::from_token(field.as_str()?))
                .collect::<Option<Vec<Field>>>()?;
            (fields.len() >= 2).then_some(AutofillMessage::Form(fields))
        }
        "submit" => {
            let mut values = Values::new();
            for (token, value) in message.get("fields")?.as_object()? {
                let field = Field::from_token(token)?;
                let value = clean(value.as_str()?)?;
                values.insert(field, value);
            }
            (values.len() >= 2).then_some(AutofillMessage::Submitted(values))
        }
        _ => None,
    }
}

/// A value as kept: trimmed, one line, not too long; `None` if it is none.
fn clean(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > MAX_VALUE || value.chars().any(char::is_control)
    {
        return None;
    }
    Some(value.to_string())
}

/// One entry kept: the values of a form sent once (and of later ones that
/// added to it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub values: Values,
    /// When it was last kept or filled in (ms since the Unix epoch).
    pub used_ms: i64,
}

impl Entry {
    /// How the bar names it: the name, else the e-mail, else its first
    /// value.
    pub fn label(&self) -> String {
        let get = |field| self.values.get(&field).cloned();
        let name = get(Field::Name).or_else(|| {
            let parts: Vec<String> = [Field::GivenName, Field::FamilyName]
                .into_iter()
                .filter_map(get)
                .collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        });
        let second = get(Field::Email).or_else(|| get(Field::Tel));
        match (name, second) {
            (Some(name), Some(second)) => format!("{name}, {second}"),
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => self.values.values().next().cloned().unwrap_or_default(),
        }
    }

    /// Is `values` this entry again (the same person): what both have is
    /// the same, or the e-mail is.
    fn same_as(&self, values: &Values) -> bool {
        let equal = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        if let (Some(a), Some(b)) = (self.values.get(&Field::Email), values.get(&Field::Email)) {
            return equal(a, b);
        }
        let shared: Vec<_> = values
            .iter()
            .filter_map(|(field, value)| Some((self.values.get(field)?, value)))
            .collect();
        !shared.is_empty() && shared.iter().all(|(a, b)| equal(a, b))
    }
}

/// What [`Store::remember`] would do with a form's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remembered {
    /// Kept as they are already.
    Known,
    /// They add to (or change) entry `n`.
    Updates(usize),
    /// A new entry.
    New,
}

/// The entries kept, in the profile's file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Store {
    pub entries: Vec<Entry>,
}

impl Store {
    /// The file of a profile's entries.
    pub fn path(profile_dir: &Path) -> PathBuf {
        profile_dir.join("autofill.sealed")
    }

    /// The entries in `path`; none if there is no file. A file the vault
    /// cannot open (another user's, a vault kept only in memory) is an
    /// error, and is not overwritten until the user keeps something.
    pub fn load(path: &Path, vault: &dyn SecretVault) -> Result<Store, String> {
        let sealed = match std::fs::read(path) {
            Ok(sealed) => sealed,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
            Err(err) => return Err(err.to_string()),
        };
        let json = vault.unprotect(&sealed).map_err(|err| err.to_string())?;
        serde_json::from_str(json.expose()).map_err(|err| err.to_string())
    }

    /// Writes the entries to `path`, sealed; no entries, no file.
    pub fn save(&self, path: &Path, vault: &dyn SecretVault) -> Result<(), String> {
        let before = std::fs::read(path).ok();
        if self.entries.is_empty() {
            match std::fs::remove_file(path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    return Err(err.to_string());
                }
                _ => {}
            }
        } else {
            let json = Secret::new(serde_json::to_string(self).map_err(|err| err.to_string())?);
            let sealed = vault.protect(&json).map_err(|err| err.to_string())?;
            let temporary = path.with_extension("sealed.new");
            std::fs::write(&temporary, sealed).map_err(|err| err.to_string())?;
            std::fs::rename(&temporary, path).map_err(|err| err.to_string())?;
        }
        // What the old file stood for is let go of (a vault in memory).
        if let Some(before) = before {
            vault.forget(&before);
        }
        Ok(())
    }

    /// Deletes the profile's entries ("clear browsing data").
    pub fn clear(path: &Path, vault: &dyn SecretVault) -> Result<(), String> {
        Store::default().save(path, vault)
    }

    /// What keeping `values` would do.
    pub fn compare(&self, values: &Values) -> Remembered {
        match self.entries.iter().position(|entry| entry.same_as(values)) {
            Some(index) => {
                let entry = &self.entries[index];
                if values
                    .iter()
                    .all(|(field, value)| entry.values.get(field) == Some(value))
                {
                    Remembered::Known
                } else {
                    Remembered::Updates(index)
                }
            }
            None => Remembered::New,
        }
    }

    /// Keeps `values`: in the entry they are of, or as a new one (the
    /// oldest goes past [`MAX_ENTRIES`]).
    pub fn remember(&mut self, values: Values, now_ms: i64) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.same_as(&values)) {
            entry.values.extend(values);
            entry.used_ms = now_ms;
            return;
        }
        self.entries.push(Entry {
            values,
            used_ms: now_ms,
        });
        if self.entries.len() > MAX_ENTRIES {
            if let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.used_ms)
                .map(|(index, _)| index)
            {
                self.entries.remove(oldest);
            }
        }
    }

    /// Entry `index` was filled in: it is offered first from now on.
    pub fn used(&mut self, index: usize, now_ms: i64) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.used_ms = now_ms;
        }
    }

    /// The entries worth offering to a form with fields `fields`: those
    /// with a value for at least one of them, used last first.
    pub fn for_form(&self, fields: &[Field]) -> Vec<usize> {
        let mut found: Vec<usize> = (0..self.entries.len())
            .filter(|&index| {
                fields
                    .iter()
                    .any(|field| self.entries[index].values.contains_key(field))
            })
            .collect();
        found.sort_by_key(|&index| std::cmp::Reverse(self.entries[index].used_ms));
        found
    }
}

/// The script every document of a tab runs before its own (top frame
/// only): it reports forms with contact or address fields and, with
/// `capture`, what such a form was sent with.
pub fn page_script(capture: bool) -> String {
    PAGE_SCRIPT
        .replace("__CLASSIFY__", &classify())
        .replace("__CAPTURE__", if capture { "true" } else { "false" })
}

const PAGE_SCRIPT: &str = include_str!("page_script.js");
const CLASSIFY: &str = include_str!("classify.js");

fn classify() -> String {
    let kinds: Vec<&str> = Field::ALL.iter().map(|field| field.token()).collect();
    CLASSIFY.replace(
        "__KINDS__",
        &serde_json::to_string(&kinds).unwrap_or_else(|_| "[]".into()),
    )
}

/// The script that fills the empty fields of the document in the tab with
/// `values`, only if the document is still on `site` (`scheme://host[:port]`
/// of the page the entry was offered to). Fields the user already wrote in
/// are left as they are. It answers how many fields it filled, or "moved".
pub fn fill_script(site: &str, values: &Values) -> String {
    let json = |value: &dyn erased_json::Json| value.json();
    let values: BTreeMap<&str, &str> = values
        .iter()
        .map(|(field, value)| (field.token(), value.as_str()))
        .collect();
    format!(
        r#"(() => {{
  const site = {site};
  if (location.protocol + "//" + location.host !== site) return "moved";
{classify}
  const values = {values};
  const set = (el, value) => {{
    if (el.tagName === "SELECT") {{
      const wanted = String(value).toLowerCase();
      const option = Array.prototype.find.call(el.options, (o) => o.value.toLowerCase() === wanted || o.text.trim().toLowerCase() === wanted);
      if (!option) return false;
      el.value = option.value;
    }} else {{
      const proto = Object.getPrototypeOf(el);
      const desc = Object.getOwnPropertyDescriptor(proto, "value");
      if (desc && desc.set) desc.set.call(el, value); else el.value = value;
    }}
    el.dispatchEvent(new Event("input", {{ bubbles: true }}));
    el.dispatchEvent(new Event("change", {{ bubbles: true }}));
    return true;
  }};
  const name = values["name"] || [values["given-name"], values["family-name"]].filter(Boolean).join(" ");
  const street = values["street-address"] || [values["address-line1"], values["address-line2"]].filter(Boolean).join(", ");
  let filled = 0;
  for (const el of document.querySelectorAll("input,select,textarea")) {{
    if (!shown(el) || el.readOnly || (el.tagName !== "SELECT" && el.value)) continue;
    const kind = kindOf(el);
    if (!kind) continue;
    let value = values[kind];
    if (!value && kind === "name") value = name;
    if (!value && kind === "street-address") value = street;
    if (!value && kind === "address-line1") value = values["street-address"];
    if (value && set(el, value)) filled++;
  }}
  return filled;
}})()"#,
        site = json(&site),
        classify = classify(),
        values = json(&values),
    )
}

mod erased_json {
    /// Anything serialisable, as JSON for a script.
    pub trait Json {
        fn json(&self) -> String;
    }

    impl<T: serde::Serialize + ?Sized> Json for T {
        fn json(&self) -> String {
            serde_json::to_string(self).unwrap_or_else(|_| "null".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::vault::VaultError;

    fn values(pairs: &[(Field, &str)]) -> Values {
        pairs
            .iter()
            .map(|(field, value)| (*field, value.to_string()))
            .collect()
    }

    #[test]
    fn messages_are_read_with_care() {
        assert_eq!(
            parse(r#"{"velocity_autofill":{"kind":"form","fields":["email","tel"]}}"#),
            Some(AutofillMessage::Form(vec![Field::Email, Field::Tel]))
        );
        assert_eq!(
            parse(
                r#"{"velocity_autofill":{"kind":"submit","fields":{"email":" a@b.c ","given-name":"Anna"}}}"#
            ),
            Some(AutofillMessage::Submitted(values(&[
                (Field::Email, "a@b.c"),
                (Field::GivenName, "Anna")
            ])))
        );
        for bad in [
            // One field says too little.
            r#"{"velocity_autofill":{"kind":"form","fields":["email"]}}"#,
            // A kind it never reads.
            r#"{"velocity_autofill":{"kind":"submit","fields":{"email":"a@b.c","cc-number":"4111"}}}"#,
            r#"{"velocity_autofill":{"kind":"submit","fields":{"email":"a@b.c","tel":"1\n2"}}}"#,
            r#"{"velocity_autofill":{"kind":"submit","fields":{"email":"a@b.c","tel":""}}}"#,
            r#"{"velocity_autofill":{"kind":"other"}}"#,
            r#"{"velocity_login":{"kind":"form"}}"#,
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        let long = format!(
            r#"{{"velocity_autofill":{{"kind":"submit","fields":{{"email":"a@b.c","tel":"{}"}}}}}}"#,
            "1".repeat(201)
        );
        assert_eq!(parse(&long), None);
    }

    #[test]
    fn a_form_sent_again_adds_to_its_entry() {
        let mut store = Store::default();
        let anna = values(&[(Field::Email, "anna@example.com"), (Field::Name, "Anna")]);
        assert_eq!(store.compare(&anna), Remembered::New);
        store.remember(anna.clone(), 1);
        assert_eq!(store.compare(&anna), Remembered::Known);
        // The same e-mail in other letters, with a telephone: the same entry.
        let more = values(&[(Field::Email, "Anna@Example.com"), (Field::Tel, "+1 555")]);
        assert_eq!(store.compare(&more), Remembered::Updates(0));
        store.remember(more, 2);
        assert_eq!(store.entries.len(), 1);
        assert_eq!(store.entries[0].values[&Field::Tel], "+1 555");
        assert_eq!(store.entries[0].used_ms, 2);
        assert_eq!(store.entries[0].label(), "Anna, Anna@Example.com");
        // Someone else.
        let boris = values(&[
            (Field::GivenName, "Boris"),
            (Field::FamilyName, "B."),
            (Field::Tel, "7"),
        ]);
        store.remember(boris, 3);
        assert_eq!(store.entries.len(), 2);
        assert_eq!(store.entries[1].label(), "Boris B., 7");
        // Offered to a form with a telephone field: the one used last first.
        assert_eq!(store.for_form(&[Field::Tel, Field::City]), vec![1, 0]);
        assert_eq!(
            store.for_form(&[Field::City, Field::Country]),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn the_oldest_entry_goes_when_there_are_too_many() {
        let mut store = Store::default();
        for n in 0..=MAX_ENTRIES as i64 {
            let email = format!("{n}@example.com");
            store.remember(
                values(&[(Field::Email, &email), (Field::Tel, "1")]),
                100 + n,
            );
        }
        assert_eq!(store.entries.len(), MAX_ENTRIES);
        assert!(!store
            .entries
            .iter()
            .any(|entry| entry.values[&Field::Email] == "0@example.com"));
    }

    /// A vault that keeps the secret reversed: sealed, not plain text.
    struct Reversing;

    impl SecretVault for Reversing {
        fn protect(&self, secret: &Secret) -> Result<Vec<u8>, VaultError> {
            Ok(secret.expose().bytes().rev().collect())
        }
        fn unprotect(&self, blob: &[u8]) -> Result<Secret, VaultError> {
            let bytes: Vec<u8> = blob.iter().rev().copied().collect();
            Ok(Secret::new(String::from_utf8(bytes).unwrap()))
        }
        fn description(&self) -> &'static str {
            "reversing"
        }
        fn is_persistent(&self) -> bool {
            true
        }
    }

    #[test]
    fn the_file_is_sealed_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = Store::path(dir.path());
        assert_eq!(Store::load(&path, &Reversing).unwrap(), Store::default());
        let mut store = Store::default();
        store.remember(
            values(&[(Field::Email, "anna@example.com"), (Field::City, "Riga")]),
            5,
        );
        store.save(&path, &Reversing).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("anna@example.com"));
        assert_eq!(Store::load(&path, &Reversing).unwrap(), store);
        // Nothing left: no file.
        Store::default().save(&path, &Reversing).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn scripts_carry_values_as_json() {
        let script = fill_script(
            "https://shop.example",
            &values(&[(Field::Email, "a\"</script>@b.c"), (Field::City, "Riga")]),
        );
        assert!(script.contains(r#"const site = "https://shop.example";"#));
        assert!(script.contains(r#""email":"a\"</script>@b.c""#));
        assert!(script.contains("const kindOf"));
        assert!(!script.contains("__KINDS__"));
        let page = page_script(false);
        assert!(page.contains("const CAPTURE = false;"));
        assert!(page.contains(r#""address-level2""#));
        assert!(!page.contains("__"));
    }
}
