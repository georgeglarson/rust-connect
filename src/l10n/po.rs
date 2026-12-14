// Reading gettext's `.po` files. `build.rs` has this file too, so it uses
// nothing of the crate.

/// Each English text that has a translation, with it. Those marked fuzzy are
/// guesses that nobody looked at, and left out, as gettext does.
///
/// # Errors
/// The line that is not as such a file has it.
pub fn parse(file: &str) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    let mut entry = Entry::default();
    for (number, line) in file.lines().enumerate() {
        let line = line.trim();
        let wrong = || format!("line {}: {line}", number + 1);
        if let Some(text) = line.strip_prefix("msgid ") {
            entry.end(&mut found);
            entry.source = Some(quoted(text).ok_or_else(wrong)?);
        } else if let Some(text) = line.strip_prefix("msgstr ") {
            entry.translated = Some(quoted(text).ok_or_else(wrong)?);
        } else if line.starts_with('"') {
            let more = quoted(line).ok_or_else(wrong)?;
            let goes_on = entry.translated.as_mut().or(entry.source.as_mut());
            goes_on.ok_or_else(wrong)?.push_str(&more);
        } else if line.starts_with('#') || line.is_empty() {
            // What is said before an entry is of the next one.
            if entry.translated.is_some() {
                entry.end(&mut found);
            }
            entry.is_fuzzy |= line.starts_with("#,") && line.contains("fuzzy");
        } else {
            return Err(wrong());
        }
    }
    entry.end(&mut found);
    Ok(found)
}

#[derive(Default)]
struct Entry {
    source: Option<String>,
    translated: Option<String>,
    is_fuzzy: bool,
}

impl Entry {
    /// The one without a source is about the file.
    fn end(&mut self, found: &mut Vec<(String, String)>) {
        if self.source.is_none() {
            return;
        }
        let Entry {
            source,
            translated,
            is_fuzzy,
        } = std::mem::take(self);
        if let (Some(source), Some(translated), false) = (source, translated, is_fuzzy) {
            if !source.is_empty() && !translated.is_empty() {
                found.push((source, translated));
            }
        }
    }
}

fn quoted(text: &str) -> Option<String> {
    let inner = text.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut letters = inner.chars();
    while let Some(letter) = letters.next() {
        out.push(match letter {
            '\\' => match letters.next()? {
                'n' => '\n',
                't' => '\t',
                other => other,
            },
            '"' => return None,
            other => other,
        });
    }
    Some(out)
}
