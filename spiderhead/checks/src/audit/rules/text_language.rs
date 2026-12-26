//! The language of the paragraphs of a page, told by its most common short words.

use std::collections::HashSet;
use std::sync::LazyLock;

use spiderhead_parse::dom::{parse_document, ElementRef};

use super::meta_language::{script_of, scripts_of, Script};

/// Words a paragraph needs to be judged; shorter ones are names, labels and prices.
const MIN_WORDS: usize = 12;
/// Letters that stand for the words above in scripts written without spaces.
const MIN_LETTERS: usize = 40;
/// Share of common words that names a language.
const COMMON_SHARE: f64 = 0.2;
/// Common words the declared language does not share, needed to name another one.
const MIN_OWN: usize = 5;
/// How many different ones: a tag name repeated in a list is not a language.
const MIN_DIFFERENT: usize = 3;
/// How many times more of them the other language needs than the declared one has.
const LEAD: usize = 3;

/// The most common short words of a language, without those that say little on their own.
const COMMON: [(&str, &str); 18] = [
    ("en", "the of and to in is that for it with as on by this are from or an be at not you your which can have was will if but"),
    ("de", "der die das und ist nicht mit für auf ein eine einer eines den dem des von zu im sich auch wird werden sie bei als oder wenn aber nach wie"),
    ("fr", "le la les des et est une un du dans pour que qui sur pas par plus avec ce cette il vous nous sont au aux ou ne se mais votre"),
    ("es", "el la los las de y en que un una para con por es no se del al su lo como más pero sus este esta son si cuando sin"),
    ("pt", "o a os as de e em que um uma para com por é não se do da dos das no na ao seu sua como mais mas são ou você pelo"),
    ("it", "il lo la gli le di e in che un una per con è non si del della dei delle nel nella al alla sono come più ma anche questo da"),
    ("nl", "de het een en van is dat niet op te in met voor zijn aan er ook als bij maar om naar dan wordt door deze je kan wat of"),
    ("pl", "i w na z do nie się jest to że jak dla od po przez za ale oraz są lub tym może tego które który czy być jego"),
    ("cs", "a v na se je že s z do pro to jako nebo by ale jsou od při není jeho které který také tak po za ve si být"),
    ("sv", "och i att det som en på är av för med den till inte om ett har de eller kan från så men vid när din ska var"),
    ("da", "og i at det som en på er af for med den til ikke om et har de eller kan fra så men ved når din skal var"),
    ("ro", "și în de la cu pe este nu că o un din pentru sau mai care se prin fi sunt ce dar ale lui poate dacă fiecare"),
    ("tr", "ve bir bu için ile da de daha çok olan olarak gibi veya en ne kadar her sonra ancak değil var ise tarafından"),
    ("fi", "ja on ei että se joka oli mutta tai kun niin kuin myös ovat sen voi jos ole mukaan sekä hän tämä"),
    ("ru", "и в не на с что по для это как из к а то но от о при или если его так же вы мы чтобы только за у"),
    ("uk", "і в не на з що по для це як із до а то але від про при або якщо його так ж ви ми щоб тільки за у та є"),
    ("be", "і ў не на з што па для гэта як да а то але ад пра пры або калі яго так ж вы мы каб толькі за у"),
    ("bg", "и в не на с че по за това как от да а но се при или ако го така са ще си е до във който може"),
];

static WORDS: LazyLock<Vec<(&str, HashSet<&str>)>> = LazyLock::new(|| {
    COMMON
        .iter()
        .map(|(language, words)| (*language, words.split(' ').collect()))
        .collect()
});

/// What the paragraphs of a page are written in.
#[derive(Debug, Default)]
pub(super) struct Written {
    /// Letters of the paragraphs that were judged.
    pub letters: usize,
    /// Letters of those written in another language than the page declares.
    pub foreign: usize,
    /// The longest of them, and its language or script.
    pub sample: Option<(String, String)>,
}

/// The paragraphs of the content of a page. Code, quotes and parts that declare a language
/// of their own are left out, and so are menus, headers and footers.
fn paragraphs(html: &str) -> Vec<String> {
    const LEFT_OUT: [&str; 14] = [
        "nav",
        "header",
        "footer",
        "aside",
        "pre",
        "code",
        "blockquote",
        "q",
        "cite",
        "script",
        "style",
        "template",
        "noscript",
        "form",
    ];
    let soup = parse_document(html);
    let selector = spiderhead_parse::dom::Selector::parse("p, li, dd, td")
        .unwrap_or_else(|e| panic!("paragraph selector: {e}"));
    let left_out = |element: ElementRef<'_>| {
        let name = element.value().name();
        LEFT_OUT.contains(&name)
            || (!matches!(name, "html" | "body") && element.value().attr("lang").is_some())
    };
    let mut found = Vec::new();
    for block in soup.select(&selector) {
        if left_out(block) || block.ancestors().filter_map(ElementRef::wrap).any(left_out) {
            continue;
        }
        let mut text = String::new();
        for node in block.descendants() {
            let Some(piece) = node.value().as_text() else {
                continue;
            };
            // A text belongs to the innermost block, and to none when it is code or a quote.
            let mut own = true;
            for above in node.ancestors().filter_map(ElementRef::wrap) {
                if above == block {
                    break;
                }
                if left_out(above) || selector.matches(&above) {
                    own = false;
                    break;
                }
            }
            if own {
                text.push_str(piece);
                text.push(' ');
            }
        }
        found.push(text.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    found
}

/// The language or script of a paragraph when it is not `declared`; `None` when it is, and
/// `Err` when the paragraph cannot be judged.
fn foreign(text: &str, declared: &str, native: &[Script]) -> Result<Option<String>, ()> {
    let scripts: Vec<Script> = text.chars().filter_map(script_of).collect();
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphabetic())
        // Latin letters on their own come from abbreviations and elisions: E-E-A-T, l’auteur.
        .filter(|word| !word.is_empty() && !(word.len() == 1 && word.is_ascii()))
        .map(str::to_lowercase)
        .collect();
    if words.len() < MIN_WORDS && scripts.len() < MIN_LETTERS {
        return Err(());
    }
    let own = scripts.iter().filter(|s| native.contains(s)).count();
    if own * 5 < scripts.len() * 2 {
        // Most letters are of another script. Latin ones may still be a list of names.
        let other = scripts.iter().find(|s| !native.contains(s)).ok_or(())?;
        if *other != Script::Latin {
            return Ok(Some(format!("{other:?}")));
        }
        return leader(&words)
            .map(|(language, _)| Some(language.to_owned()))
            .ok_or(());
    }
    let Some((_, list)) = WORDS.iter().find(|(language, _)| *language == declared) else {
        // Its own script and no list of words: nothing to compare with.
        return if native == [Script::Latin] || native == [Script::Cyrillic] {
            Err(())
        } else {
            Ok(None)
        };
    };
    if words.len() < MIN_WORDS {
        return Err(());
    }
    let Some((language, other)) = leader(&words).filter(|(language, _)| *language != declared)
    else {
        return Ok(None);
    };
    // Spanish and Portuguese share many words: only those that tell them apart count.
    let only = |a: &HashSet<&str>, b: &HashSet<&str>| -> Vec<&str> {
        words
            .iter()
            .map(String::as_str)
            .filter(|word| a.contains(word) && !b.contains(word))
            .collect()
    };
    let (theirs, ours) = (only(other, list), only(list, other));
    let different = theirs.iter().collect::<HashSet<_>>().len();
    Ok(
        (theirs.len() >= MIN_OWN
            && different >= MIN_DIFFERENT
            && theirs.len() >= LEAD * ours.len())
        .then(|| language.to_owned()),
    )
}

/// The language with the most common words in a text, when there are enough of them.
fn leader(words: &[String]) -> Option<(&'static str, &'static HashSet<&'static str>)> {
    let count = |list: &HashSet<&str>| words.iter().filter(|w| list.contains(w.as_str())).count();
    let (language, list) = WORDS.iter().max_by_key(|(_, list)| count(list))?;
    let hits = count(list);
    (hits >= MIN_OWN && hits as f64 >= COMMON_SHARE * words.len() as f64)
        .then_some((*language, list))
}

/// Read the paragraphs of a page that declares `language`; `None` for one not judged here.
pub(super) fn written(html: &str, language: &str) -> Option<Written> {
    let native = scripts_of(language)?;
    let mut page = Written::default();
    for text in paragraphs(html) {
        let Ok(other) = foreign(&text, language, native) else {
            continue;
        };
        let letters = text.chars().filter(|c| c.is_alphabetic()).count();
        page.letters += letters;
        if let Some(other) = other {
            page.foreign += letters;
            if page
                .sample
                .as_ref()
                .is_none_or(|(old, _)| old.len() < text.len())
            {
                page.sample = Some((text, other));
            }
        }
    }
    Some(page)
}

#[cfg(test)]
mod tests {
    use super::written;

    const ENGLISH: &str = "Start from one URL with the crawler, or give it a folder of exports \
        you already have. Every check reads the same data and is safe to run again.";
    const GERMAN: &str = "Der Crawler liest die Seiten der Website und speichert sie in einer \
        Datei, damit die Prüfung nicht noch einmal auf den Server zugreifen muss.";
    const SPANISH: &str = "El rastreador lee las páginas del sitio y las guarda en un archivo, \
        así que la revisión no tiene que pedirlas otra vez al servidor.";
    const PORTUGUESE: &str = "O rastreador lê as páginas do site e as guarda em um arquivo, \
        então a revisão não precisa pedir ao servidor outra vez.";
    const JAPANESE: &str =
        "どちらも無料のオープンソースで、手元のマシンで動作します。クローラーはページデータを保存します。";

    fn sample(html: &str, language: &str) -> Option<String> {
        written(html, language)
            .unwrap()
            .sample
            .map(|(_, other)| other)
    }

    #[test]
    fn a_paragraph_in_another_language_is_named() {
        for (text, declared, other) in [
            (ENGLISH, "de", Some("en")),
            (ENGLISH, "ru", Some("en")),
            (ENGLISH, "ja", Some("en")),
            (SPANISH, "pt", Some("es")),
            (PORTUGUESE, "es", Some("pt")),
            (JAPANESE, "pt", Some("Kana")),
            (ENGLISH, "en", None),
            (GERMAN, "de", None),
            (SPANISH, "es", None),
            (PORTUGUESE, "pt", None),
            (JAPANESE, "ja", None),
        ] {
            let page = format!("<main><p>{text}</p></main>");
            assert_eq!(
                sample(&page, declared).as_deref(),
                other,
                "{declared}: {text}"
            );
        }
    }

    /// Quotes, code, menus, parts with a language of their own, names and abbreviations.
    #[test]
    fn what_is_meant_to_be_in_another_language_is_left_alone() {
        for html in [
            format!("<blockquote><p>{ENGLISH}</p></blockquote>"),
            format!("<p><q>{ENGLISH}</q></p>"),
            format!("<pre><p>{ENGLISH}</p></pre>"),
            format!("<nav><ul><li>{ENGLISH}</li></ul></nav>"),
            format!("<div lang=\"en\"><p>{ENGLISH}</p></div>"),
            "<p>I tag og:title, og:description, og:image, og:url, og:type, og:locale</p>".into(),
            "<p>Google Search Console, Screaming Frog, Ahrefs, Semrush, Moz, Majestic, Bing \
                Webmaster Tools, PageSpeed Insights, Lighthouse</p>"
                .into(),
        ] {
            assert_eq!(sample(&html, "it"), None, "{html}");
        }
    }

    #[test]
    fn the_share_counts_letters_of_judged_paragraphs() {
        let page = written(
            &format!("<p>{GERMAN}</p><p>{ENGLISH}</p><p>Preis</p>"),
            "de",
        )
        .unwrap();
        assert!(page.foreign > 0 && page.foreign < page.letters);
        assert!(written("<p>text</p>", "xx").is_none());
    }
}
