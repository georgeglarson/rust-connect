//! What the user reads, in the user's language
//!
//! Single Responsibility: find a text's translation by the English one.
//!
//! The English text in the source is the key, as with gettext, and what is
//! shown where there is no translation. The translations are in `po/`, one
//! file per language; `docs/translating.md` is for whoever writes them.
//! Logs and the API's JSON stay English: programs and reports read those.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Display;
use std::io::Read;
use std::sync::LazyLock;

// `ALL: &[(&str, &[u8])]`: each language with its texts, as deflated JSON.
include!(concat!(env!("OUT_DIR"), "/texts.rs"));

/// The text in the user's language. `{name}` in it is the variable `name`, or
/// what is given as `name = value`.
macro_rules! tr {
    ($text:literal) => {
        $crate::l10n::text($text)
    };
    ($text:literal $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::l10n::fill($crate::l10n::text($text), &[
            $((stringify!($name), &tr!(@value $name $($value)?) as &dyn std::fmt::Display)),*
        ])
    };
    (@value $name:ident) => { $name };
    (@value $name:ident $value:expr) => { $value };
}

/// A text to be translated where it is shown, with [`text`].
macro_rules! text {
    ($text:literal) => {
        $text
    };
}

// Below the macros, which it uses.
pub mod help;
pub mod po;

/// The translation of `english`, or itself.
pub fn text(english: &str) -> &str {
    static OURS: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
        // The tests read the English ones, whoever runs them.
        if cfg!(any(test, feature = "test-helpers")) {
            return HashMap::new();
        }
        let language = of_environment(|name| std::env::var(name).ok());
        language.map(texts).unwrap_or_default()
    });
    OURS.get(english).map_or(english, String::as_str)
}

/// Put the values where `text` names them. What a value has in it is left
/// alone.
pub fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let named = after.split_once('}');
        let value = named.and_then(|(name, then)| {
            let (_, value) = values.iter().find(|(known, _)| *known == name)?;
            Some((value, then))
        });
        if let Some((value, then)) = value {
            out.push_str(&value.to_string());
            rest = then;
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// All texts of one of [`ALL`].
pub fn texts(language: &str) -> HashMap<String, String> {
    let found = ALL.iter().find(|(known, _)| *known == language);
    let mut json = Vec::new();
    found
        .and_then(|(_, packed)| {
            let mut packed = flate2::read::DeflateDecoder::new(*packed);
            packed.read_to_end(&mut json).ok()
        })
        .and_then(|_| serde_json::from_slice(&json).ok())
        .unwrap_or_default()
}

/// Whether the language is written from right to left.
pub fn is_right_to_left(language: &str) -> bool {
    let language = language.split(['_', '@']).next().unwrap_or_default();
    ["ar", "fa", "he", "ug"].contains(&language)
}

/// The language the environment asks for, as gettext reads it.
fn of_environment(var: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let var = |name| var(name).filter(|value| !value.is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(var)?;
    if is_none(&locale) {
        return None;
    }
    let several = var("LANGUAGE").unwrap_or_default();
    let wanted = several.split(':').filter(|tag| !tag.is_empty());
    choose(wanted.chain([locale.as_str()]))
}

/// The language a browser asks for with `Accept-Language`.
pub fn of_browser(accept_language: &str) -> Option<&'static str> {
    let mut wanted: Vec<(f32, &str)> = accept_language
        .split(',')
        .map(|one| {
            let (tag, weight) = one.split_once(';').unwrap_or((one, ""));
            let weight = weight.trim().strip_prefix("q=").map(str::parse);
            (weight.and_then(Result::ok).unwrap_or(1.0), tag.trim())
        })
        .filter(|(weight, tag)| *weight > 0.0 && !tag.is_empty())
        .collect();
    wanted.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    choose(wanted.into_iter().map(|(_, tag)| tag))
}

/// The locale of whoever wants none.
fn is_none(locale: &str) -> bool {
    let name = locale.split('.').next().unwrap_or_default();
    ["C", "POSIX"].contains(&name)
}

/// The first one wanted that there is; none for English.
fn choose<'a>(wanted: impl IntoIterator<Item = &'a str>) -> Option<&'static str> {
    for tag in wanted {
        let names = names(tag);
        let known = names.iter().find_map(|name| {
            let is = |(known, _): &&(&'static str, _)| known.eq_ignore_ascii_case(name);
            ALL.iter().find(is).map(|(known, _)| *known)
        });
        if known.is_some() {
            return known;
        }
        if names.iter().any(|name| name == "en") || is_none(tag) {
            return None;
        }
    }
    None
}

/// What our file for a tag may be called, the closest first: `de_AT` and `de`
/// for `de_AT.UTF-8` and `de-AT`.
fn names(tag: &str) -> Vec<Cow<'_, str>> {
    let (tag, variant) = tag.split_once('@').unwrap_or((tag, ""));
    let tag = tag.split('.').next().unwrap_or_default();
    let mut parts = tag.split(['-', '_']);
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    let parts: Vec<_> = parts.map(str::to_ascii_lowercase).collect();
    let has = |part: &str| parts.iter().any(|one| one == part);
    let language = match language.as_str() {
        "no" => "nb",
        "iw" => "he",
        "in" => "id",
        _ => &language,
    };
    let mut names = Vec::new();
    match language {
        "zh" => {
            let is_traditional =
                has("hant") || (!has("hans") && ["tw", "hk", "mo"].into_iter().any(has));
            names.push(if is_traditional { "zh_TW" } else { "zh_CN" }.into());
        }
        "sr" if has("latn") => names.push("sr@latin".into()),
        _ => {}
    }
    if !variant.is_empty() {
        names.push(format!("{language}@{variant}").into());
    }
    for part in &parts {
        names.push(format!("{language}_{part}").into());
        names.push(format!("{language}@{part}").into());
    }
    names.push(language.to_string().into());
    names
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_region_does_not_change_the_direction() {
        assert!(is_right_to_left("ar") && is_right_to_left("ar_EG"));
        assert!(!is_right_to_left("de") && !is_right_to_left("de_AT"));
    }

    #[test]
    fn values_go_where_the_text_names_them() {
        let name = "{size}";
        assert_eq!(tr!("{name} has {size}", name, size = 3), "{size} has 3");
        assert_eq!(tr!("nothing {else} {"), "nothing {else} {");
        assert_eq!(fill("{b}, {a}, {b}", &[("a", &1), ("b", &'x')]), "x, 1, x");
    }

    #[test]
    fn a_po_file_is_read() {
        let file = r#"
# Of the file.
msgid ""
msgstr "Language: de\n"

#: src/a.rs
msgid "Open"
msgstr "Öffnen"

#, fuzzy
msgid "Close"
msgstr "Schluss"

msgid "Not yet"
msgstr ""

# Over lines.
msgid ""
"A \"long\" "
"one\n"
msgstr ""
"Ein \"langer\" "
"Text\n"
msgid "Right after"
msgstr "Gleich"
"#;
        let is = |a: &str, b: &str| (a.to_string(), b.to_string());
        let expected = [
            is("Open", "Öffnen"),
            is("A \"long\" one\n", "Ein \"langer\" Text\n"),
            is("Right after", "Gleich"),
        ];
        assert_eq!(po::parse(file).unwrap(), expected);
        assert_eq!(po::parse("msgid \"a").unwrap_err(), "line 1: msgid \"a");
        assert!(po::parse("msgstr[0] \"a\"").is_err());
    }

    #[test]
    fn the_closest_language_there_is_comes_first() {
        let is = |tag: &str, expected: &[&str]| assert_eq!(names(tag), expected, "{tag}");
        is("de", &["de"]);
        is("de_AT.UTF-8", &["de_at", "de@at", "de"]);
        is("pt-BR", &["pt_br", "pt@br", "pt"]);
        is(
            "ca_ES.UTF-8@valencia",
            &["ca@valencia", "ca_es", "ca@es", "ca"],
        );
        is(
            "sr-Latn-RS",
            &["sr@latin", "sr_latn", "sr@latn", "sr_rs", "sr@rs", "sr"],
        );
        is(
            "zh-Hant-HK",
            &["zh_TW", "zh_hant", "zh@hant", "zh_hk", "zh@hk", "zh"],
        );
        is("zh", &["zh_CN", "zh"]);
        is("no", &["nb"]);
    }

    #[test]
    fn the_environment_is_read_as_gettext_reads_it() {
        let asks = |vars: &[(&str, &str)]| {
            let find = |name: &str| vars.iter().find(|(known, _)| *known == name);
            of_environment(|name| find(name).map(|(_, value)| value.to_string()))
        };
        assert_eq!(asks(&[]), None);
        assert_eq!(asks(&[("LANG", "de_AT.UTF-8")]), Some("de"));
        assert_eq!(asks(&[("LANG", "de_DE"), ("LC_ALL", "C.UTF-8")]), None);
        assert_eq!(
            asks(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "tlh:de:en")]),
            Some("de")
        );
        assert_eq!(asks(&[("LANG", "de_DE"), ("LANGUAGE", "en:de")]), None);
        assert_eq!(asks(&[("LANG", "C"), ("LANGUAGE", "de")]), None);
    }

    #[test]
    fn a_browser_says_what_it_likes_best() {
        assert_eq!(of_browser("de-AT,de;q=0.9,en;q=0.8"), Some("de"));
        assert_eq!(of_browser("en-US,en;q=0.9,de;q=0.8"), None);
        assert_eq!(of_browser("en;q=0.5, de"), Some("de"));
        assert_eq!(of_browser("tlh, de;q=0"), None);
        assert_eq!(of_browser(""), None);
    }

    #[test]
    fn each_language_has_texts() {
        for (language, _) in ALL {
            assert!(!texts(language).is_empty(), "{language}");
        }
        assert!(texts("tlh").is_empty());
    }
}
