//! Report deck: page layout, validation messages and the look rules.

use serde_json::{json, Value};
use spiderhead_reports::deck::{render_html, validate, SCHEMA};
use spiderhead_reports::traffic_dashboard::Brand;

fn example() -> Value {
    serde_json::from_str(include_str!("fixtures/deck/example.json")).expect("fixture")
}

fn render(document: &Value) -> String {
    render_html(document, &Brand::default()).expect("render")
}

fn pages(html: &str) -> usize {
    html.matches("<section class=\"page\">").count()
}

#[test]
fn example_renders_one_page_per_part() {
    let document = example();
    assert_eq!(document["schema"], SCHEMA);
    let html = render(&document);
    // Summary, five slides, method and one appendix page.
    assert_eq!(pages(&html), 8);
    assert!(html.contains("@page { size: 338.7mm 190.5mm; margin: 0; }"));
    assert!(html.contains("<svg") && html.contains("compared with February 2026"));
    let lowered = html.to_lowercase();
    assert!(!lowered.contains("<script") && !lowered.contains("<link"));
    assert!(!lowered.contains(" src=") && !lowered.contains("url("));
}

#[test]
fn long_appendix_table_is_split_into_pages() {
    let mut document = example();
    let rows: Vec<Value> = (0..40).map(|i| json!([format!("/page-{i}"), i])).collect();
    document["appendix"][0]["table"]["rows"] = Value::Array(rows);
    let html = render(&document);
    assert_eq!(pages(&html), 10);
    assert!(html.contains("(3/3)") && html.contains("/page-39"));
}

#[test]
fn every_validation_error_names_the_field() {
    let cases: [(&str, Value, &str); 22] = [
        ("/schema", json!("other/1"), "schema:"),
        ("/lang", json!("de"), "lang:"),
        ("/title", json!(""), "title:"),
        ("/site", json!(null), "site:"),
        ("/period", json!("March"), "period:"),
        ("/summary", json!(["one", "two"]), "summary:"),
        ("/method", json!("text"), "method:"),
        ("/slides/0/title", json!(" "), "slides[0].title:"),
        (
            "/slides/0/points",
            json!(["a", "b", "c", "d"]),
            "slides[0].points:",
        ),
        ("/slides/0/kpis", json!([1, 2, 3, 4]), "slides[0].kpis:"),
        (
            "/slides/0/kpis/0/value",
            json!(null),
            "slides[0].kpis[0].value:",
        ),
        (
            "/slides/0/kpis/0/delta/good",
            json!("yes"),
            "slides[0].kpis[0].delta.good:",
        ),
        ("/slides/0/source", json!("a\nb"), "slides[0].source:"),
        (
            "/slides/0/chart/kind",
            json!("donut"),
            "slides[0].chart.kind:",
        ),
        (
            "/slides/0/chart/labels",
            json!([]),
            "slides[0].chart.labels:",
        ),
        (
            "/slides/0/chart/series",
            json!([]),
            "slides[0].chart.series:",
        ),
        (
            "/slides/0/chart/series/0/values",
            json!([1]),
            "slides[0].chart.series[0].values:",
        ),
        (
            "/slides/0/chart/series/0/role",
            json!("red"),
            "slides[0].chart.series[0].role:",
        ),
        (
            "/slides/2/table/rows/0",
            json!(["Kettles"]),
            "slides[2].table.rows[0]:",
        ),
        (
            "/slides/2/table/total",
            json!(["All"]),
            "slides[2].table.total:",
        ),
        (
            "/slides/2/table/columns/0/label",
            json!(""),
            "slides[2].table.columns[0].label:",
        ),
        ("/appendix/0/title", json!(""), "appendix[0].title:"),
    ];
    for (pointer, replacement, expected) in cases {
        let mut document = example();
        *document.pointer_mut(pointer).expect(pointer) = replacement;
        let error = validate(&document).expect_err(pointer);
        assert!(error.starts_with(expected), "{pointer}: {error}");
        assert!(render_html(&document, &Brand::default()).is_err());
    }
}

#[test]
fn a_slide_takes_one_visual_of_limited_length() {
    let mut document = example();
    document["slides"][0]["table"] = document["slides"][2]["table"].clone();
    let error = validate(&document).expect_err("both visuals");
    assert!(error.starts_with("slides[0].table:"), "{error}");

    let mut document = example();
    document["slides"][2]["table"]["rows"] = Value::Array(vec![json!(["a", 1, "b"]); 9]);
    let error = validate(&document).expect_err("nine rows");
    assert!(error.starts_with("slides[2].table.rows:"), "{error}");
}

#[test]
fn values_are_escaped() {
    let mut document = example();
    document["title"] = json!("<b>&\"title\"");
    document["slides"][0]["chart"]["series"][0]["name"] = json!("<i>series</i>");
    document["slides"][2]["table"]["rows"][0][0] = json!("<script>x</script>");
    let html = render(&document);
    assert!(html.contains("&lt;b&gt;&amp;&quot;title&quot;"));
    assert!(html.contains("&lt;i&gt;series&lt;/i&gt;"));
    assert!(html.contains("&lt;script&gt;") && !html.contains("<script>"));
}

#[test]
fn unavailable_data_shows_the_reason_and_no_chart() {
    let mut document = example();
    document["slides"][0]["unavailable"] = json!("the counter was off");
    let html = render(&document);
    assert!(html.contains("No data: the counter was off"));
    // Only the bar chart of the second slide is left.
    assert_eq!(html.matches("<svg").count(), 1);
}

#[test]
fn russian_deck_uses_russian_words_and_numbers() {
    let mut document = example();
    document["lang"] = json!("ru");
    let html = render(&document);
    for word in [
        "Источник: ",
        "Методика",
        "Приложение",
        "Стр. 1",
        "Нет данных: ",
    ] {
        assert!(html.contains(word), "{word}");
    }
    assert!(html.contains("18\u{a0}400"));
}

#[test]
fn forbidden_styles_never_appear() {
    let html = render(&example()).to_lowercase();
    for css in [
        "box-shadow",
        "gradient",
        "text-transform: uppercase",
        "nth-child",
    ] {
        assert!(!html.contains(css), "{css}");
    }
}

fn brief() -> Value {
    json!({
        "ok": true,
        "scan": {"site": "https://example.com/", "date": "2026-03-05", "pages": 40,
                 "html_pages": 38, "partial": false},
        "findings": {"checks": 3, "checks_by_severity": {"warning": 2, "notice": 1}},
        "site_wide": [{"check": "H2_MULTIPLE", "severity": "notice", "findings": 40,
                       "share_of_pages": 1.0}],
        "problems": [
            {"check": "THIN_CONTENT", "severity": "warning", "findings": 9, "fix": "Add text.",
             "sections": [
                {"section": "/blog/*", "findings": 7, "example": "https://example.com/blog/a"},
                {"section": "/shop/*", "findings": 2, "example": "https://example.com/shop/b"}],
             "example_urls": ["https://example.com/blog/a"]},
            {"check": "TITLE_DUPLICATE", "severity": "warning", "findings": 2,
             "sections": [{"section": "/shop/*", "findings": 2,
                           "example": "https://example.com/shop/b"}],
             "example_urls": ["https://example.com/shop/b"]}],
        "more_problems": {"H2_MULTIPLE": 40},
        "not_measured": {"can_be_enabled": [
            {"enable": "--set rendering.mode=js", "checks": ["IMG_UPSCALED"]}]},
    })
}

#[test]
fn site_audit_states_conclusions_in_both_languages() {
    use spiderhead_reports::deck::templates::{build, ReportLang};
    let english = [
        "Nothing critical; 2 important problems to fix",
        "1 problem repeats on most pages",
        "mostly in /blog/",
        "5 March 2026",
    ];
    let russian = [
        "Критичного нет, исправить 2 важные проблемы",
        "1 проблема повторяется на большинстве страниц",
        "чаще всего в /blog/",
        "5 марта 2026",
    ];
    for (lang, expected) in [(ReportLang::En, english), (ReportLang::Ru, russian)] {
        let html = render(&build("site-audit", &brief(), lang).expect("deck"));
        for text in expected {
            assert!(html.contains(text), "{text}");
        }
        assert!(!html.contains("--set"), "a reader is shown a setting");
    }
    let refused = json!({"ok": false, "error": "no saved audit"});
    assert!(build("site-audit", &refused, ReportLang::En).is_err());
    assert!(build("site-audit", &json!({}), ReportLang::En).is_err());
    assert!(build("other", &brief(), ReportLang::En).is_err());
}

/// A broken link is fixed on the pages that hold it, so the slide names them,
/// and the broken page itself does not take a slide of its own.
#[test]
fn a_broken_link_slide_names_the_pages_with_the_link() {
    use spiderhead_reports::deck::templates::{build, ReportLang};
    let mut brief = brief();
    let row = |check: &str| {
        json!({"check": check, "severity": "critical", "findings": 1,
               "sections": [{"section": "/gone", "findings": 1,
                             "example": "https://example.com/gone"}],
               "example_urls": ["https://example.com/gone"],
               "linked_from": [{"url": "https://example.com/gone", "leads_to": null, "pages": 7,
                                "examples": ["https://example.com/blog/a"]}]})
    };
    brief["problems"] = json!([row("BROKEN_INTERNAL_LINK"), row("BROKEN_PAGE_4XX")]);
    brief["findings"]["checks_by_severity"]["critical"] = json!(2);
    let html = render(&build("site-audit", &brief, ReportLang::Ru).expect("deck"));
    assert!(html.contains("Страницы со ссылкой на https://example.com/gone: 7"));
    assert!(html.contains("https://example.com/blog/a"));
    assert_eq!(html.matches("Страницы со ссылкой на").count(), 1);
    assert!(html.contains("Начать с критичного: 1 проблема"));
}
