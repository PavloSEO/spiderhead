//! Render a `spiderhead.deck/1` document as a static 16:9 report deck in one HTML file.
//!
//! Page order: summary, slides, method, appendix. The deck places the values it is
//! given; it computes chart geometry and table pages, never a statistic.

use serde_json::Value;

use crate::traffic_dashboard::{comma_group, Brand};
use crate::values::html_escape;

mod chart;
mod css;
mod model;
pub mod templates;

use model::{Deck, Slide, Table, Visual};

/// The `schema` value a renderable deck document must carry.
pub const SCHEMA: &str = "spiderhead.deck/1";

const APPENDIX_ROWS: usize = 18;
const METHOD_ITEMS: usize = 10;

/// Chart canvas sizes in CSS pixels, matching the column widths in the stylesheet.
const SIDE_CHART: (f64, f64) = (740.0, 560.0);
const WIDE_CHART: (f64, f64) = (1150.0, 490.0);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Lang {
    En,
    Ru,
}

/// Fixed words of the deck.
struct Words {
    source: &'static str,
    page: &'static str,
    method: &'static str,
    appendix: &'static str,
    no_data: &'static str,
    compared_with: &'static str,
}

impl Lang {
    fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ru => "ru",
        }
    }

    fn words(self) -> Words {
        match self {
            Lang::En => Words {
                source: "Source",
                page: "Page",
                method: "Method",
                appendix: "Appendix",
                no_data: "No data",
                compared_with: "compared with",
            },
            Lang::Ru => Words {
                source: "Источник",
                page: "Стр.",
                method: "Методика",
                appendix: "Приложение",
                no_data: "Нет данных",
                compared_with: "в сравнении с",
            },
        }
    }

    /// Up to two decimals, grouped the way the language writes numbers.
    fn number(self, value: f64) -> String {
        let mut text = format!("{value:.2}");
        if text.contains('.') {
            text = text.trim_end_matches('0').trim_end_matches('.').to_owned();
        }
        let grouped = comma_group(&text);
        match self {
            Lang::En => grouped,
            Lang::Ru => grouped.replace(',', "\u{a0}").replace('.', ","),
        }
    }
}

/// Check a deck document; the error names the slide index and the field.
pub fn validate(document: &Value) -> Result<(), String> {
    model::parse(document).map(|_| ())
}

/// Render a deck document as one self-contained, print-ready HTML file.
pub fn render_html(document: &Value, brand: &Brand) -> Result<String, String> {
    let deck = model::parse(document)?;
    let renderer = Renderer {
        deck: &deck,
        brand,
        words: deck.lang.words(),
    };
    let mut pages = vec![renderer.first_page()];
    for slide in &deck.slides {
        pages.push(renderer.slide(slide, &slide.title, &slide.visual, None));
    }
    for items in deck.method.chunks(METHOD_ITEMS) {
        pages.push(renderer.method_page(items));
    }
    for slide in &deck.appendix {
        renderer.appendix(slide, &mut pages);
    }
    let body: String = pages
        .iter()
        .enumerate()
        .map(|(index, page)| renderer.sheet(page, index + 1))
        .collect();
    Ok(format!(
        "<!DOCTYPE html>\n<html lang=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>{}</title>\n<style>{}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        deck.lang.code(),
        html_escape(&deck.title),
        css::stylesheet(brand)
    ))
}

/// One page before numbering: its content and the start of its footer line.
struct Page {
    body: String,
    origin: Option<String>,
}

struct Renderer<'a> {
    deck: &'a Deck,
    brand: &'a Brand,
    words: Words,
}

fn list(items: &[String], class: &str) -> String {
    if items.is_empty() {
        return String::new();
    }
    let rows: String = items
        .iter()
        .map(|item| format!("<li>{}</li>", html_escape(item)))
        .collect();
    format!("<ul class=\"{class}\">{rows}</ul>")
}

fn table_html(table: &Table, rows: &[Vec<model::Cell>], with_total: bool, class: &str) -> String {
    let align = |index: usize, numeric: bool| {
        if numeric || table.columns.get(index).is_some_and(|c| c.right) {
            " class=\"num\""
        } else {
            ""
        }
    };
    let row = |cells: &[model::Cell], row_class: &str| {
        let cells: String = cells
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                format!(
                    "<td{}>{}</td>",
                    align(i, cell.numeric),
                    html_escape(&cell.text)
                )
            })
            .collect();
        format!("<tr{row_class}>{cells}</tr>")
    };
    let head: String = table
        .columns
        .iter()
        .enumerate()
        .map(|(i, column)| format!("<th{}>{}</th>", align(i, false), html_escape(&column.label)))
        .collect();
    let mut body: String = rows.iter().map(|cells| row(cells, "")).collect();
    if let Some(total) = table.total.as_deref().filter(|_| with_total) {
        body.push_str(&row(total, " class=\"total\""));
    }
    format!("<table class=\"{class}\"><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table>")
}

impl Renderer<'_> {
    fn period(&self) -> String {
        match &self.deck.compare_label {
            Some(compare) => format!(
                "{}, {} {compare}",
                self.deck.period, self.words.compared_with
            ),
            None => self.deck.period.clone(),
        }
    }

    fn sheet(&self, page: &Page, number: usize) -> String {
        let mut footer: Vec<String> = Vec::new();
        footer.extend(page.origin.clone());
        footer.push(self.deck.site.clone());
        footer.push(self.period());
        format!(
            "<section class=\"page\">{}<footer><span>{}</span><span>{} {number}</span></footer>\
             </section>\n",
            page.body,
            html_escape(&footer.join(" · ")),
            self.words.page
        )
    }

    fn first_page(&self) -> Page {
        let publisher = format!("{} {}", self.brand.name, self.brand.logo_text);
        let publisher = publisher.trim();
        let publisher = if publisher.is_empty() {
            String::new()
        } else {
            format!("<p class=\"publisher\">{}</p>", html_escape(publisher))
        };
        Page {
            body: format!(
                "{publisher}<p class=\"site\">{}</p><h1>{}</h1><p class=\"period\">{}</p>{}",
                html_escape(&self.deck.site),
                html_escape(&self.deck.title),
                html_escape(&self.period()),
                list(&self.deck.summary, "summary")
            ),
            origin: None,
        }
    }

    fn method_page(&self, items: &[String]) -> Page {
        Page {
            body: format!("<h2>{}</h2>{}", self.words.method, list(items, "points")),
            origin: None,
        }
    }

    fn appendix(&self, slide: &Slide, pages: &mut Vec<Page>) {
        let prefix = Some(self.words.appendix);
        let Visual::Table(table) = &slide.visual else {
            pages.push(self.slide(slide, &slide.title, &slide.visual, prefix));
            return;
        };
        let chunks: Vec<&[Vec<model::Cell>]> = if table.rows.is_empty() {
            vec![&[]]
        } else {
            table.rows.chunks(APPENDIX_ROWS).collect()
        };
        for (index, rows) in chunks.iter().enumerate() {
            let title = if chunks.len() > 1 {
                format!("{} ({}/{})", slide.title, index + 1, chunks.len())
            } else {
                slide.title.clone()
            };
            let html = table_html(table, rows, index + 1 == chunks.len(), "appendix");
            pages.push(self.layout(slide, &title, Some(html), prefix));
        }
    }

    fn slide(&self, slide: &Slide, title: &str, visual: &Visual, prefix: Option<&str>) -> Page {
        let wide = slide.kpis.is_empty() && slide.points.is_empty();
        let html = match visual {
            Visual::None => None,
            Visual::Chart(chart) => {
                let size = if wide { WIDE_CHART } else { SIDE_CHART };
                Some(chart::svg(
                    chart,
                    size,
                    self.deck.lang,
                    &self.brand.accent,
                    title,
                ))
            }
            Visual::Table(table) => Some(table_html(table, &table.rows, true, "data")),
            Visual::Unavailable(reason) => Some(format!(
                "<p class=\"unavailable\">{}: {}</p>",
                self.words.no_data,
                html_escape(reason)
            )),
        };
        self.layout(slide, title, html, prefix)
    }

    /// Two columns when there is both text and a visual, otherwise full width.
    fn layout(
        &self,
        slide: &Slide,
        title: &str,
        visual: Option<String>,
        prefix: Option<&str>,
    ) -> Page {
        let heading = format!("<h2>{}</h2>", html_escape(title));
        let kpis: String = slide
            .kpis
            .iter()
            .map(|kpi| {
                let delta = kpi.delta.as_ref().map_or_else(String::new, |delta| {
                    let class = match delta.good {
                        Some(true) => "good",
                        Some(false) => "bad",
                        None => "flat",
                    };
                    format!(
                        " <span class=\"delta {class}\">{}</span>",
                        html_escape(&delta.text)
                    )
                });
                let note = kpi.note.as_ref().map_or_else(String::new, |note| {
                    format!("<p class=\"note\">{}</p>", html_escape(note))
                });
                format!(
                    "<div class=\"kpi\"><p><span class=\"figure\">{}</span>{delta}</p>\
                     <p class=\"label\">{}</p>{note}</div>",
                    html_escape(&kpi.value),
                    html_escape(&kpi.label)
                )
            })
            .collect();
        let kpis = if kpis.is_empty() {
            kpis
        } else {
            format!("<div class=\"kpis\">{kpis}</div>")
        };
        let text = format!("{kpis}{}", list(&slide.points, "points"));
        let body = match visual {
            None => format!("{heading}{text}"),
            Some(visual) if text.is_empty() => format!("{heading}{visual}"),
            Some(visual) => format!(
                "<div class=\"columns\"><div class=\"side\">{heading}{text}</div>\
                 <div class=\"visual\">{visual}</div></div>"
            ),
        };
        let source = format!("{}: {}", self.words.source, slide.source);
        let origin = match prefix {
            Some(prefix) => format!("{prefix} · {source}"),
            None => source,
        };
        Page {
            body,
            origin: Some(origin),
        }
    }
}
