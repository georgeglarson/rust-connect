//! The texts that can be translated, and the translations there are.
//!
//! `po/rust-connect.pot` lists the texts. After changing one:
//! `UPDATE_TEXTS=1 cargo test --all-features --test translations`.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use rust_connect::l10n::{self, po};

/// Each text with the files it is in.
type Texts = BTreeMap<String, BTreeSet<String>>;

fn files(dir: &str, kind: &str) -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    let mut dirs = vec![root.join(dir)];
    while let Some(dir) = dirs.pop() {
        for file in std::fs::read_dir(dir).unwrap() {
            let file: PathBuf = file.unwrap().path();
            if file.is_dir() {
                dirs.push(file);
            } else if file.extension().is_some_and(|is| is == kind) {
                let name = file.strip_prefix(root).unwrap().display().to_string();
                found.push((name, std::fs::read_to_string(file).unwrap()));
            }
        }
    }
    assert!(!found.is_empty(), "{dir}: no .{kind}");
    found.sort();
    found
}

fn add(texts: &mut Texts, text: &str, file: &str) {
    if text.chars().any(char::is_alphabetic) {
        let files = texts.entry(text.to_string()).or_default();
        files.insert(file.to_string());
    }
}

/// What a literal is, in Rust, JavaScript, QML and Python.
fn unescaped(literal: &str) -> String {
    let mut out = String::new();
    let mut letters = literal.chars().peekable();
    while let Some(letter) = letters.next() {
        match (letter == '\\').then(|| letters.next()).flatten() {
            None => out.push(letter),
            Some('n') => out.push('\n'),
            // The line goes on below.
            Some('\n') => while letters.next_if(|next| next.is_whitespace()).is_some() {},
            Some(other) => out.push(other),
        }
    }
    out
}

/// The first argument of every call of `function`, where it is a literal.
fn calls(texts: &mut Texts, function: &str, file: &str, source: &str) {
    let call = format!(
        r#"(?s)\b{function}\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|`((?:[^`\\]|\\.)*)`)"#
    );
    for found in Regex::new(&call).unwrap().captures_iter(source) {
        let literal = (1..=3).find_map(|n| found.get(n)).unwrap();
        add(texts, &unescaped(literal.as_str()), file);
    }
}

/// What `translatePage` of the page looks up.
fn page(texts: &mut Texts, file: &str, html: &str) {
    const EMPTY: [&str; 5] = ["input", "meta", "br", "img", "hr"];
    let joined = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = |text: &str| {
        let text = text.replace("&quot;", "\"").replace("&lt;", "<");
        text.replace("&gt;", ">").replace("&amp;", "&")
    };
    let body = html.find("<body>").unwrap() + "<body>".len();
    let body = &html[body..html.find(r#"<script id="texts""#).unwrap()];
    let token = Regex::new(r#"(?s)<!--.*?-->|<(/?)(\w+)((?:[^>"]|"[^"]*")*)>|[^<]+"#).unwrap();
    let said = Regex::new(r#"\s(?:title|placeholder|aria-label)="([^"]*)""#).unwrap();
    // The elements it is in: whether their texts are not looked up.
    let mut open: Vec<(&str, bool)> = Vec::new();
    // The `data-tr` one it is in: how deep it is, and where it begins.
    let mut whole: Option<(usize, usize)> = None;
    for found in token.captures_iter(body) {
        let all = found.get(0).unwrap();
        let is_out = open.last().is_some_and(|(_, is_out)| *is_out) || whole.is_some();
        let Some(tag) = found.get(2).map(|tag| tag.as_str()) else {
            if !is_out && !all.as_str().starts_with("<!--") {
                add(texts, &plain(&joined(all.as_str())), file);
            }
            continue;
        };
        if &found[1] == "/" {
            let (was, _) = open.pop().unwrap();
            assert_eq!(was, tag, "{}", all.as_str());
            if let Some((_, from)) = whole.filter(|(depth, _)| *depth == open.len()) {
                add(texts, &joined(&body[from..all.start()]), file);
                whole = None;
            }
            continue;
        }
        let attributes = &found[3];
        let same = attributes.contains(r#"translate="no""#);
        let is_out = is_out || same || ["script", "style", "code"].contains(&tag);
        if !is_out {
            for said in said.captures_iter(attributes) {
                add(texts, &plain(&said[1]), file);
            }
        }
        if EMPTY.contains(&tag) {
            continue;
        }
        if attributes.contains("data-tr") {
            whole = Some((open.len(), all.end()));
        }
        open.push((tag, is_out));
    }
    assert!(open.is_empty(), "{open:?}");
}

/// The help of the command line.
fn help(texts: &mut Texts, command: &clap::Command) {
    let file = "src/cli/mod.rs";
    for text in l10n::help::texts(command) {
        add(texts, &text, file);
    }
    for command in command.get_subcommands() {
        help(texts, command);
    }
}

fn collected() -> Texts {
    let mut texts = Texts::new();
    for (file, source) in files("src", "rs") {
        // What the tests say is not shown to anybody.
        let source = source.split("#[cfg(test)]\nmod ").next().unwrap();
        if file.ends_with("tests.rs")
            || ["src/l10n/mod.rs", "src/l10n/po.rs"].contains(&file.as_str())
        {
            continue;
        }
        calls(&mut texts, "tr!", &file, source);
        calls(&mut texts, "text!", &file, source);
    }
    for (file, html) in files("src/api/ui", "html") {
        page(&mut texts, &file, &html);
        let script = html.split("function translatePage(").nth(1).unwrap();
        calls(&mut texts, "tr", &file, script);
    }
    help(
        &mut texts,
        &<rust_connect::cli::Cli as clap::CommandFactory>::command(),
    );
    for (file, source) in files("packaging/plasma", "qml") {
        calls(&mut texts, "i18n", &file, &source);
    }
    for (file, source) in files("packaging/desktop", "py") {
        calls(&mut texts, "_", &file, &source);
    }
    let named = Regex::new("(?m)^(?:Name|GenericName|Comment|Keywords)=(.*)$").unwrap();
    for (file, source) in files("packaging/desktop", "desktop") {
        for found in named.captures_iter(&source) {
            add(&mut texts, &found[1], &file);
        }
    }
    let said = Regex::new("<(?:summary|p|li)>(.*)</").unwrap();
    for (file, source) in files("packaging/desktop", "xml") {
        for found in said.captures_iter(&source) {
            add(&mut texts, &found[1], &file);
        }
    }
    for (file, source) in files("packaging/plasma", "json") {
        let about: serde_json::Value = serde_json::from_str(&source).unwrap();
        let about = about["KPlugin"]["Description"].as_str().unwrap();
        add(&mut texts, about, &file);
    }
    // The same in every language.
    texts.remove("Rust Connect");
    texts
}

fn quoted(text: &str) -> String {
    let text = text.replace('\\', r"\\").replace('"', "\\\"");
    format!("\"{}\"", text.replace('\n', "\\n"))
}

fn template(texts: &Texts) -> String {
    let mut out = String::from(
        "# The texts of Rust Connect, to copy for a new language: docs/translating.md.\n\
         # Written by tests/translations.rs.\n\
         msgid \"\"\nmsgstr \"\"\n\"Project-Id-Version: rust-connect\\n\"\n\
         \"MIME-Version: 1.0\\n\"\n\
         \"Content-Type: text/plain; charset=UTF-8\\n\"\n\
         \"Content-Transfer-Encoding: 8bit\\n\"\n",
    );
    for (text, files) in texts {
        let files: Vec<_> = files.iter().map(String::as_str).collect();
        let (files, text) = (files.join(" "), quoted(text));
        write!(out, "\n#: {files}\nmsgid {text}\nmsgstr \"\"\n").unwrap();
    }
    out
}

#[test]
fn the_template_has_every_text() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("po/rust-connect.pot");
    let now = template(&collected());
    if std::env::var_os("UPDATE_TEXTS").is_some() {
        std::fs::write(&path, &now).unwrap();
    }
    let is = std::fs::read_to_string(&path).unwrap_or_default();
    let missing: Vec<_> = now.lines().filter(|line| !is.contains(line)).collect();
    let old: Vec<_> = is.lines().filter(|line| !now.contains(line)).collect();
    assert!(
        now == is,
        "UPDATE_TEXTS=1 cargo test --all-features --test translations\n\
         not in it: {missing:#?}\nno longer used: {old:#?}"
    );
}

/// What must be in a translation as it is in the text.
fn fixed_parts(text: &str) -> Vec<String> {
    static PARTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\w+\}|%\d|<[^>]*>").unwrap());
    let mut parts: Vec<_> = PARTS.find_iter(text).map(|p| p.as_str().into()).collect();
    parts.sort();
    parts
}

#[test]
fn the_translations_fit_their_texts() {
    let texts = collected();
    let mut wrong = Vec::new();
    let mut languages = String::new();
    for (file, source) in files("po", "po") {
        let language = Path::new(&file).file_stem().unwrap().to_str().unwrap();
        if !source.contains(&format!("\"Language: {language}\\n\"")) {
            wrong.push(format!("{file}: says it is of another language"));
        }
        languages += &format!("{language}\n");
        let mut seen = BTreeSet::new();
        for (text, translated) in po::parse(&source).unwrap() {
            if !texts.contains_key(&text) {
                wrong.push(format!("{file}: not a text of ours: {text}"));
            } else if fixed_parts(&text) != fixed_parts(&translated) {
                wrong.push(format!("{file}: {text}\n    is not as in {translated}"));
            } else if text.matches('<').count() != translated.matches('<').count() {
                // The page puts some of them into its HTML.
                wrong.push(format!("{file}: a < that is not in: {text}"));
            } else if text.ends_with('\n') != translated.ends_with('\n') {
                wrong.push(format!("{file}: the end of the line in: {text}"));
            }
            if !seen.insert(text.clone()) {
                wrong.push(format!("{file}: there twice: {text}"));
            }
        }
        assert_eq!(l10n::texts(language).len(), seen.len(), "{language}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // What gettext goes by.
    let list = Path::new(env!("CARGO_MANIFEST_DIR")).join("po/LINGUAS");
    if std::env::var_os("UPDATE_TEXTS").is_some() {
        std::fs::write(&list, &languages).unwrap();
    }
    assert_eq!(std::fs::read_to_string(list).unwrap(), languages);
}

#[test]
fn texts_are_found_where_they_are() {
    let mut texts = Texts::new();
    let source = "tr!(\n  \"a \\\"b\\\" \\\n     c\", x) other!(\"no\") tr!(\"d\")";
    calls(&mut texts, "tr!", "f", source);
    calls(&mut texts, "tr", "f", r"str('no') tr('it\'s') + tr(`t`)");
    let html = r#"<html><body>
        <p title="T &amp; u">One
           two <input placeholder="P"> &lt;three</p><!-- <p>no</p> -->
        <p data-tr>All <code>x</code>
           of it</p><code>no</code><h1 translate="no">no <b title="no">no</b></h1>
        <script id="texts">"#;
    page(&mut texts, "f", html);
    let found: Vec<_> = texts.keys().map(String::as_str).collect();
    let expected = [
        "<three",
        "All <code>x</code> of it",
        "One two",
        "P",
        "T & u",
        "a \"b\" c",
        "d",
        "it's",
        "t",
    ];
    assert_eq!(found, expected);
}

/// The launchers' keywords, the English ones first, as the desktop entry spec
/// reads them: a list split by ASCII ';', which also ends it. Another
/// language's semicolon (Persian '؛', Chinese '；') makes the whole list one
/// keyword. Commas are house style: the spec allows them in a keyword, but
/// here one is a separator gone wrong.
#[test]
fn the_launchers_keywords_are_a_list_in_languages_that_translate_them() {
    let others = ['؛', '；', '⁏', '\u{37e}', '︔', '﹔', ',', '，', '、', '،'];
    let entries = files("packaging/desktop", "desktop");
    let lists: Vec<_> = entries
        .iter()
        .flat_map(|(_, source)| source.lines())
        .filter_map(|line| line.strip_prefix("Keywords="))
        .collect();
    assert!(!lists.is_empty(), "no launcher has keywords");
    let mut wrong = Vec::new();
    for keywords in lists {
        for (file, source) in files("po", "po") {
            let Some((_, translated)) = po::parse(&source)
                .unwrap()
                .into_iter()
                .find(|(text, _)| text == keywords)
            else {
                continue;
            };
            // The English words stay, first: a search in English finds it too.
            if !translated.starts_with(keywords) {
                wrong.push(format!(
                    "{file}: does not start with the English: {translated}"
                ));
            }
            let Some(list) = translated.strip_suffix(';') else {
                wrong.push(format!("{file}: does not end with ';': {translated}"));
                continue;
            };
            for keyword in list.split(';') {
                if keyword.trim().is_empty()
                    || keyword.trim() != keyword
                    || keyword.contains(others)
                {
                    wrong.push(format!(
                        "{file}: not one keyword: {keyword:?} in {translated}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The writing system a letter belongs to, for the scripts our languages use.
fn script(c: char) -> &'static str {
    match u32::from(c) {
        0x41..=0x5a
        | 0x61..=0x7a
        | 0xaa
        | 0xba
        | 0xc0..=0x2af
        | 0x1e00..=0x1eff
        | 0xff21..=0xff3a
        | 0xff41..=0xff5a => "Latin",
        0x2b0..=0x2ff => "modifier",
        0x370..=0x3ff | 0x1f00..=0x1fff => "Greek",
        0x400..=0x52f => "Cyrillic",
        0x590..=0x5ff => "Hebrew",
        0x600..=0x6ff | 0x750..=0x77f | 0xfb50..=0xfdff | 0xfe70..=0xfeff => "Arabic",
        0x900..=0x97f => "Devanagari",
        0xa00..=0xa7f => "Gurmukhi",
        0xb80..=0xbff => "Tamil",
        0xd00..=0xd7f => "Malayalam",
        0x10a0..=0x10ff | 0x1c90..=0x1cbf => "Georgian",
        0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af => "Hangul",
        0x3040..=0x309f => "Hiragana",
        0x30a0..=0x30ff | 0xff66..=0xff9f => "Katakana",
        0x3005..=0x3007 | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff => "Han",
        _ => "other",
    }
}

/// The scripts a language is written in, besides Latin, which names of
/// programs and the like bring into every language.
fn own_scripts(language: &str) -> &'static [&'static str] {
    match language {
        "ar" | "fa" | "ug" => &["Arabic"],
        "he" => &["Hebrew"],
        "el" => &["Greek"],
        "be" | "bg" | "ru" | "uk" | "tg" | "sr" | "sr@ijekavian" => &["Cyrillic"],
        "hi" | "sa" => &["Devanagari"],
        "pa" => &["Gurmukhi"],
        "ta" => &["Tamil"],
        "ml" => &["Malayalam"],
        "ka" => &["Georgian"],
        "ja" => &["Han", "Hiragana", "Katakana"],
        "ko" => &["Hangul"],
        "zh_CN" | "zh_TW" => &["Han"],
        _ => &[],
    }
}

/// Letters a language written in Latin letters does not use, where a machine
/// spelled it as another language: Uzbek as Turkish (ş for sh, ö for oʻ).
fn foreign_letters(language: &str) -> &'static str {
    match language {
        "uz" => "şŞçÇöÖğĞıİüÜ",
        _ => "",
    }
}

/// The Latin words of a translation that are not whole words of its English,
/// placeholders, markup and code aside.
fn stray_latin(text: &str, translated: &str) -> Vec<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+").unwrap());
    static KEPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{\w+\}|<[^>]*>|`[^`]*`|%\d").unwrap());
    // Names, and terms written in Latin letters in every language (the
    // English may have them only in the plural).
    let names = [
        "pc", "id", "super", "windows", "plasma", "kde", "connect", "url", "byte", "shell",
    ];
    let english: BTreeSet<String> = WORD
        .find_iter(text)
        .map(|w| w.as_str().to_lowercase())
        .collect();
    let bare = KEPT.replace_all(translated, " ");
    WORD.find_iter(&bare)
        .map(|w| w.as_str().to_owned())
        .filter(|w| {
            let w = w.to_lowercase();
            !english.contains(&w) && !names.contains(&w.as_str())
        })
        .collect()
}

#[test]
fn a_latin_word_counts_as_the_englishs_only_whole() {
    // The start of an English word is a word left half translated.
    assert_eq!(stray_latin("Monitor", "مانitor"), ["itor"]);
    assert_eq!(stray_latin("Monitor", "Mon شاشة"), ["Mon"]);
    assert!(stray_latin("Monitor {name}", "Monitor {name} شاشة").is_empty());
    assert!(stray_latin("Files as file:// URLs", "ملفات file:// URL").is_empty());
}

/// The entries of a `.po` file marked "# Machine translation.".
fn machine_translated(source: &str) -> Vec<(String, String)> {
    source
        .split("\n\n")
        .filter(|entry| entry.lines().any(|line| line == "# Machine translation."))
        .flat_map(|entry| po::parse(entry).unwrap())
        .collect()
}

#[test]
fn only_entries_marked_as_machine_translated_are_held_to_its_checks() {
    let source = "msgid \"\"\nmsgstr \"\"\n\n\
        # Machine translation.\nmsgid \"Pairing\"\nmsgstr \"Parowanie\"\n\n\
        msgid \"Paired\"\nmsgstr \"Sparowano\"\n\n\
        # Machine translation.\n#: src/a.rs:1\nmsgid \"Unknown\"\nmsgstr \"Nieznane\"\n";
    let marked: Vec<_> = machine_translated(source)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert_eq!(marked, ["Pairing", "Unknown"]);
}

/// What a machine left half done, in entries marked "# Machine translation."
/// (a person's translation is theirs to word): a translation that is only
/// dots, has an ellipsis or a question mark the English does not have, mixes
/// in another script, another language's letters or code the English does not
/// have, or, in a language not
/// written in Latin letters, carries Latin words the English does not have
/// (names such as PC and ID aside).
#[test]
fn no_translation_is_cut_short_or_in_mixed_scripts() {
    let letters = |text: &str| -> BTreeSet<&'static str> {
        text.chars()
            .filter(|c| c.is_alphabetic())
            .map(script)
            .collect()
    };
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\w+\}").unwrap());
    let ellipsis = |t: &str| t.contains("...") || t.contains('…');
    let question = |t: &str| t.contains(['?', '؟', '？']);
    let mut wrong = Vec::new();
    for (file, source) in files("po", "po") {
        let language = Path::new(&file).file_stem().unwrap().to_str().unwrap();
        let own = own_scripts(language);
        for (text, translated) in machine_translated(&source) {
            let dots = |t: &str| t.chars().all(|c| c == '.' || c == '…' || c.is_whitespace());
            if dots(&translated) && !dots(&text) {
                wrong.push(format!("{file}: only dots for: {text}"));
            } else if ellipsis(&translated) && !ellipsis(&text) {
                wrong.push(format!(
                    "{file}: an ellipsis the English lacks: {translated}"
                ));
            }
            if question(&translated) && !question(&text) {
                wrong.push(format!(
                    "{file}: a question the English does not ask: {translated}"
                ));
            }
            let foreign = foreign_letters(language);
            if translated.chars().any(|c| foreign.contains(c))
                && !text.chars().any(|c| foreign.contains(c))
            {
                wrong.push(format!(
                    "{file}: letters {language} does not use: {translated}"
                ));
            }
            // Code and markup the English does not have, placeholders aside.
            let symbols = |t: &str| -> BTreeSet<char> {
                let bare = PLACEHOLDER.replace_all(t, " ");
                bare.chars()
                    .filter(|c| "{}[]<>$`\\|^~".contains(*c))
                    .collect()
            };
            let extra: String = symbols(&translated).difference(&symbols(&text)).collect();
            if !extra.is_empty() {
                wrong.push(format!("{file}: {extra} the English lacks: {translated}"));
            }
            let mut allowed = letters(&text);
            allowed.extend(["Latin", "modifier"]);
            allowed.extend(own);
            let others: Vec<_> = letters(&translated).difference(&allowed).copied().collect();
            if !others.is_empty() {
                wrong.push(format!("{file}: {others:?} letters in: {translated}"));
            }
            if !own.is_empty() {
                let stray = stray_latin(&text, &translated);
                if !stray.is_empty() {
                    wrong.push(format!("{file}: Latin {stray:?} in: {translated}"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{}\n{} entries. A language new here needs its scripts in own_scripts(), \
         a script new here its letters in script(), and a name every language keeps in Latin letters goes in `names`.",
        wrong.join("\n"),
        wrong.len()
    );
}
