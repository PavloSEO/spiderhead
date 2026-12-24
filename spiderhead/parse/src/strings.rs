//! String behaviour that the hreflang check and its messages depend on.
//! Covers strip (a wider whitespace set than `char::is_whitespace`), quoted display in messages,
//! and capitalize.

/// Whitespace test for one code point: the Unicode white-space set plus U+001C..U+001F.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Strip leading and trailing characters that count as whitespace.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Letters of the scripts that write words without spaces between them.
fn is_unspaced_letter(c: char) -> bool {
    matches!(c,
        '\u{3005}'..='\u{3007}' | '\u{3041}'..='\u{309F}' | '\u{30A1}'..='\u{30FA}'
        | '\u{30FC}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF66}'..='\u{FF9D}'
        | '\u{20000}'..='\u{3134F}')
}

/// Words of `text`: whitespace-separated tokens, and in Japanese and Chinese, which
/// have no spaces, one word per two letters (the average word length there).
pub fn word_count(text: &str) -> usize {
    text.split(is_space)
        .filter(|token| !token.is_empty())
        .map(|token| {
            let unspaced = token.chars().filter(|c| is_unspaced_letter(*c)).count();
            if unspaced == 0 {
                return 1;
            }
            let other_words = token
                .split(is_unspaced_letter)
                .filter(|run| run.chars().any(char::is_alphanumeric))
                .count();
            unspaced.div_ceil(2) + other_words
        })
        .sum()
}

/// How many characters of `text` are full-width, taking two columns instead of one.
pub fn wide_chars(text: &str) -> usize {
    text.chars()
        .filter(|c| {
            matches!(c, '\u{1100}'..='\u{115F}' | '\u{3000}'..='\u{303E}'
                | '\u{30FB}' | '\u{AC00}'..='\u{D7A3}' | '\u{FF01}'..='\u{FF60}')
                || (is_unspaced_letter(*c) && !('\u{FF66}'..='\u{FF9D}').contains(c))
        })
        .count()
}

/// Printable test for one code point.
///
/// Covers Cc, Cf, Co, Zs, Zl and Zp by range. Unassigned code points are not tabled, so a
/// message quoting one of them can differ from the standard `repr` output.
fn is_printable(c: char) -> bool {
    let code = c as u32;
    if c == ' ' {
        return true;
    }
    let non_printable = matches!(code,
        0x00..=0x1f
        | 0x7f..=0xa0
        | 0xad
        | 0x600..=0x605
        | 0x61c
        | 0x6dd
        | 0x70f
        | 0x8e2
        | 0x1680
        | 0x180e
        | 0x2000..=0x200f
        | 0x2028..=0x202f
        | 0x205f..=0x206f
        | 0x3000
        | 0xd800..=0xf8ff
        | 0xfeff
        | 0xfff9..=0xfffb
        | 0x13430..=0x13438
        | 0x1bca0..=0x1bca3
        | 0x1d173..=0x1d17a
        | 0xe0001
        | 0xe0020..=0xe007f
        | 0xf0000..=0xffffd
        | 0x100000..=0x10fffd
    );
    !non_printable
}

/// Quoted display of a string, as used in the hreflang messages.
///
/// Uses single quotes unless the text holds a single quote and no double quote. Backslash,
/// the chosen quote, tab, newline and carriage return are escaped; other non-printable code
/// points become `\xhh`, `\uhhhh` or `\Uhhhhhhhh`.
pub fn repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if is_printable(c) => out.push(c),
            c => push_escape(&mut out, c as u32),
        }
    }
    out.push(quote);
    out
}

/// Append the \x, \u or \U escape for a code point.
fn push_escape(out: &mut String, code: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let (prefix, width) = if code <= 0xff {
        ('x', 2)
    } else if code <= 0xffff {
        ('u', 4)
    } else {
        ('U', 8)
    };
    out.push('\\');
    out.push(prefix);
    for shift in (0..width).rev() {
        let nibble = ((code >> (shift * 4)) & 0xf) as usize;
        out.push(HEX[nibble] as char);
    }
}

/// Capitalize: first code point in title case, the rest lower case.
///
/// The first code point uses the upper-case mapping, which matches the title-case mapping for
/// every code point that can appear in a script code after the ASCII comparison.
pub fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(text.len());
    if first.is_ascii() {
        out.push(first.to_ascii_uppercase());
    } else {
        out.extend(first.to_uppercase());
    }
    for c in chars {
        out.extend(c.to_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Behaviour is checked against fixed reference rows.
    #[test]
    fn words_are_counted_without_spaces_between_them() {
        assert_eq!(word_count("two words"), 2);
        assert_eq!(word_count("слова через пробел — тире"), 5);
        assert_eq!(word_count("検索エンジン"), 3);
        assert_eq!(word_count("SEOツールを使う。"), 4);
        assert_eq!(word_count(" \n "), 0);
    }

    #[test]
    fn full_width_characters_are_wide() {
        assert_eq!(wide_chars("Résumé, резюме"), 0);
        assert_eq!(wide_chars("検索エンジン SEO"), 6);
        assert_eq!(wide_chars("검색（A）"), 4);
        assert_eq!(wide_chars("ｱｲｳ"), 0);
    }

    #[test]
    fn strip_follows_python_isspace() {
        assert_eq!(strip("\u{1c}\u{3000}en\u{a0}"), "en");
        assert_eq!(strip("\u{200b}en"), "\u{200b}en");
    }

    #[test]
    fn repr_chooses_quotes_and_escapes_like_cpython() {
        assert_eq!(repr("en"), "'en'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(repr("a\tb\\c\n"), "'a\\tb\\\\c\\n'");
        assert_eq!(repr("\u{7f}"), "'\\x7f'");
        assert_eq!(repr("\u{200b}"), "'\\u200b'");
        assert_eq!(repr("\u{e000}"), "'\\ue000'");
        assert_eq!(repr("\u{1f600}"), "'\u{1f600}'");
    }

    #[test]
    fn capitalize_title_cases_the_first_code_point() {
        assert_eq!(capitalize("hANS"), "Hans");
        assert_eq!(capitalize("zzzz"), "Zzzz");
        assert_eq!(capitalize(""), "");
    }
}
