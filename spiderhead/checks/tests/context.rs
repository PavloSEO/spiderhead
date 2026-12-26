//!
//! Only the tests whose behaviour the Rust `AuditContext` already exposes are covered here. The
//! reference originals load their rows through the SF CSV loader, which has no Rust counterpart
//! yet; the same rows are built in memory instead, with the same URLs, status codes and
//! content types.

use spiderhead_checks::audit::rules::{
    content::check_duplicates,
    content_meta::check_titles,
    heuristics::{check_html_weight, check_templated_titles},
    indexation::check_canonical_extra,
    inlinks_graph::check_insecure_subresources,
    sitemap::run_retained_sitemap,
    technical::check_tech_extra,
};
use spiderhead_checks::audit::{skip_unsupported_set, AuditContext, Page};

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
        page.rec.insert(*key, (*value).into());
    }
    page
}

fn found(ctx: &AuditContext, check: &str) -> Vec<String> {
    let mut urls: Vec<String> = ctx
        .issues
        .recent()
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

fn templated(titles: &[&str]) -> usize {
    let mut ctx = AuditContext::new(
        titles
            .iter()
            .enumerate()
            .map(|(n, title)| text_page(&format!("https://a.test/{n}"), &[("title", *title)]))
            .collect(),
    );
    ctx.thresholds.templated_title_share = 0.6;
    check_templated_titles(&mut ctx);
    ctx.issues
        .recent()
        .iter()
        .filter(|issue| issue.check == "TITLE_TEMPLATED")
        .count()
}

#[test]
fn a_brand_at_the_end_of_titles_is_not_templating() {
    let branded = [
        "Red | Example Shop",
        "Green | Example Shop",
        "Blue | Example Shop",
        "Black | Example Shop",
        "White | Example Shop",
    ];
    assert_eq!(templated(&branded), 0);
    let boilerplate = [
        "Red | Buy online with free delivery",
        "Green | Buy online with free delivery",
        "Blue | Buy online with free delivery",
        "Black | Buy online with free delivery",
        "White | Buy online with free delivery",
    ];
    assert_eq!(templated(&boilerplate), 1);
}

#[test]
fn a_small_page_is_not_large_because_the_others_are_smaller() {
    let sized = |url: &str, bytes: i64| {
        let mut page = page(url, 200, "text/html", "Indexable");
        page.rec.insert("size_bytes", bytes.into());
        page
    };
    let mut ctx = AuditContext::new(vec![
        sized("https://a.test/1", 23_000),
        sized("https://a.test/2", 23_000),
        sized("https://a.test/3", 23_000),
        sized("https://a.test/33k", 33_000),
        sized("https://a.test/150k", 150 * 1024),
    ]);
    check_html_weight(&mut ctx);
    assert_eq!(found(&ctx, "LARGE_HTML"), ["https://a.test/150k"]);
}

/// The crawler stores the canonical resolved; the relative form survives in the
/// head-link evidence.
#[test]
fn a_relative_canonical_is_read_from_the_href_as_written() {
    let con = rusqlite::Connection::open_in_memory().unwrap();
    con.execute_batch(
        r#"CREATE TABLE urls(url_id INTEGER, url TEXT);
         CREATE TABLE pages(url_id INTEGER, document_id INTEGER, representation TEXT,
             page_ordinal INTEGER);
         CREATE TABLE context_items(kind TEXT, item_key TEXT, payload_json TEXT);
         INSERT INTO urls VALUES(1,'https://a.test/page');
         INSERT INTO pages VALUES(1,1,'static',0);
         INSERT INTO context_items VALUES('head_links','page:1:document:1:representation:static',
             '{"source_document_id":1,"declarations":[{"rel":"canonical","href":"/page","target":"https://a.test/page"}]}');"#,
    )
    .unwrap();
    let mut ctx = AuditContext::new(vec![
        text_page(
            "https://a.test/page",
            &[("canonical", "https://a.test/page")],
        ),
        text_page(
            "https://a.test/unmeasured",
            &[("canonical", "https://a.test/unmeasured")],
        ),
    ]);
    ctx.scan = Some(con);
    check_canonical_extra(&mut ctx);
    assert_eq!(found(&ctx, "CANONICAL_RELATIVE"), ["https://a.test/page"]);

    ctx = AuditContext::new(vec![text_page(
        "https://a.test/unmeasured",
        &[("canonical", "https://a.test/unmeasured")],
    )]);
    ctx.scan = Some(rusqlite::Connection::open_in_memory().unwrap());
    check_canonical_extra(&mut ctx);
    assert!(ctx.skipped.iter().any(|s| s.id == "CANONICAL_RELATIVE"));
}

/// A check the crawl cannot answer names what would answer it.
#[test]
fn native_skips_say_where_the_data_comes_from() {
    let mut ctx = AuditContext::new(vec![text_page("https://a.test/", &[])]);
    ctx.scan = Some(rusqlite::Connection::open_in_memory().unwrap());
    ctx.graph_access = true;
    check_insecure_subresources(&mut ctx);
    check_tech_extra(&mut ctx);
    run_retained_sitemap(&mut ctx);
    // Last: the first reason recorded for a check is the one that stays.
    skip_unsupported_set(&mut ctx, &Default::default(), &Default::default());
    for (check, hint) in [
        ("MIXED_CONTENT", "storage.format_version=scan.v2"),
        ("INSECURE_SUBRESOURCE", "MIXED_CONTENT"),
        ("HTTP1_ONLY", "native crawl does not record"),
        ("SITEMAP_STALE_LASTMOD", "sitemap-crawl"),
    ] {
        let skipped = ctx.skipped.iter().find(|s| s.id == check);
        assert!(
            skipped.is_some_and(|s| s.reason.contains(hint)),
            "{check}: {:?}",
            skipped.map(|s| &s.reason)
        );
    }
}
