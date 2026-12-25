//! The typed deck document: parsing is the validation.

use serde_json::{Map, Value};

use super::{Lang, SCHEMA};

const MAIN_ROWS: usize = 8;
const MAX_ITEMS: usize = 3;

pub(super) struct Deck {
    pub lang: Lang,
    pub title: String,
    pub site: String,
    pub period: String,
    pub compare_label: Option<String>,
    pub summary: Vec<String>,
    pub slides: Vec<Slide>,
    pub appendix: Vec<Slide>,
    pub method: Vec<String>,
}

pub(super) struct Slide {
    pub title: String,
    pub points: Vec<String>,
    pub kpis: Vec<Kpi>,
    pub visual: Visual,
    pub source: String,
}

pub(super) struct Kpi {
    pub label: String,
    pub value: String,
    pub delta: Option<Delta>,
    pub note: Option<String>,
}

pub(super) struct Delta {
    pub text: String,
    pub good: Option<bool>,
}

pub(super) enum Visual {
    None,
    Chart(Chart),
    Table(Table),
    Unavailable(String),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Line,
    Bar,
}

#[derive(Clone, Copy)]
pub(super) enum Role {
    Accent,
    Previous,
    Google,
    Yandex,
    Neutral,
}

pub(super) struct Chart {
    pub kind: Kind,
    pub labels: Vec<String>,
    pub series: Vec<Series>,
    pub unit: Option<String>,
}

pub(super) struct Series {
    pub name: String,
    pub values: Vec<Option<f64>>,
    pub role: Role,
}

pub(super) struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub total: Option<Vec<Cell>>,
}

pub(super) struct Column {
    pub label: String,
    pub right: bool,
}

pub(super) struct Cell {
    pub text: String,
    pub numeric: bool,
}

fn object<'a>(value: &'a Value, at: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{at}: must be an object"))
}

/// A field that is present and not `null`.
fn present<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| !value.is_null())
}

fn text(value: Option<&Value>, at: &str) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("{at}: must be a non-empty string"))
}

fn optional_text(map: &Map<String, Value>, key: &str, at: &str) -> Result<Option<String>, String> {
    present(map, key)
        .map(|value| text(Some(value), &format!("{at}{key}")))
        .transpose()
}

fn array<'a>(value: Option<&'a Value>, at: &str) -> Result<&'a [Value], String> {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{at}: must be an array"))
}

fn strings(value: Option<&Value>, at: &str) -> Result<Vec<String>, String> {
    array(value, at)?
        .iter()
        .enumerate()
        .map(|(i, item)| text(Some(item), &format!("{at}[{i}]")))
        .collect()
}

pub(super) fn parse(document: &Value) -> Result<Deck, String> {
    let root = object(document, "document")?;
    if root.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err(format!("schema: must be \"{SCHEMA}\""));
    }
    let lang = match root.get("lang").and_then(Value::as_str) {
        Some("en") => Lang::En,
        Some("ru") => Lang::Ru,
        _ => return Err("lang: must be \"en\" or \"ru\"".to_owned()),
    };
    let period = object(root.get("period").unwrap_or(&Value::Null), "period")?;
    let summary = strings(root.get("summary"), "summary")?;
    if !(3..=5).contains(&summary.len()) {
        return Err(format!(
            "summary: needs 3 to 5 strings, got {}",
            summary.len()
        ));
    }
    let slides = |items: &[Value], name: &str, main: bool| -> Result<Vec<Slide>, String> {
        items
            .iter()
            .enumerate()
            .map(|(i, item)| slide(item, &format!("{name}[{i}]"), lang, main))
            .collect()
    };
    let appendix = match present(root, "appendix") {
        Some(value) => slides(array(Some(value), "appendix")?, "appendix", false)?,
        None => Vec::new(),
    };
    Ok(Deck {
        lang,
        title: text(root.get("title"), "title")?,
        site: text(root.get("site"), "site")?,
        period: text(period.get("label"), "period.label")?,
        compare_label: optional_text(period, "compare_label", "period.")?,
        summary,
        slides: slides(array(root.get("slides"), "slides")?, "slides", true)?,
        appendix,
        method: strings(root.get("method"), "method")?,
    })
}

fn slide(value: &Value, at: &str, lang: Lang, main: bool) -> Result<Slide, String> {
    let map = object(value, at)?;
    let title = text(map.get("title"), &format!("{at}.title"))?;
    let points = match present(map, "points") {
        Some(value) => strings(Some(value), &format!("{at}.points"))?,
        None => Vec::new(),
    };
    if points.len() > MAX_ITEMS {
        return Err(format!("{at}.points: at most {MAX_ITEMS} are allowed"));
    }
    let kpis = match present(map, "kpis") {
        Some(value) => array(Some(value), &format!("{at}.kpis"))?,
        None => &[],
    };
    if kpis.len() > MAX_ITEMS {
        return Err(format!("{at}.kpis: at most {MAX_ITEMS} are allowed"));
    }
    let kpis = kpis
        .iter()
        .enumerate()
        .map(|(i, item)| kpi(item, &format!("{at}.kpis[{i}]"), lang))
        .collect::<Result<Vec<_>, _>>()?;
    let source = text(map.get("source"), &format!("{at}.source"))?;
    if source.contains('\n') {
        return Err(format!("{at}.source: must be one line"));
    }
    let chart = present(map, "chart")
        .map(|value| chart(value, &format!("{at}.chart")))
        .transpose()?;
    let table = present(map, "table")
        .map(|value| table(value, &format!("{at}.table"), lang))
        .transpose()?;
    if chart.is_some() && table.is_some() {
        return Err(format!(
            "{at}.table: a slide takes a chart or a table, not both"
        ));
    }
    if main && table.as_ref().is_some_and(|t| t.rows.len() > MAIN_ROWS) {
        return Err(format!(
            "{at}.table.rows: at most {MAIN_ROWS} rows on a slide; move longer tables to the appendix"
        ));
    }
    let visual = match (
        optional_text(map, "unavailable", &format!("{at}."))?,
        chart,
        table,
    ) {
        (Some(reason), _, _) => Visual::Unavailable(reason),
        (None, Some(chart), _) => Visual::Chart(chart),
        (None, None, Some(table)) => Visual::Table(table),
        (None, None, None) => Visual::None,
    };
    Ok(Slide {
        title,
        points,
        kpis,
        visual,
        source,
    })
}

/// A string as written, or a number formatted for the deck language.
fn cell(value: &Value, at: &str, lang: Lang) -> Result<Cell, String> {
    let (text, numeric) = match value {
        Value::Null => ("–".to_owned(), false),
        Value::String(text) => (text.clone(), false),
        Value::Number(number) => (
            number.as_f64().map_or_else(String::new, |n| lang.number(n)),
            true,
        ),
        _ => return Err(format!("{at}: must be a string, a number or null")),
    };
    Ok(Cell { text, numeric })
}

fn kpi(value: &Value, at: &str, lang: Lang) -> Result<Kpi, String> {
    let map = object(value, at)?;
    let figure = present(map, "value").ok_or_else(|| format!("{at}.value: is required"))?;
    let delta = match present(map, "delta") {
        Some(value) => {
            let delta = object(value, &format!("{at}.delta"))?;
            let good = match present(delta, "good") {
                Some(Value::Bool(good)) => Some(*good),
                Some(_) => return Err(format!("{at}.delta.good: must be true, false or null")),
                None => None,
            };
            Some(Delta {
                text: text(delta.get("text"), &format!("{at}.delta.text"))?,
                good,
            })
        }
        None => None,
    };
    Ok(Kpi {
        label: text(map.get("label"), &format!("{at}.label"))?,
        value: cell(figure, &format!("{at}.value"), lang)?.text,
        delta,
        note: optional_text(map, "note", &format!("{at}."))?,
    })
}

fn chart(value: &Value, at: &str) -> Result<Chart, String> {
    let map = object(value, at)?;
    let kind = match map.get("kind").and_then(Value::as_str) {
        Some("line") => Kind::Line,
        Some("bar") => Kind::Bar,
        _ => return Err(format!("{at}.kind: must be \"line\" or \"bar\"")),
    };
    let labels = strings(map.get("labels"), &format!("{at}.labels"))?;
    if labels.is_empty() {
        return Err(format!("{at}.labels: must not be empty"));
    }
    let series = array(map.get("series"), &format!("{at}.series"))?
        .iter()
        .enumerate()
        .map(|(i, item)| series(item, &format!("{at}.series[{i}]"), i, labels.len()))
        .collect::<Result<Vec<_>, _>>()?;
    if series.is_empty() {
        return Err(format!("{at}.series: must not be empty"));
    }
    Ok(Chart {
        kind,
        labels,
        series,
        unit: optional_text(map, "unit", &format!("{at}."))?,
    })
}

fn series(value: &Value, at: &str, index: usize, count: usize) -> Result<Series, String> {
    let map = object(value, at)?;
    let values = array(map.get("values"), &format!("{at}.values"))?;
    if values.len() != count {
        return Err(format!(
            "{at}.values: expected {count} values to match the labels, got {}",
            values.len()
        ));
    }
    let values = values
        .iter()
        .enumerate()
        .map(|(i, value)| match value {
            Value::Null => Ok(None),
            _ => value
                .as_f64()
                .filter(|v| *v >= 0.0)
                .map(Some)
                .ok_or_else(|| format!("{at}.values[{i}]: must be a number of 0 or more, or null")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let role = match present(map, "role").map(Value::as_str) {
        None if index == 0 => Role::Accent,
        None => Role::Neutral,
        Some(Some("accent")) => Role::Accent,
        Some(Some("previous")) => Role::Previous,
        Some(Some("google")) => Role::Google,
        Some(Some("yandex")) => Role::Yandex,
        Some(Some("neutral")) => Role::Neutral,
        Some(_) => {
            return Err(format!(
                "{at}.role: must be accent, previous, google, yandex or neutral"
            ))
        }
    };
    Ok(Series {
        name: text(map.get("name"), &format!("{at}.name"))?,
        values,
        role,
    })
}

fn table(value: &Value, at: &str, lang: Lang) -> Result<Table, String> {
    let map = object(value, at)?;
    let columns = array(map.get("columns"), &format!("{at}.columns"))?
        .iter()
        .enumerate()
        .map(|(i, item)| -> Result<Column, String> {
            let at = format!("{at}.columns[{i}]");
            let column = object(item, &at)?;
            let right = match present(column, "align").map(Value::as_str) {
                None | Some(Some("left")) => false,
                Some(Some("right")) => true,
                Some(_) => return Err(format!("{at}.align: must be \"left\" or \"right\"")),
            };
            Ok(Column {
                label: text(column.get("label"), &format!("{at}.label"))?,
                right,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if columns.is_empty() {
        return Err(format!("{at}.columns: must not be empty"));
    }
    let row = |value: &Value, at: &str| -> Result<Vec<Cell>, String> {
        let cells = array(Some(value), at)?;
        if cells.len() != columns.len() {
            return Err(format!(
                "{at}: expected {} cells to match the columns, got {}",
                columns.len(),
                cells.len()
            ));
        }
        cells
            .iter()
            .enumerate()
            .map(|(i, value)| cell(value, &format!("{at}[{i}]"), lang))
            .collect()
    };
    let rows = array(map.get("rows"), &format!("{at}.rows"))?
        .iter()
        .enumerate()
        .map(|(i, value)| row(value, &format!("{at}.rows[{i}]")))
        .collect::<Result<Vec<_>, _>>()?;
    let total = present(map, "total")
        .map(|value| row(value, &format!("{at}.total")))
        .transpose()?;
    Ok(Table {
        columns,
        rows,
        total,
    })
}
