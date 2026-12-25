//! The site audit report, from the answer of `audit-brief`.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{json, Value};
use spiderhead_formats::check_registry;

use super::{bare_site, count_ru, date, number, Frame, ReportLang};

/// Problems that get a slide of their own.
const PROBLEM_SLIDES: usize = 6;
/// Rows of a table on a slide.
const SLIDE_ROWS: usize = 8;

#[derive(Deserialize)]
struct Russian {
    title: String,
    fix: String,
}

static RUSSIAN: LazyLock<HashMap<String, Russian>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../data/check_titles_ru.json")).unwrap_or_default()
});

/// The name of a check in the language of the report, else its identifier.
fn title(check: &str, lang: ReportLang) -> String {
    if lang == ReportLang::Ru {
        if let Some(entry) = RUSSIAN.get(check) {
            return entry.title.clone();
        }
    }
    check_registry::builtin()
        .ok()
        .and_then(|registry| registry.get(check))
        .map_or_else(|| check.to_owned(), |meta| meta.message.clone())
}

fn fix(problem: &Value, check: &str, lang: ReportLang) -> Option<String> {
    match (lang, RUSSIAN.get(check)) {
        (ReportLang::Ru, Some(entry)) => Some(entry.fix.clone()),
        _ => problem["fix"].as_str().map(str::to_owned),
    }
}

fn severity(name: &str, lang: ReportLang) -> &str {
    match name {
        "critical" => lang.pick("Critical", "Критично"),
        "warning" => lang.pick("Warning", "Важно"),
        "notice" => lang.pick("Notice", "Замечание"),
        "opportunity" => lang.pick("Opportunity", "Возможность"),
        other => other,
    }
}

/// `/blog/*` as a reader writes it.
fn section(name: &str) -> &str {
    name.trim_end_matches('*')
}

/// What a crawl setting adds, in words; the agent reads the setting in the brief.
fn missing(enable: &str, lang: ReportLang) -> &'static str {
    let (en, ru) = if enable.contains("rendering.") {
        ("a crawl in a browser", "обход в браузере")
    } else if enable.contains("resources.fetch") {
        (
            "loading of images, styles and scripts",
            "загрузка картинок, стилей и скриптов",
        )
    } else if enable.contains("sitemap") {
        ("the sitemap", "карта сайта")
    } else if enable.contains("lighthouse") {
        ("speed measurements", "замеры скорости")
    } else if enable.contains("external") {
        ("a check of external links", "проверка внешних ссылок")
    } else if enable.contains("--max-urls") {
        ("a crawl of the whole site", "обход всего сайта")
    } else {
        ("details of the links", "подробности о ссылках")
    };
    match lang {
        ReportLang::En => en,
        ReportLang::Ru => ru,
    }
}

/// Where the problem sits: site sections with an example, else example pages.
fn places(problem: &Value, site: &str, lang: ReportLang) -> Value {
    let linked = problem["linked_from"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if let [one] = linked {
        let total = one["pages"].as_i64().unwrap_or(0);
        let target = one["url"].as_str().unwrap_or_default();
        return json!({
            "columns": [{"label": match lang {
                ReportLang::En => format!("Pages that link to {target}: {total}"),
                ReportLang::Ru => format!("Страницы со ссылкой на {target}: {total}"),
            }}],
            "rows": one["examples"].as_array().into_iter().flatten()
                .map(|url| json!([url])).collect::<Vec<_>>(),
        });
    }
    if !linked.is_empty() {
        // Four columns hold paths, not whole addresses.
        let short = |url: &Value| {
            let url = url.as_str().unwrap_or("–");
            url.strip_prefix(site.trim_end_matches('/'))
                .filter(|path| path.starts_with('/'))
                .unwrap_or(url)
                .to_owned()
        };
        return json!({
            "columns": [{"label": lang.pick("Address in the link", "Адрес в ссылке")},
                        {"label": lang.pick("Leads to", "Куда ведёт")},
                        {"label": lang.pick("Pages with it", "Страниц с ней"), "align": "right"},
                        {"label": lang.pick("For example", "Например")}],
            "rows": linked.iter().map(|row| json!([
                short(&row["url"]), short(&row["leads_to"]), row["pages"],
                short(&row["examples"][0]),
            ])).collect::<Vec<_>>(),
        });
    }
    let sections = problem["sections"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if sections.len() > 1 {
        let all = problem["sections_total"].as_u64().unwrap_or(0) as usize;
        let shown = sections.len().min(SLIDE_ROWS);
        let label = match lang {
            _ if all <= shown => lang.pick("Section", "Раздел").to_owned(),
            ReportLang::En => format!("Section ({shown} of {all})"),
            ReportLang::Ru => format!("Раздел ({shown} из {all})"),
        };
        return json!({
            "columns": [{"label": label},
                        {"label": lang.pick("Findings", "Находок"), "align": "right"},
                        {"label": lang.pick("For example", "Например")}],
            "rows": sections.iter().take(SLIDE_ROWS).map(|place| json!([
                section(place["section"].as_str().unwrap_or_default()),
                place["findings"], place["example"],
            ])).collect::<Vec<_>>(),
        });
    }
    let urls = problem["example_urls"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    json!({
        "columns": [{"label": lang.pick("For example", "Например")}],
        "rows": urls.iter().take(SLIDE_ROWS).map(|url| json!([url])).collect::<Vec<_>>(),
    })
}

/// Lower-cases the first letter unless the word is an abbreviation such as HTML.
fn mid_sentence(text: &str) -> String {
    let mut letters = text.chars();
    match (letters.next(), letters.next()) {
        (Some(first), Some(second)) if second.is_lowercase() => {
            first.to_lowercase().chain(text.chars().skip(1)).collect()
        }
        _ => text.to_owned(),
    }
}

/// The problem and the section that holds most of it.
fn conclusion(problem: &Value, name: &str, lang: ReportLang) -> String {
    let sections = problem["sections"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let Some(top) = sections.first().and_then(|s| s["section"].as_str()) else {
        return name.to_owned();
    };
    // One address is named as it is; "only in" is for a section of the site.
    if sections.len() == 1 && !top.ends_with("/*") {
        return match (problem["findings"].as_i64(), top) {
            (Some(1), top) if top != "/" => format!("{name}: {top}"),
            _ => name.to_owned(),
        };
    }
    let leads = sections.len() < 2 || sections[0]["findings"] != sections[1]["findings"];
    if !leads {
        return name.to_owned();
    }
    let top = section(top);
    match (sections.len() > 1, lang) {
        (true, ReportLang::En) => format!("{name}, mostly in {top}"),
        (true, ReportLang::Ru) => format!("{name}, чаще всего в {top}"),
        (false, ReportLang::En) => format!("{name}, only in {top}"),
        (false, ReportLang::Ru) => format!("{name}, только в {top}"),
    }
}

pub(super) fn build(brief: &Value, lang: ReportLang) -> Result<Value, String> {
    let site = brief["scan"]["site"]
        .as_str()
        .ok_or("scan.site is missing")?;
    let addresses = number(brief, "/scan/pages")?;
    let pages = number(brief, "/scan/html_pages")?;
    let kinds = number(brief, "/findings/checks")?;
    let problems = brief["problems"].as_array().ok_or("problems are missing")?;
    let site_wide = brief["site_wide"]
        .as_array()
        .ok_or("site_wide is missing")?;
    // A broken page and the links to it are one job: the links slide names both.
    let twin = |row: &Value| {
        row["check"] == "BROKEN_PAGE_4XX"
            && problems.iter().any(|other| {
                other["check"] == "BROKEN_INTERNAL_LINK"
                    && other["example_urls"] == row["example_urls"]
                    && other["findings"] == row["findings"]
            })
    };
    let twins = problems.iter().filter(|row| twin(row)).count() as i64;
    let kinds = kinds - twins;
    let of_level = |name: &str| {
        let all = brief["findings"]["checks_by_severity"][name]
            .as_i64()
            .unwrap_or(0);
        all - if name == "critical" { twins } else { 0 }
    };
    let check_of = |row: &Value| row["check"].as_str().unwrap_or_default().to_owned();
    let level_of =
        |row: &Value| severity(row["severity"].as_str().unwrap_or_default(), lang).to_owned();
    let serious = |row: &&Value| matches!(row["severity"].as_str(), Some("critical" | "warning"));
    let everywhere = |row: &Value| site_wide.iter().any(|w| w["check"] == row["check"]);
    let source = lang.pick("Crawl of the site", "Обход сайта").to_owned();

    let (critical, warnings) = (of_level("critical"), of_level("warning"));
    let headline = match (kinds, critical, warnings, lang) {
        (0, ..) => lang
            .pick("The crawl found no problems", "Обход не нашёл проблем")
            .to_owned(),
        (_, 0, 0, _) => lang
            .pick(
                "Nothing serious: only notes and opportunities",
                "Серьёзного нет: только замечания и возможности",
            )
            .to_owned(),
        (_, 0, _, ReportLang::En) => {
            let noun = if warnings == 1 { "problem" } else { "problems" };
            format!("Nothing critical; {warnings} important {noun} to fix")
        }
        (_, 0, _, ReportLang::Ru) => format!(
            "Критичного нет, исправить {}",
            count_ru(
                warnings,
                "важную проблему",
                "важные проблемы",
                "важных проблем"
            )
        ),
        (.., ReportLang::En) => {
            let noun = if critical == 1 { "problem" } else { "problems" };
            format!("Start with {critical} critical {noun} of {kinds}")
        }
        (.., ReportLang::Ru) => format!(
            "Начать с критичного: {} из {kinds}",
            count_ru(critical, "проблема", "проблемы", "проблем")
        ),
    };

    let mut summary = vec![headline.clone()];
    let specific: Vec<&Value> = problems
        .iter()
        .filter(serious)
        .filter(|p| !everywhere(p) && !twin(p))
        .collect();
    if let Some(first) = specific.first().copied().or_else(|| problems.first()) {
        let name = mid_sentence(&conclusion(first, &title(&check_of(first), lang), lang));
        summary.push(match lang {
            ReportLang::En => format!("Fix first: {name}"),
            ReportLang::Ru => format!("Исправить первым: {name}"),
        });
    }
    let shared = site_wide.len() as i64;
    let shared_line = match lang {
        ReportLang::En => {
            let subject = if shared == 1 {
                "problem repeats"
            } else {
                "problems repeat"
            };
            format!("{shared} {subject} on most pages: look for the cause in the shared template")
        }
        ReportLang::Ru => format!(
            "{} на большинстве страниц: причину искать в общем шаблоне",
            count_ru(
                shared,
                "проблема повторяется",
                "проблемы повторяются",
                "проблем повторяются"
            )
        ),
    };
    if shared > 0 {
        summary.push(shared_line.clone());
    }
    let checked = match lang {
        ReportLang::En => format!("Pages checked: {pages}"),
        ReportLang::Ru => format!("Проверено страниц: {pages}"),
    };
    summary.push(checked.clone());
    if summary.len() < 3 {
        summary.push(
            lang.pick(
                "What a crawl cannot judge is on the page for manual review",
                "Чего обход не оценит, собрано на странице ручной проверки",
            )
            .to_owned(),
        );
    }

    let levels = ["critical", "warning", "notice", "opportunity"];
    let mut overview = json!({
        "title": headline,
        "kpis": [
            {"label": lang.pick("pages checked", "страниц проверено"), "value": pages},
            {"label": lang.pick("kinds of problems", "видов проблем"), "value": kinds},
            {"label": lang.pick("of them on most pages", "из них на большинстве страниц"),
             "value": shared},
        ],
        "source": source,
    });
    if kinds > 0 {
        overview["chart"] = json!({
            "kind": "bar",
            "labels": levels.map(|l| severity(l, lang)),
            "series": [{"name": lang.pick("Kinds of problems", "Видов проблем"),
                        "role": "accent", "values": levels.map(of_level)}],
        });
    }
    let mut slides = vec![overview];

    if !problems.is_empty() {
        let first: Vec<&Value> = problems
            .iter()
            .filter(|p| !everywhere(p) && !twin(p))
            .take(SLIDE_ROWS)
            .collect();
        if !first.is_empty() {
            slides.push(json!({
                "title": lang.pick("Order of work: serious problems of single pages come first",
                                   "Порядок работ: сначала важное на отдельных страницах"),
                "table": {
                    "columns": [{"label": lang.pick("What to fix", "Что исправить")},
                                {"label": lang.pick("Where", "Где")},
                                {"label": lang.pick("Importance", "Важность")},
                                {"label": lang.pick("Findings", "Находок"), "align": "right"}],
                    "rows": first.iter().map(|p| json!([
                        title(&check_of(p), lang),
                        section(p["sections"][0]["section"].as_str().unwrap_or("/")),
                        level_of(p), p["findings"],
                    ])).collect::<Vec<_>>(),
                },
                "source": source,
            }));
        }
    }

    for problem in specific.into_iter().take(PROBLEM_SLIDES) {
        let check = check_of(problem);
        let mut points: Vec<String> = fix(problem, &check, lang).into_iter().collect();
        if lang == ReportLang::En {
            points.extend(problem["look"].as_str().map(str::to_owned));
        }
        slides.push(json!({
            "title": conclusion(problem, &title(&check, lang), lang),
            "kpis": [{"label": match problem["severity"].as_str() {
                          Some("critical") => lang.pick("found, critical", "найдено, критично"),
                          _ => lang.pick("found, important", "найдено, важно"),
                      },
                      "value": problem["findings"]}],
            "points": points,
            "table": places(problem, site, lang),
            "source": format!("{source}, {check}"),
        }));
    }

    if shared > 0 {
        let hidden = site_wide.len().saturating_sub(SLIDE_ROWS);
        slides.push(json!({
            "title": shared_line,
            "points": match (hidden, lang) {
                (0, _) => json!([]),
                (_, ReportLang::En) => json!([format!("{hidden} more are in the appendix")]),
                (_, ReportLang::Ru) => json!([format!("Ещё {hidden} в приложении")]),
            },
            "table": {
                "columns": [{"label": lang.pick("What to fix", "Что исправить")},
                            {"label": lang.pick("Importance", "Важность")},
                            {"label": lang.pick("Share of pages", "Доля страниц"), "align": "right"}],
                "rows": site_wide.iter().take(SLIDE_ROWS).map(|row| json!([
                    title(&check_of(row), lang), level_of(row),
                    row["share_of_pages"].as_f64().map(|s| format!("{:.0}%", s * 100.0)),
                ])).collect::<Vec<_>>(),
            },
            "source": source,
        }));
    }

    let open: Vec<Value> = brief["review_by_hand"]["open_one_page_per_section"]
        .as_array()
        .into_iter()
        .flatten()
        .take(SLIDE_ROWS)
        .map(|row| {
            json!([
                section(row["section"].as_str().unwrap_or_default()),
                row["pages"],
                row["open"]
            ])
        })
        .collect();
    if !open.is_empty() {
        slides.push(json!({
            "title": lang.pick("Look at one page of each section yourself",
                               "Посмотреть глазами по странице из каждого раздела"),
            "points": match lang {
                ReportLang::En => json!([
                    "Does the first screen say what this is and for whom, on a phone too?",
                    "Is the text up to date and better than what the top results answer?",
                    "Do the main button, the form and the phone link work?"]),
                ReportLang::Ru => json!([
                    "Понятно ли с первого экрана, что это и для кого, и на телефоне тоже?",
                    "Свежий ли текст и полезнее ли он, чем у первых мест в выдаче?",
                    "Работают ли главная кнопка, форма и ссылка на телефон?"]),
            },
            "table": {
                "columns": [{"label": lang.pick("Section", "Раздел")},
                            {"label": lang.pick("Pages", "Страниц"), "align": "right"},
                            {"label": lang.pick("Open", "Открыть")}],
                "rows": open,
            },
            "source": lang.pick("Manual review", "Ручная проверка"),
        }));
    }

    let mut rows: Vec<Value> = problems
        .iter()
        .map(|p| {
            let check = check_of(p);
            json!([title(&check, lang), check, p["findings"]])
        })
        .collect();
    rows.extend(
        brief["more_problems"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(check, count)| json!([title(check, lang), check, count])),
    );
    let appendix = if rows.is_empty() {
        Vec::new()
    } else {
        vec![json!({
            "title": lang.pick("All problems found", "Все найденные проблемы"),
            "table": {
                "columns": [{"label": lang.pick("Problem", "Проблема")},
                            {"label": lang.pick("Check", "Проверка")},
                            {"label": lang.pick("Findings", "Находок"), "align": "right"}],
                "rows": rows,
            },
            "source": source,
        })]
    };

    let mut method = vec![match lang {
        ReportLang::En => format!(
            "SpiderHead crawled the site from {site}. {checked}, addresses in all: {addresses}."
        ),
        ReportLang::Ru => format!(
            "SpiderHead обошёл сайт, начиная с {site}. {checked}, всего адресов: {addresses}."
        ),
    }];
    if brief["scan"]["partial"] == json!(true) {
        let left = brief["scan"]["known_but_not_crawled"].as_i64().unwrap_or(0);
        method.push(match lang {
            ReportLang::En => {
                format!("The crawl is partial: {left} known addresses were not checked.")
            }
            ReportLang::Ru => format!("Обход неполный: известных адресов не проверено {left}."),
        });
    }
    let mut needs: Vec<&str> = Vec::new();
    let mut waiting = 0;
    for group in brief["not_measured"]["can_be_enabled"]
        .as_array()
        .into_iter()
        .flatten()
    {
        waiting += group["checks"].as_array().map_or(0, Vec::len);
        let need = missing(group["enable"].as_str().unwrap_or_default(), lang);
        if !needs.contains(&need) {
            needs.push(need);
        }
    }
    if waiting > 0 {
        let needs = needs.join(", ");
        method.push(match lang {
            ReportLang::En => format!("Not measured: {waiting} checks. They need {needs}."),
            ReportLang::Ru => format!("Не измерено проверок: {waiting}. Для них нужны: {needs}."),
        });
    }
    let unavailable = brief["not_measured"]["not_applicable_or_unavailable"]
        .as_i64()
        .unwrap_or(0);
    if unavailable > 0 {
        method.push(match lang {
            ReportLang::En => format!(
                "Another {unavailable} checks do not apply to this site or had no data for it."
            ),
            ReportLang::Ru => {
                format!("Ещё проверок не подошло сайту или не получило данных: {unavailable}.")
            }
        });
    }
    method.push(
        lang.pick(
            "One page can hold several findings of the same kind.",
            "На одной странице может быть несколько находок одного вида.",
        )
        .to_owned(),
    );
    method.push(
        lang.pick(
            "A finding is a sign, not a verdict: open an example before you change the site.",
            "Находка это признак, а не приговор: перед правкой откройте пример на сайте.",
        )
        .to_owned(),
    );

    Ok(Frame {
        title: lang.pick("Site audit", "Аудит сайта").to_owned(),
        site: bare_site(site),
        period: brief["scan"]["date"].as_str().map_or_else(
            || lang.pick("one crawl", "один обход").to_owned(),
            |d| date(d, lang),
        ),
        summary,
        slides,
        appendix,
        method,
    }
    .deck(lang))
}
