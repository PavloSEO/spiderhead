//! Which credential directory serves a request when several accounts share one machine.
//!
//! The default account keeps its files in `~/.config/<provider>/`. A named account keeps the
//! same layout one level down, in `~/.config/<account>/<provider>/`. `accounts.json` in
//! `~/.config/spiderhead/` says which sites and counters belong to which named account, so a
//! request is served by the key that has access to it and never falls back to another one.
//! `SPIDERHEAD_ACCOUNT` names the account for requests that carry no resource.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use spiderhead_core::host::Host;

use crate::credentials::CredentialError;

/// Accounts file below the config root.
pub const ACCOUNTS_FILE: &str = "spiderhead/accounts.json";
/// Accounts document format.
pub const ACCOUNTS_FORMAT: &str = "spiderhead.accounts.v1";
/// Environment override of the account.
pub const ACCOUNT_ENV: &str = "SPIDERHEAD_ACCOUNT";
const MAX_BYTES: u64 = 262_144;

/// Argument names that carry a provider resource.
const RESOURCE_KEYS: [&str; 7] = [
    "site_url",
    "gsc_site_url",
    "resource",
    "host_id",
    "counter_id",
    "property",
    "property_id",
];

thread_local! {
    static ACTIVE: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn invalid(message: impl Into<String>) -> CredentialError {
    CredentialError::Invalid(message.into())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The host of a Search Console property, a Webmaster host ID or a URL; `None` for bare IDs.
fn host_of(resource: &str) -> Option<String> {
    let text = resource.trim().to_ascii_lowercase();
    let rest = text
        .strip_prefix("sc-domain:")
        .or_else(|| text.strip_prefix("https://"))
        .or_else(|| text.strip_prefix("http://"))
        .or_else(|| text.strip_prefix("https:"))
        .or_else(|| text.strip_prefix("http:"))
        .unwrap_or(&text);
    let host = rest.split(['/', ':', '?', '#']).next().unwrap_or("");
    host.contains('.').then(|| host.to_owned())
}

/// A site entry covers its subdomains; anything else has to match exactly.
fn covers(entry: &str, resource: &str) -> bool {
    match (host_of(entry), host_of(resource)) {
        (Some(site), Some(host)) => host == site || host.ends_with(&format!(".{site}")),
        (None, None) => {
            let id = |text: &str| text.trim().trim_start_matches("properties/").to_owned();
            id(entry) == id(resource)
        }
        _ => false,
    }
}

/// `{account: [resource, ...]}` of the accounts file; empty when there is none.
pub fn load(root: &Path) -> Result<Vec<(String, Vec<String>)>, CredentialError> {
    let path = root.join(ACCOUNTS_FILE);
    let Ok(meta) = std::fs::metadata(&path) else {
        return Ok(Vec::new());
    };
    if meta.len() > MAX_BYTES {
        return Err(invalid(format!("{ACCOUNTS_FILE} exceeds its byte limit")));
    }
    let document: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)
        .map_err(|_| invalid(format!("{ACCOUNTS_FILE} is not valid JSON")))?;
    let shape = || invalid(format!("{ACCOUNTS_FILE} has an unsupported shape"));
    if document["format"].as_str() != Some(ACCOUNTS_FORMAT) {
        return Err(shape());
    }
    let mut out = Vec::new();
    for (name, entry) in document["accounts"].as_object().ok_or_else(shape)? {
        if !valid_name(name) {
            return Err(invalid(format!(
                "{ACCOUNTS_FILE}: account names use a-z, 0-9, - and _"
            )));
        }
        let resources = entry["resources"].as_array().ok_or_else(shape)?;
        let resources: Option<Vec<String>> = resources
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect();
        out.push((name.clone(), resources.ok_or_else(shape)?));
    }
    Ok(out)
}

fn collect_resources(value: &Value, depth: usize, out: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        return;
    };
    for (key, item) in map {
        if RESOURCE_KEYS.contains(&key.as_str()) {
            match item {
                Value::String(text) if !text.trim().is_empty() => out.push(text.clone()),
                Value::Number(number) => out.push(number.to_string()),
                _ => {}
            }
        } else if depth > 0 {
            collect_resources(item, depth - 1, out);
        }
    }
}

/// The account that serves a request with these arguments; `None` is the default account.
pub fn resolve(
    host: &dyn Host,
    root: &Path,
    args: &Value,
) -> Result<Option<String>, CredentialError> {
    if let Some(name) = host.var(ACCOUNT_ENV).filter(|name| !name.is_empty()) {
        return if valid_name(&name) {
            Ok(Some(name))
        } else {
            Err(invalid(format!(
                "{ACCOUNT_ENV} uses a-z, 0-9, - and _ only"
            )))
        };
    }
    let mut resources = Vec::new();
    collect_resources(args, 2, &mut resources);
    if resources.is_empty() {
        return Ok(None);
    }
    let accounts = load(root)?;
    let mut found: Option<Option<String>> = None;
    for resource in &resources {
        let owners: Vec<&String> = accounts
            .iter()
            .filter(|(_, entries)| entries.iter().any(|entry| covers(entry, resource)))
            .map(|(name, _)| name)
            .collect();
        if owners.len() > 1 {
            return Err(invalid(format!(
                "{resource} is listed under several accounts in {ACCOUNTS_FILE}"
            )));
        }
        let owner = owners.first().map(|name| (*name).clone());
        match &found {
            Some(previous) if *previous != owner => {
                return Err(invalid(
                    "one request names resources of different accounts; split it",
                ))
            }
            _ => found = Some(owner),
        }
    }
    Ok(found.flatten())
}

/// Run `f` with `account` serving every credential read on this thread.
pub fn scoped<T>(account: Option<String>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|active| *active.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(ACTIVE.with(|active| active.replace(account)));
    f()
}

/// The credential directory of the active account below `root`.
pub fn credential_root(root: PathBuf) -> PathBuf {
    match active() {
        Some(name) => root.join(name),
        None => root,
    }
}

/// The active named account, when one was selected.
pub fn active() -> Option<String> {
    ACTIVE.with(|active| active.borrow().clone())
}

/// Accounts and the resources assigned to them, without any secret.
pub fn overview(root: &Path) -> Value {
    match load(root) {
        Ok(accounts) => Value::Object(
            accounts
                .into_iter()
                .map(|(name, resources)| (name, Value::from(resources)))
                .collect::<Map<_, _>>(),
        ),
        Err(error) => serde_json::json!({"error": error.to_string()}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spiderhead_core::host::SystemHost;

    fn config(document: &Value) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("spiderhead")).unwrap();
        std::fs::write(dir.path().join(ACCOUNTS_FILE), document.to_string()).unwrap();
        dir
    }

    fn two_accounts() -> tempfile::TempDir {
        config(&json!({"format": ACCOUNTS_FORMAT, "accounts": {
            "work": {"resources": ["shop.test", "123456789"]},
            "other": {"resources": ["other.test"]},
        }}))
    }

    fn account(root: &Path, args: Value) -> Option<String> {
        resolve(&SystemHost, root, &args).unwrap()
    }

    #[test]
    fn a_site_is_served_by_its_own_account_in_every_spelling() {
        let dir = two_accounts();
        for args in [
            json!({"site_url": "sc-domain:shop.test"}),
            json!({"site_url": "https://www.shop.test/"}),
            json!({"host_id": "https:blog.shop.test:443"}),
            json!({"resource": "properties/123456789"}),
            json!({"counter_id": 123456789}),
            json!({"provider": "gsc", "request": {"kwargs": {"site_url": "sc-domain:shop.test"}}}),
        ] {
            assert_eq!(
                account(dir.path(), args.clone()).as_deref(),
                Some("work"),
                "{args}"
            );
        }
    }

    #[test]
    fn an_unlisted_site_stays_with_the_default_account() {
        let dir = two_accounts();
        assert_eq!(
            account(dir.path(), json!({"site_url": "sc-domain:notshop.test"})),
            None
        );
        assert_eq!(account(dir.path(), json!({"counter_id": 1})), None);
        assert_eq!(account(dir.path(), json!({})), None);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            account(empty.path(), json!({"site_url": "sc-domain:shop.test"})),
            None
        );
    }

    #[test]
    fn mixed_or_ambiguous_accounts_are_refused() {
        let dir = two_accounts();
        for args in [
            json!({"counter_id": 123456789, "gsc_site_url": "sc-domain:other.test"}),
            json!({"counter_id": 1, "gsc_site_url": "sc-domain:shop.test"}),
        ] {
            assert!(resolve(&SystemHost, dir.path(), &args).is_err(), "{args}");
        }
        let twice = config(&json!({"format": ACCOUNTS_FORMAT, "accounts": {
            "a": {"resources": ["shop.test"]}, "b": {"resources": ["shop.test"]},
        }}));
        assert!(resolve(&SystemHost, twice.path(), &json!({"site_url": "shop.test"})).is_err());
    }

    #[test]
    fn the_account_applies_only_inside_its_scope() {
        let root = || PathBuf::from("/config");
        scoped(Some("work".to_owned()), || {
            assert_eq!(credential_root(root()), PathBuf::from("/config/work"));
            scoped(None, || assert_eq!(credential_root(root()), root()));
            assert_eq!(active().as_deref(), Some("work"));
        });
        assert_eq!(credential_root(root()), root());
    }
}
