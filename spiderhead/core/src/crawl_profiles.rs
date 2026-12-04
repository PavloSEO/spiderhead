//! Saved crawl profiles: a validated crawl config stored under a name, so a
//! crawl can say `--profile NAME` instead of carrying a config file around.
//!
//! Profiles live in `<config dir>/crawl-profiles/<name>.json`, where the config
//! dir is `SPIDERHEAD_CONFIG_DIR`, else `$XDG_CONFIG_HOME/spiderhead`, else
//! `~/.config/spiderhead`. A profile holds settings only; credentials stay
//! `env:` references, never values.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::crawl_settings::{self, LoadInput};
use crate::host::Host;

/// Profile names: lowercase letters, digits, `-` and `_`, 1–64 characters.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The directory holding the saved profiles (not created here).
pub fn dir(host: &dyn Host) -> Result<PathBuf, String> {
    let root = match host.var("SPIDERHEAD_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(raw) => PathBuf::from(raw),
        None => match host.var("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(xdg) => PathBuf::from(xdg).join("spiderhead"),
            None => host
                .var("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config").join("spiderhead"))
                .ok_or("cannot locate the config directory: HOME is not set")?,
        },
    };
    Ok(root.join("crawl-profiles"))
}

fn path_of(name: &str, host: &dyn Host) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(format!(
            "{name:?} is not a valid profile name (lowercase letters, digits, - and _; up to 64)"
        ));
    }
    Ok(dir(host)?.join(format!("{name}.json")))
}

/// Validate `config_text` as a crawl config and save it as `name`, replacing
/// an earlier profile of the same name.
pub fn save(name: &str, label: &str, config_text: &str, host: &dyn Host) -> Result<Value, String> {
    let path = path_of(name, host)?;
    crawl_settings::load(
        &LoadInput {
            file: Some((label, config_text)),
            overrides: Default::default(),
            base_overrides: Default::default(),
        },
        host,
    )
    .map_err(|e| format!("profile {name}: {}", e.0))?;
    let parsed: Value =
        serde_json::from_str(config_text).map_err(|e| format!("profile {name}: {e}"))?;
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let replaced = path.exists();
    let mut text = serde_json::to_string_pretty(&parsed).map_err(|e| e.to_string())?;
    text.push('\n');
    crate::filesystem::atomic_write_bytes(&path, text.as_bytes(), None, Some(0o600), true)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(json!({"ok": true, "saved": name, "path": path.display().to_string(), "replaced": replaced}))
}

/// The saved profile `name` as `(path, config text)`.
pub fn load(name: &str, host: &dyn Host) -> Result<(PathBuf, String), String> {
    let path = path_of(name, host)?;
    let text = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            format!("no saved crawl profile {name:?} ({})", path.display())
        }
        _ => format!("{}: {e}", path.display()),
    })?;
    Ok((path, text))
}

/// Names of every saved profile, sorted.
pub fn list(host: &dyn Host) -> Result<Value, String> {
    let dir = dir(host)?;
    let mut names: Vec<String> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_suffix(".json")
                    .filter(|n| valid_name(n))
                    .map(str::to_owned)
            })
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    names.sort();
    Ok(json!({"ok": true, "directory": dir.display().to_string(), "profiles": names}))
}

/// The saved profile `name` as JSON.
pub fn show(name: &str, host: &dyn Host) -> Result<Value, String> {
    let (path, text) = load(name, host)?;
    let config: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(json!({"ok": true, "name": name, "path": path.display().to_string(), "config": config}))
}

/// Delete the saved profile `name`.
pub fn delete(name: &str, host: &dyn Host) -> Result<Value, String> {
    let (path, _) = load(name, host)?;
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(json!({"ok": true, "deleted": name, "path": path.display().to_string()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::FakeHost;

    fn host(dir: &Path) -> FakeHost {
        FakeHost {
            env: [(
                "SPIDERHEAD_CONFIG_DIR".to_owned(),
                dir.display().to_string(),
            )]
            .into_iter()
            .collect(),
            ..FakeHost::default()
        }
    }

    #[test]
    fn save_list_show_delete_round_trip() {
        let tmp = std::env::temp_dir().join(format!("sh-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let h = host(&tmp);
        assert_eq!(list(&h).unwrap()["profiles"], json!([]));
        let saved = save(
            "fast-html",
            "cfg.json",
            r#"{"speed":{"concurrency":2}}"#,
            &h,
        )
        .unwrap();
        assert_eq!(saved["replaced"], false);
        assert_eq!(list(&h).unwrap()["profiles"], json!(["fast-html"]));
        assert_eq!(
            show("fast-html", &h).unwrap()["config"]["speed"]["concurrency"],
            2
        );
        assert_eq!(delete("fast-html", &h).unwrap()["deleted"], "fast-html");
        assert!(show("fast-html", &h)
            .unwrap_err()
            .contains("no saved crawl profile"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn invalid_configs_and_names_are_refused() {
        let tmp = std::env::temp_dir().join(format!("sh-profiles-bad-{}", std::process::id()));
        let h = host(&tmp);
        assert!(save("x", "cfg.json", r#"{"speed":{"concurrency":"many"}}"#, &h).is_err());
        assert!(save("Bad Name", "cfg.json", "{}", &h)
            .unwrap_err()
            .contains("not a valid profile name"));
        assert!(!tmp.join("crawl-profiles").join("x.json").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
