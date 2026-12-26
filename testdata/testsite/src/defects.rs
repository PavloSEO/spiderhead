//! One page per defect and the check that must find it.

/// A page with one planted defect.
pub struct Defect {
    /// Path of the page.
    pub path: &'static str,
    /// Check id a crawl must report.
    pub check: &'static str,
    /// Address the finding names: the page itself, or where its link leads.
    pub reported_at: &'static str,
    /// Extra markup of `<head>`; `None` for the usual title, description and canonical.
    head: Option<&'static str>,
    body: &'static str,
}

const fn page(
    path: &'static str,
    check: &'static str,
    head: Option<&'static str>,
    body: &'static str,
) -> Defect {
    Defect {
        path,
        check,
        reported_at: path,
        head,
        body,
    }
}

/// A defect of a link: the finding names its target.
const fn link(
    path: &'static str,
    check: &'static str,
    reported_at: &'static str,
    body: &'static str,
) -> Defect {
    Defect {
        path,
        check,
        reported_at,
        head: None,
        body,
    }
}

const TITLE: &str = "<title>A page with a planted defect for the test</title>";

/// Every defect page of the test site.
pub const DEFECTS: &[Defect] = &[
    page("/defects/title-missing", "TITLE_MISSING", Some("<meta name=\"description\" content=\"A page that has no title at all, which a crawl must notice and report.\">"), ""),
    page("/defects/title-long", "TITLE_TOO_LONG", Some("<title>A title that goes on and on, far beyond the width a search result can show, and never seems to come to its end</title>"), ""),
    page("/defects/title-short", "TITLE_TOO_SHORT", Some("<title>Hi</title>"), ""),
    page("/defects/description-missing", "DESC_MISSING", Some("<title>A page without a description for the test site</title>"), ""),
    page("/defects/noindex", "NOINDEX", Some("<title>A page closed from the index for the test</title><meta name=\"robots\" content=\"noindex\">"), ""),
    page("/defects/canonical-missing", "CANONICAL_MISSING", Some("<title>A page without a canonical address for the test</title><meta name=\"description\" content=\"This page does not say which address is the main one.\">"), ""),
    page("/defects/h1-missing", "H1_MISSING", None, "<h2>Only a second level heading</h2>"),
    page("/defects/h1-multiple", "H1_MULTIPLE", None, "<h1>First main heading</h1><h1>Second main heading</h1>"),
    page("/defects/heading-skip", "HEADING_SKIP", None, "<h1>Main heading</h1><h4>Fourth level right after the first</h4>"),
    page("/defects/image-alt", "A11Y_IMAGE_ALT_MISSING", None, "<h1>Image without a description</h1><img src=\"/image.png\">"),
    link("/defects/broken-link", "BROKEN_INTERNAL_LINK", "/missing-page", "<h1>A link to nowhere</h1><a href=\"/missing-page\">missing page</a>"),
    link("/defects/redirected-link", "INTERNAL_LINK_TO_REDIRECT", "/redirect", "<h1>A link through a redirect</h1><a href=\"/redirect\">moved page</a>"),
    page("/defects/generic-anchor", "GENERIC_ANCHOR_TEXT", None, "<h1>A link that says nothing</h1><a href=\"/category/1\">click here</a>"),
    page("/defects/lorem-ipsum", "LOREM_IPSUM_PLACEHOLDER", None, "<h1>Forgotten filler</h1><p>Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.</p>"),
    page("/defects/broken-schema", "STRUCTURED_DATA_PARSE_ERROR", None, "<h1>Broken markup</h1><script type=\"application/ld+json\">{\"@type\": \"Product\", \"name\": }</script>"),
    page("/defects/password-form", "FORM_ON_HTTP_URL", None, "<h1>A password over plain HTTP</h1><form action=\"/send\"><label>Password <input type=\"password\" name=\"password\"></label></form>"),
    page("/defects/form-label", "A11Y_FORM_LABEL_MISSING", None, "<h1>A field without a label</h1><form action=\"/send\"><input name=\"phone\"></form>"),
    page("/defects/lang", "A11Y_HTML_LANG_MISSING", None, "<h1>No language declared</h1>"),
    page("/defects/hreflang-code", "HREFLANG_INVALID_CODE", Some("<title>A page with a wrong language code for the test</title><link rel=\"alternate\" hreflang=\"english\" href=\"/defects/hreflang-code\">"), ""),
    page("/defects/URL_With_Underscores", "URL_UNDERSCORES", None, "<h1>An address with underscores</h1>"),
    page("/defects/Uppercase", "URL_UPPERCASE", None, "<h1>An address with a capital letter</h1>"),
    link("/defects/bookmark", "BROKEN_BOOKMARK", "/category/1", "<h1>A link to a missing place</h1><a href=\"/category/1#nowhere\">part of a page</a>"),
];

impl Defect {
    pub(crate) fn html(&self, origin: &str) -> String {
        let usual = format!(
            "{TITLE}<meta name=\"description\" content=\"{} is planted here so that a test can expect it.\">\
             <link rel=\"canonical\" href=\"{origin}{}\">",
            self.check, self.path
        );
        let lang = if self.check == "A11Y_HTML_LANG_MISSING" {
            ""
        } else {
            " lang=\"en\""
        };
        let heading = if self.body.is_empty() {
            "<h1>A page with a defect in its head</h1>"
        } else {
            ""
        };
        format!(
            "<!doctype html><html{lang}><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width\">{}</head>\
             <body><main>{heading}{}{}</main></body></html>",
            self.head.unwrap_or(&usual),
            self.body,
            crate::text(self.path.len())
        )
    }
}
