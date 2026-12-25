//! Where every command belongs and the words people search it by, in English and
//! Russian. `data/command_guide.json` is the one place for both.

use std::sync::OnceLock;

use serde::Deserialize;

use crate::handlers::control::{summary_of, tool_reference};

/// Who a section is for; `--for` takes one of these.
pub const ROLES: [&str; 5] = ["seo", "webmaster", "developer", "devops", "marketer"];

#[derive(Deserialize)]
pub struct Guide {
    pub sections: Vec<Section>,
    pub commands: Vec<Entry>,
}

/// One task area of the first `--help` screen.
#[derive(Deserialize)]
pub struct Section {
    pub id: String,
    pub task: String,
    #[serde(rename = "for")]
    pub roles: Vec<String>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub command: String,
    pub section: String,
    pub en: Vec<String>,
    pub ru: Vec<String>,
    /// A line that runs as it stands once the invented values are replaced.
    pub example: String,
}

/// A command that answers a search.
pub struct Match {
    pub entry: &'static Entry,
    /// Whether it holds every word that was asked for.
    pub complete: bool,
}

pub fn guide() -> &'static Guide {
    static GUIDE: OnceLock<Guide> = OnceLock::new();
    GUIDE.get_or_init(|| {
        serde_json::from_str(include_str!("../data/command_guide.json"))
            .unwrap_or_else(|error| unreachable!("embedded command guide: {error}"))
    })
}

impl Guide {
    pub fn of_section(&self, id: &str) -> impl Iterator<Item = &Entry> {
        let id = id.to_owned();
        self.commands
            .iter()
            .filter(move |entry| entry.section == id)
    }
}

/// Words that name no task.
const FILLER: [&str; 42] = [
    "which",
    "where",
    "are",
    "my",
    "me",
    "какие",
    "какая",
    "какой",
    "никто",
    "ко",
    "меня",
    "есть",
    "the",
    "for",
    "and",
    "how",
    "what",
    "with",
    "from",
    "get",
    "see",
    "find",
    "show",
    "check",
    "site",
    "website",
    "page",
    "как",
    "что",
    "для",
    "или",
    "мне",
    "мой",
    "это",
    "все",
    "найти",
    "показать",
    "посмотреть",
    "проверить",
    "узнать",
    "сайт",
    "сайта",
];

/// The part of a word that survives its endings: ссылки → ссыл, positions → positio.
fn stem(word: &str) -> String {
    let letters: Vec<char> = word.chars().collect();
    let keep = if letters.len() > 4 {
        (letters.len() - 2).max(4)
    } else {
        letters.len()
    };
    letters[..keep].iter().collect()
}

fn words(query: &str) -> Vec<String> {
    let all: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 1)
        .map(str::to_owned)
        .collect();
    let meaningful: Vec<String> = all
        .iter()
        .filter(|word| !FILLER.contains(&word.as_str()))
        .cloned()
        .collect();
    let chosen = if meaningful.is_empty() {
        all
    } else {
        meaningful
    };
    chosen.iter().map(|word| stem(word)).collect()
}

/// Whether a word of `text` starts with `stem`.
fn holds(text: &str, stem: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|word| word.starts_with(stem))
}

/// Commands for a task in plain words, best first.
pub fn find(query: &str) -> Vec<Match> {
    let stems = words(query);
    let asked = query.trim().to_lowercase();
    let mut found: Vec<(usize, usize, usize, &'static Entry)> = Vec::new();
    for (order, entry) in guide().commands.iter().enumerate() {
        let phrases = entry.en.iter().chain(&entry.ru);
        let phrases: Vec<String> = phrases.map(|phrase| phrase.to_lowercase()).collect();
        let about = summary_of(&entry.command)
            .unwrap_or_default()
            .to_lowercase();
        let (mut covered, mut score) = (0, 0);
        for stem in &stems {
            let points = 3 * usize::from(phrases.iter().any(|phrase| holds(phrase, stem)))
                + 2 * usize::from(holds(&entry.command, stem))
                + usize::from(holds(&about, stem));
            covered += usize::from(points > 0);
            score += points;
        }
        // The whole request inside one phrase beats its words scattered over several.
        let together = phrases
            .iter()
            .any(|phrase| stems.iter().all(|stem| holds(phrase, stem)));
        let exact = phrases.contains(&asked);
        if covered > 0 {
            let bonus = 4 * usize::from(together) + 6 * usize::from(exact);
            found.push((covered, score + bonus, order, entry));
        }
    }
    found.sort_by_key(|(covered, score, order, _)| (std::cmp::Reverse((*covered, *score)), *order));
    let complete = found
        .first()
        .is_some_and(|(covered, ..)| *covered == stems.len());
    found
        .into_iter()
        .filter(|(covered, ..)| !complete || *covered == stems.len())
        .map(|(covered, .., entry)| Match {
            entry,
            complete: covered == stems.len(),
        })
        .collect()
}

/// The MCP tool of a command, when it has one.
pub fn tool_of(command: &str) -> Option<&'static str> {
    tool_reference()
        .iter()
        .find(|tool| tool["command"] == command)?["name"]
        .as_str()
}

/// The search words of a command, for the tool catalogue.
pub fn words_of(command: &str) -> String {
    guide()
        .commands
        .iter()
        .find(|entry| entry.command == command)
        .map(|entry| [entry.en.join(" "), entry.ru.join(" ")].join(" "))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words_find_the_command_in_both_languages() {
        for (query, command) in [
            ("broken links", "links-check"),
            ("битые ссылки", "links-check"),
            ("битая ссылка", "scan-broken-links"),
            ("позиции", "arsenkin-positions"),
            ("логи сервера", "log-analyze"),
            ("обойти сайт", "crawl-site"),
            ("отчёт клиенту", "report-deck"),
            ("structured data", "schema-check"),
            ("проверь мой сайт", "crawl-site"),
            ("check my site", "start"),
            ("упал трафик", "metrika-report"),
            ("какие боты ко мне ходят", "logs-bots"),
            ("страницы без внутренних ссылок", "scan-findings-page"),
        ] {
            let found: Vec<&str> = find(query)
                .iter()
                .take(6)
                .map(|m| m.entry.command.as_str())
                .collect();
            assert!(found.contains(&command), "{query}: {found:?}");
        }
        assert!(find("zzzz").is_empty());
    }

    #[test]
    fn every_command_has_a_section_words_and_an_example() {
        let guide = guide();
        for section in &guide.sections {
            assert!(guide.of_section(&section.id).count() > 0, "{}", section.id);
            assert!(section.roles.iter().all(|r| ROLES.contains(&r.as_str())));
        }
        for entry in &guide.commands {
            let name = &entry.command;
            assert!(
                guide.sections.iter().any(|s| s.id == entry.section),
                "{name}"
            );
            assert!(entry.en.len() > 1 && entry.ru.len() > 1, "{name}: words");
            assert!(entry.example.starts_with("spiderhead "), "{name}: example");
        }
    }
}
