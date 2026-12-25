//! Report templates. Each one turns the answer of a SpiderHead command into a
//! deck: conclusions first, one chart or table per slide, details in the appendix.
//! A template never measures anything; what is missing stays "not measured".

use serde_json::{json, Value};

use super::SCHEMA;

mod site_audit;

/// Language of the finished report.
#[derive(Clone, Copy, PartialEq)]
pub enum ReportLang {
    /// English.
    En,
    /// Russian.
    Ru,
}

impl ReportLang {
    /// `en` or `ru`.
    pub fn parse(code: &str) -> Result<Self, String> {
        match code {
            "en" => Ok(Self::En),
            "ru" => Ok(Self::Ru),
            other => Err(format!("lang must be en or ru, not {other:?}")),
        }
    }

    fn pick<'a>(self, en: &'a str, ru: &'a str) -> &'a str {
        match self {
            Self::En => en,
            Self::Ru => ru,
        }
    }
}

/// One ready report.
pub struct Template {
    /// Name used on the command line.
    pub id: &'static str,
    /// The question the report answers.
    pub question: &'static str,
    /// Who reads it.
    pub reader: &'static str,
    /// The command whose JSON answer the template takes.
    pub input: &'static str,
    build: fn(&Value, ReportLang) -> Result<Value, String>,
}

/// Every template, in the order a project usually needs them.
pub const TEMPLATES: &[Template] = &[Template {
    id: "site-audit",
    question: "What is wrong with the site, and what to fix first?",
    reader: "site owner, SEO specialist",
    input: "audit-brief",
    build: site_audit::build,
}];

/// Build the deck document of one template from its input.
pub fn build(id: &str, input: &Value, lang: ReportLang) -> Result<Value, String> {
    let template = TEMPLATES.iter().find(|t| t.id == id).ok_or_else(|| {
        let known: Vec<&str> = TEMPLATES.iter().map(|t| t.id).collect();
        format!("unknown template {id:?}; choose from {}", known.join(", "))
    })?;
    if input["ok"] == json!(false) {
        return Err(format!(
            "the input is a refusal, not data: {}",
            input["error"].as_str().unwrap_or("no reason given")
        ));
    }
    let deck = (template.build)(input, lang)
        .map_err(|error| format!("{id} takes the answer of `{}`: {error}", template.input))?;
    super::validate(&deck).map(|()| deck)
}

/// The document frame every template fills.
struct Frame {
    title: String,
    site: String,
    period: String,
    summary: Vec<String>,
    slides: Vec<Value>,
    appendix: Vec<Value>,
    method: Vec<String>,
}

impl Frame {
    fn deck(self, lang: ReportLang) -> Value {
        json!({
            "schema": SCHEMA,
            "lang": lang.pick("en", "ru"),
            "title": self.title,
            "site": self.site,
            "period": {"label": self.period},
            "summary": self.summary,
            "slides": self.slides,
            "appendix": self.appendix,
            "method": self.method,
        })
    }
}

fn number(input: &Value, pointer: &str) -> Result<i64, String> {
    input
        .pointer(pointer)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("{pointer} is missing"))
}

/// A count with the Russian form of its noun: 1 находка, 2 находки, 5 находок.
fn count_ru(count: i64, one: &str, few: &str, many: &str) -> String {
    let form = match (count % 10, count % 100) {
        (_, 11..=14) => many,
        (1, _) => one,
        (2..=4, _) => few,
        _ => many,
    };
    format!("{count} {form}")
}

/// The site as people write it: no scheme, no closing slash.
fn bare_site(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .trim_end_matches('/')
        .to_owned()
}

/// An ISO date written out in the language of the report.
fn date(iso: &str, lang: ReportLang) -> String {
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const RU: [&str; 12] = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ];
    let mut parts = iso.splitn(3, '-').map(|part| part.parse::<usize>().ok());
    let (Some(Some(year)), Some(Some(month @ 1..=12)), Some(Some(day))) =
        (parts.next(), parts.next(), parts.next())
    else {
        return iso.to_owned();
    };
    let month = match lang {
        ReportLang::En => EN[month - 1],
        ReportLang::Ru => RU[month - 1],
    };
    format!("{day} {month} {year}")
}
