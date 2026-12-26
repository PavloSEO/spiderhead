//! `META_LANGUAGE_MISMATCH`: a title, a description or a part of the text written in another
//! language than the page declares. Titles and descriptions are too short for more than a look
//! at their script; the paragraphs of the text are told apart by their words.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::details;
use super::heuristics::stored_html;
use super::text_language::written;
use crate::audit::AuditContext;

const CHECK: &str = "META_LANGUAGE_MISMATCH";
/// Letters of a foreign script below which a text is a quoted name, not a language.
const MIN_FOREIGN_LETTERS: usize = 4;
/// Share of foreign letters that settles the matter on its own.
const FOREIGN_SHARE: f64 = 0.6;
/// Share that is enough when a page of the other language carries the same text.
const SHARED_TEXT_SHARE: f64 = 0.2;
/// Latin words that make a description on a non-Latin page untranslated.
const MIN_LATIN_WORDS: usize = 5;
/// Share of the text in another language below which it is an odd line.
const MIN_TEXT_SHARE: f64 = 0.02;
/// Characters of that text shown in a finding.
const SAMPLE_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Script {
    Latin,
    Cyrillic,
    Greek,
    Arabic,
    Hebrew,
    Devanagari,
    Thai,
    Georgian,
    Armenian,
    Hangul,
    Kana,
    Han,
}

use Script::*;

pub(super) fn script_of(c: char) -> Option<Script> {
    Some(match c {
        '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => Greek,
        '\u{0400}'..='\u{052F}' => Cyrillic,
        '\u{0531}'..='\u{058F}' => Armenian,
        '\u{0590}'..='\u{05FF}' => Hebrew,
        '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' => Arabic,
        '\u{0900}'..='\u{097F}' => Devanagari,
        '\u{0E00}'..='\u{0E7F}' => Thai,
        '\u{10A0}'..='\u{10FF}' => Georgian,
        '\u{1100}'..='\u{11FF}' | '\u{AC00}'..='\u{D7A3}' => Hangul,
        '\u{3041}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9D}' => Kana,
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' => Han,
        c if c.is_alphabetic() && c < '\u{0250}' => Latin,
        '\u{1E00}'..='\u{1EFF}' => Latin,
        _ => return None,
    })
}

/// Scripts a language is written in; `None` for a language this check does not judge,
/// including those with more than one official script.
pub(super) fn scripts_of(language: &str) -> Option<&'static [Script]> {
    Some(match language {
        "en" | "es" | "pt" | "fr" | "de" | "it" | "nl" | "pl" | "cs" | "sk" | "sl" | "hr"
        | "ro" | "hu" | "fi" | "sv" | "da" | "no" | "nb" | "nn" | "et" | "lv" | "lt" | "tr"
        | "id" | "ms" | "vi" | "ca" | "eu" | "gl" | "sq" | "is" | "ga" | "mt" | "af" => &[Latin],
        "ru" | "uk" | "be" | "bg" | "mk" | "ky" | "tg" => &[Cyrillic],
        "ja" => &[Kana, Han],
        "zh" => &[Han],
        "ko" => &[Hangul, Han],
        "el" => &[Greek],
        "ar" | "fa" | "ur" => &[Arabic],
        "he" => &[Hebrew],
        "hi" | "mr" | "ne" => &[Devanagari],
        "th" => &[Thai],
        "ka" => &[Georgian],
        "hy" => &[Armenian],
        _ => return None,
    })
}

/// The dominant script a text uses that `native` does not, with its letter count and share.
fn foreign_script(text: &str, native: &[Script]) -> Option<(Script, usize, f64)> {
    let mut counts: HashMap<Script, usize> = HashMap::new();
    let mut letters = 0usize;
    for script in text.chars().filter_map(script_of) {
        letters += 1;
        // Names and terms in Latin letters belong in any language.
        if script != Latin && !native.contains(&script) {
            *counts.entry(script).or_default() += 1;
        }
    }
    let foreign: usize = counts.values().sum();
    let script = *counts.iter().max_by_key(|(_, count)| **count)?.0;
    (foreign >= MIN_FOREIGN_LETTERS).then(|| (script, foreign, foreign as f64 / letters as f64))
}

/// Whether a description on a page of a non-Latin language has no word of that language.
fn untranslated_latin(text: &str, native: &[Script]) -> bool {
    !native.contains(&Latin)
        && !text
            .chars()
            .filter_map(script_of)
            .any(|script| native.contains(&script))
        && text
            .split_whitespace()
            .filter(|word| word.chars().any(|c| script_of(c) == Some(Latin)))
            .count()
            >= MIN_LATIN_WORDS
}

/// The declared `<html lang>` of each stored page, as a primary language subtag.
fn page_languages(ctx: &AuditContext) -> HashMap<String, String> {
    let Some(con) = ctx.scan.as_ref() else {
        return HashMap::new();
    };
    let Ok(mut statement) = con.prepare(
        "SELECT u.url,json_extract(c.payload_json,'$.html_lang') FROM context_items c \
         JOIN urls u ON u.url_id=json_extract(c.payload_json,'$.page_url_id') \
         WHERE c.kind='language_evidence' \
         AND json_extract(c.payload_json,'$.html_lang') IS NOT NULL",
    ) else {
        return HashMap::new();
    };
    statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map(|rows| {
            rows.flatten()
                .map(|(url, lang)| {
                    let primary = lang.trim().split(['-', '_']).next().unwrap_or("");
                    (url, primary.to_lowercase())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `META_LANGUAGE_MISMATCH` over the indexable pages of a native scan.
pub fn check_meta_language(ctx: &mut AuditContext) {
    let languages = page_languages(ctx);
    let mut found = judge(ctx, &languages);
    found.extend(judge_text(ctx, &languages));
    report(ctx, found);
}

/// What was found on a page, by its address.
type Found = Vec<(String, Map<String, Value>)>;

/// One finding for a page: an audit keeps one per check and address, so what else was found
/// there goes into `also`.
fn report(ctx: &mut AuditContext, found: Found) {
    let mut pages: IndexMap<String, Map<String, Value>> = IndexMap::new();
    for (url, detail) in found {
        match pages.get_mut(&url) {
            None => {
                pages.insert(url, detail);
            }
            Some(first) => {
                let also = first
                    .entry("also")
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(list) = also.as_array_mut() {
                    list.push(Value::Object(detail));
                }
            }
        }
    }
    for (url, detail) in pages {
        ctx.add(CHECK, Some(&url), detail);
    }
}

/// Paragraphs of the stored page in another language than the one it declares.
fn judge_text(ctx: &mut AuditContext, languages: &HashMap<String, String>) -> Found {
    let (mut found, mut unread, mut last_reason) = (Vec::new(), 0usize, String::new());
    for i in ctx.indexable_html_pages() {
        let url = &ctx.pages[i].url;
        let Some(language) = languages.get(url).filter(|l| scripts_of(l).is_some()) else {
            continue;
        };
        let html = match stored_html(ctx, url) {
            Ok(html) => html,
            Err(reason) => {
                unread += 1;
                last_reason = reason;
                continue;
            }
        };
        let Some(page) = written(&html, language) else {
            continue;
        };
        let Some((text, other)) = page.sample else {
            continue;
        };
        let share = page.foreign as f64 / page.letters as f64;
        if share < MIN_TEXT_SHARE {
            continue;
        }
        let sample: String = text.chars().take(SAMPLE_CHARS).collect();
        let detail = details([
            ("field", Value::from("text")),
            ("text", Value::from(sample)),
            ("page_language", Value::from(language.as_str())),
            ("text_language", Value::from(other)),
            ("share_percent", Value::from((share * 100.0).round() as i64)),
        ]);
        found.push((url.clone(), detail));
    }
    if unread > 0 {
        ctx.skip(
            CHECK,
            &format!("the text of {unread} pages was not read: {last_reason}"),
        );
    }
    found
}

fn judge(ctx: &mut AuditContext, languages: &HashMap<String, String>) -> Found {
    let pages: Vec<(usize, &str, &'static [Script])> = ctx
        .indexable_html_pages()
        .into_iter()
        .filter_map(|i| {
            let language = languages.get(&ctx.pages[i].url)?;
            Some((i, language.as_str(), scripts_of(language)?))
        })
        .collect();
    if pages.is_empty() {
        ctx.skip(
            CHECK,
            "no page declares a language this check can tell apart by script (native crawl only)",
        );
        return Vec::new();
    }
    let mut found = Vec::new();
    for field in ["title", "meta_description"] {
        // The first page whose own language uses the script of a text.
        let mut owners: HashMap<&str, &str> = HashMap::new();
        for (i, _, native) in &pages {
            let text = ctx.pages[*i].text(field).trim();
            if native[0] != Latin
                && text
                    .chars()
                    .filter_map(script_of)
                    .any(|s| native.contains(&s))
            {
                owners.entry(text).or_insert(ctx.pages[*i].url.as_str());
            }
        }
        for (i, language, native) in &pages {
            let page = &ctx.pages[*i];
            let text = page.text(field).trim();
            let same_text = owners.get(text).filter(|url| **url != page.url);
            let script = match foreign_script(text, native) {
                Some((script, _, share))
                    if share >= FOREIGN_SHARE
                        || (share >= SHARED_TEXT_SHARE && same_text.is_some()) =>
                {
                    script
                }
                _ if field == "meta_description" && untranslated_latin(text, native) => Latin,
                _ => continue,
            };
            let mut detail = details([
                ("field", Value::from(field)),
                ("text", Value::from(text)),
                ("page_language", Value::from(*language)),
                ("text_script", Value::from(format!("{script:?}"))),
            ]);
            if let Some(url) = same_text {
                detail.insert("same_text_on".into(), Value::from(*url));
            }
            found.push((page.url.clone(), detail));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::Page;

    fn audit(rows: &[(&str, &str, &str, &str)]) -> Vec<(String, String, String)> {
        let pages = rows
            .iter()
            .map(|(url, _, title, description)| {
                let mut page = Page {
                    url: (*url).to_owned(),
                    status_code: Some(200),
                    content_type: "text/html".to_owned(),
                    indexability: "Indexable".to_owned(),
                    ..Page::default()
                };
                page.rec.insert("title", (*title).into());
                page.rec.insert("meta_description", (*description).into());
                page
            })
            .collect();
        let languages = rows
            .iter()
            .map(|(url, language, ..)| ((*url).to_owned(), (*language).to_owned()))
            .collect();
        let mut ctx = AuditContext::new(pages);
        let found = judge(&mut ctx, &languages);
        report(&mut ctx, found);
        ctx.issues
            .recent()
            .iter()
            .map(|issue| {
                let text = |key: &str| issue.details[key].as_str().unwrap_or("").to_owned();
                (
                    issue.target_url.clone().unwrap_or_default(),
                    text("field"),
                    text("text_script"),
                )
            })
            .collect()
    }

    #[test]
    fn a_foreign_title_or_description_is_found() {
        let shared = "SpiderHeadデスクトップアプリ：早期版 | SpiderHead";
        let found = audit(&[
            ("/ja", "ja", shared, "早期版のデスクトップアプリです"),
            ("/pt", "pt", shared, "Aplicativo de desktop"),
            (
                "/es",
                "es",
                "Registro de cambios",
                "公開された変更をすべて掲載しています。",
            ),
            (
                "/ru",
                "ru",
                "О программе",
                "A crawler that audits sites of any size",
            ),
        ]);
        let expect = |url: &str, field: &str, script: &str| {
            (url.to_owned(), field.to_owned(), script.to_owned())
        };
        assert_eq!(
            found,
            [
                expect("/pt", "title", "Kana"),
                expect("/es", "meta_description", "Kana"),
                expect("/ru", "meta_description", "Latin"),
            ]
        );
    }

    #[test]
    fn names_and_terms_in_another_script_are_not_a_mismatch() {
        let found = audit(&[
            (
                "/en",
                "en",
                "Yandex Wordstat (Яндекс Вордстат)",
                "How the π constant is used",
            ),
            (
                "/ru",
                "ru",
                "robots.txt | SpiderHead",
                "Файл robots.txt и его правила",
            ),
            ("/ja", "ja", "Google Search Console", "SEO"),
            ("/sr", "sr", "Мапа сајта", "Опис странице"),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }
}
