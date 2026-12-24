//!
//! Only the tests whose behaviour the Rust `AuditContext` already exposes are covered here. The
//! reference originals load their rows through the SF CSV loader, which has no Rust counterpart
//! yet; the same rows are built in memory instead, with the same URLs, status codes and
//! content types.

use spiderhead_checks::audit::rules::{content::check_duplicates, content_meta::check_titles};
use spiderhead_checks::audit::{AuditContext, Page};

fn page(url: &str, status: i64, content_type: &str, indexability: &str) -> Page {
    Page {
        url: url.to_owned(),
        status_code: Some(status),
        content_type: content_type.to_owned(),
        indexability: indexability.to_owned(),
        ..Page::default()
    }
}

#[test]
fn html_pages_excludes_redirect_and_error_stubs() {
    // Issue #133: a 301 or 404 stub served as text/html must not enter the population.
    let ctx = AuditContext::new(vec![
        page("https://example.com/live", 200, "text/html", "Indexable"),
        page(
            "https://example.com/old-page",
            301,
            "text/html",
            "Non-Indexable",
        ),
        page(
            "https://example.com/gone",
            404,
            "text/html; charset=UTF-8",
            "Non-Indexable",
        ),
    ]);
    let urls: Vec<&str> = ctx
        .html_pages()
        .into_iter()
        .map(|index| ctx.pages[index].url.as_str())
        .collect();
    assert_eq!(urls, vec!["https://example.com/live"]);
}

fn text_page(url: &str, fields: &[(&str, &str)]) -> Page {
    let mut page = page(url, 200, "text/html", "Indexable");
    for (key, value) in fields {
        page.rec.insert((*key).to_owned(), (*value).into());
    }
    page
}

fn found(ctx: &AuditContext, check: &str) -> Vec<String> {
    let mut urls: Vec<String> = ctx
        .issues
        .iter()
        .filter(|issue| issue.check == check)
        .filter_map(|issue| issue.target_url.clone())
        .collect();
    urls.sort();
    urls
}

#[test]
fn a_heading_shared_by_translations_is_not_a_duplicate() {
    let fields = [("h1", "robots.txt"), ("title", "robots.txt")];
    let urls = [
        "https://a.test/x",
        "https://a.test/ru/x",
        "https://a.test/ru/y",
    ];
    let mut ctx = AuditContext::new(urls.iter().map(|url| text_page(url, &fields)).collect());
    ctx.corpus_self_codes = Some(
        urls.iter()
            .zip(["en-US", "ru", "ru"])
            .map(|(url, code)| ((*url).to_owned(), [code.to_lowercase()].into()))
            .collect(),
    );
    check_duplicates(&mut ctx);
    assert_eq!(
        found(&ctx, "H1_DUPLICATE"),
        ["https://a.test/ru/x", "https://a.test/ru/y"]
    );
    assert_eq!(found(&ctx, "TITLE_DUPLICATE").len(), 3);
}

#[test]
fn full_width_titles_are_measured_by_the_room_they_take() {
    let fits = "クロールバジェットとは何か、仕組みと改善方法";
    let mut ctx = AuditContext::new(vec![
        text_page("https://a.test/ja/fits", &[("title", fits)]),
        text_page("https://a.test/ja/long", &[("title", &fits.repeat(2))]),
        text_page("https://a.test/ja/short", &[("title", "用語集")]),
    ]);
    ctx.fields.insert("title".to_owned());
    check_titles(&mut ctx);
    assert_eq!(found(&ctx, "TITLE_TOO_SHORT"), ["https://a.test/ja/short"]);
    assert_eq!(found(&ctx, "TITLE_TOO_LONG"), ["https://a.test/ja/long"]);
}
