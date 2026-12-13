//! What an installed application is called, by its id.
//!
//! Single Responsibility: read the name and icon out of a `.desktop` file
//! (the Desktop Entry Specification).

use std::path::PathBuf;

#[derive(Debug, Default, PartialEq)]
pub(crate) struct DesktopEntry {
    /// In the user's language, if it is there.
    pub(crate) name: Option<String>,
    pub(crate) icon: Option<String>,
}

/// The entry of `id`, with or without its `.desktop`. Reads files: not for
/// an async task.
pub(crate) fn find(id: &str, data_dirs: &[PathBuf]) -> Option<DesktopEntry> {
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    // It comes from whoever is on the bus, and is no path.
    if id.is_empty() || id.contains('/') {
        return None;
    }
    let file = format!("applications/{id}.desktop");
    let text = |dir: &PathBuf| std::fs::read_to_string(dir.join(&file)).ok();
    let text = data_dirs.iter().find_map(text)?;
    Some(parse(&text, &language()))
}

/// `de_AT` of `de_AT.UTF-8`.
fn language() -> String {
    let set = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set);
    let locale = locale.unwrap_or_default();
    let end = locale.find(['.', '@']).unwrap_or(locale.len());
    locale[..end].to_string()
}

fn parse(text: &str, language: &str) -> DesktopEntry {
    // The first group is the application; others are what it can do.
    let group = text
        .lines()
        .skip_while(|line| line.trim() != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['));
    let pairs: Vec<_> = group.filter_map(|line| line.split_once('=')).collect();
    let value = |key: &str| {
        let found = pairs.iter().find(|(its, _)| its.trim_end() == key)?;
        Some(found.1.trim()).filter(|value| !value.is_empty())
    };
    let short = language.split('_').next().unwrap_or_default();
    let name = value(&format!("Name[{language}]"))
        .or_else(|| value(&format!("Name[{short}]")))
        .or_else(|| value("Name"));
    DesktopEntry {
        name: name.map(str::to_string),
        icon: value("Icon").map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const FILES: &str = "# a comment\n[Desktop Entry]\nType=Application\nName = Files\n\
        Name[de]=Dateien\nName[de_AT]=Dateien!\nIcon=org.gnome.Nautilus\n\n\
        [Desktop Action new]\nName=New window\nIcon=other\n";

    #[test]
    fn the_name_is_in_the_users_language() {
        let name = |language| parse(FILES, language).name.unwrap();
        assert_eq!(name("en_US"), "Files");
        assert_eq!(name("de_DE"), "Dateien");
        assert_eq!(name("de_AT"), "Dateien!");
        assert_eq!(parse(FILES, "").icon.unwrap(), "org.gnome.Nautilus");
        let only_actions = "[Desktop Entry]\nName=\n[Desktop Action new]\nName=New\n";
        assert_eq!(parse(only_actions, "de"), DesktopEntry::default());
    }

    #[test]
    fn an_entry_is_found_by_its_id_only() {
        let data = tempfile::tempdir().unwrap();
        let dirs = [PathBuf::from("/no/such"), data.path().to_path_buf()];
        std::fs::create_dir(data.path().join("applications")).unwrap();
        for file in ["applications/org.x.Files.desktop", "secret.desktop"] {
            std::fs::write(data.path().join(file), FILES).unwrap();
        }
        for id in ["org.x.Files", "org.x.Files.desktop"] {
            assert!(find(id, &dirs).is_some());
        }
        for id in ["org.x.Other", "../secret", ""] {
            assert_eq!(find(id, &dirs), None);
        }
    }
}
