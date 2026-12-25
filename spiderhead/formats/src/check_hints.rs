//! What to do with a finding: the command that re-checks it, what to look at by
//! hand, the playbook to follow and the setting that lets a skipped check run.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

const EMBEDDED: &str = include_str!("../data/check_hints.json");

/// Guidance shared by a family of checks.
#[derive(Debug, Deserialize)]
pub struct CheckHint {
    checks: Vec<String>,
    verify: Vec<String>,
    /// What a person or an agent looks at by hand.
    pub look: String,
    /// Crawl options or a connection without which these checks are skipped.
    #[serde(default)]
    pub enable: Option<String>,
}

#[derive(Deserialize)]
struct Document {
    hints: Vec<CheckHint>,
}

/// Values the command templates are filled with.
#[derive(Debug, Clone, Default)]
pub struct HintTarget {
    /// The URL of the finding.
    pub url: String,
    /// The page the finding is on, when `url` is a resource of it.
    pub page: String,
    /// The start URL of the site.
    pub site: String,
    /// The scan file.
    pub scan: String,
}

/// `value` as one shell word.
pub fn shell_word(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/:._-~%+,=@".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

impl CheckHint {
    /// The commands that re-check a finding, ready to run.
    pub fn commands(&self, target: &HintTarget) -> Vec<String> {
        self.verify
            .iter()
            .map(|template| {
                template
                    .replace("{url}", &shell_word(&target.url))
                    .replace("{page}", &shell_word(&target.page))
                    .replace("{site}", &shell_word(&target.site))
                    .replace("{scan}", &shell_word(&target.scan))
            })
            .collect()
    }
}

/// The hint of one registry check.
pub fn for_check(id: &str) -> Option<&'static CheckHint> {
    static HINTS: OnceLock<(Vec<CheckHint>, HashMap<String, usize>)> = OnceLock::new();
    let (hints, index) = HINTS.get_or_init(|| {
        let hints = serde_json::from_str::<Document>(EMBEDDED)
            .map(|document| document.hints)
            .unwrap_or_default();
        let index = hints
            .iter()
            .enumerate()
            .flat_map(|(n, hint)| hint.checks.iter().map(move |id| (id.clone(), n)))
            .collect();
        (hints, index)
    });
    index.get(id).map(|n| &hints[*n])
}

/// The command that opens the playbook a registry entry names in `doc_url`.
pub fn playbook_command(doc_url: &str) -> Option<String> {
    let name = doc_url
        .strip_prefix("scenarios/")?
        .split('.')
        .next()
        .filter(|name| !name.is_empty())?;
    Some(format!("spiderhead scenario-show --name {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_registry;

    #[test]
    fn every_check_has_exactly_one_hint() {
        let document: Document = serde_json::from_str(EMBEDDED).unwrap();
        let mut named: Vec<&str> = document
            .hints
            .iter()
            .flat_map(|hint| hint.checks.iter().map(String::as_str))
            .collect();
        named.sort_unstable();
        let registry = check_registry::builtin().unwrap();
        let mut known: Vec<&str> = registry
            .checks()
            .iter()
            .map(|check| check.id.as_str())
            .collect();
        known.sort_unstable();
        assert_eq!(named, known);
        assert!(document
            .hints
            .iter()
            .all(|hint| !hint.verify.is_empty() && !hint.look.is_empty()));
    }

    #[test]
    fn commands_are_filled_and_quoted() {
        let hint = for_check("THIN_CONTENT").unwrap();
        let target = HintTarget {
            url: "https://a.test/?a=1&b=it's".into(),
            ..HintTarget::default()
        };
        assert_eq!(
            hint.commands(&target)[0],
            r"spiderhead markdown-extract --url 'https://a.test/?a=1&b=it'\''s'"
        );
        assert_eq!(
            playbook_command("scenarios/thin-content.md").unwrap(),
            "spiderhead scenario-show --name thin-content"
        );
        assert_eq!(playbook_command(""), None);
    }
}
