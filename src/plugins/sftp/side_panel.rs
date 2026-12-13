//! Mounted devices in the file manager's side panel
//!
//! Single Responsibility: keep the devices' folders among the places file
//! managers list: GTK's bookmarks, and the places of KDE's.
//!
//! The packaged service cannot write to those files, so the daemon has the
//! command `rust-connect side-panel` do it outside its sandbox.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::plugins::notification::escape_markup;
use crate::utils::file_url;

/// What a file should hold, given what it holds.
type Edit = fn(&str, &Path, &[PathBuf]) -> Option<String>;

/// The files, and whether one that is not there is made. KDE's is made by
/// the first program of theirs that wants it, with the places it begins with.
fn files() -> Vec<(PathBuf, Edit, bool)> {
    let mut files: Vec<(PathBuf, Edit, bool)> = Vec::new();
    if let Some(config) = dirs::config_dir() {
        files.push((config.join("gtk-3.0/bookmarks"), bookmarks, true));
    }
    if let Some(data) = dirs::data_dir() {
        files.push((data.join("user-places.xbel"), places, false));
    }
    files
}

/// Have `folders` be the only ones of those below `root` that are listed.
pub(super) async fn list(root: PathBuf, folders: Vec<PathBuf>) {
    // Never the files of whoever runs the tests.
    if cfg!(any(test, feature = "test-helpers")) {
        return;
    }
    let (root_, folders_) = (root.clone(), folders.clone());
    let unchanged = tokio::task::spawn_blocking(move || {
        let mut changes = files().into_iter();
        changes.all(|file| changed(&file, &root_, &folders_).is_none())
    });
    if unchanged.await.unwrap_or(true) {
        return;
    }
    let mut args = vec![OsString::from("side-panel"), OsString::from("--")];
    args.push(root.into());
    args.extend(folders.into_iter().map(OsString::from));
    crate::utils::outside::run_this_program(args).await;
}

/// What `side-panel` does.
pub fn write(root: &Path, folders: &[PathBuf]) -> std::io::Result<()> {
    write_all(files(), root, folders)
}

/// One that cannot be written does not keep the others from it.
fn write_all(
    files: Vec<(PathBuf, Edit, bool)>,
    root: &Path,
    folders: &[PathBuf],
) -> std::io::Result<()> {
    let written = files.iter().filter_map(|file| {
        let new = changed(file, root, folders)?;
        Some(replace(&file.0, &new))
    });
    let written: Vec<_> = written.collect();
    written.into_iter().collect()
}

fn changed(
    (path, edit, create): &(PathBuf, Edit, bool),
    root: &Path,
    folders: &[PathBuf],
) -> Option<String> {
    let now = match std::fs::read_to_string(path) {
        Ok(now) => now,
        // A link to what is gone is someone's, and is not replaced.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && *create && !path.is_symlink() => {
            String::new()
        }
        Err(_) => return None,
    };
    edit(&now, root, folders).filter(|new| *new != now)
}

fn replace(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    // It may be a link into someone's collection of settings.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mut new = tempfile::NamedTempFile::new_in(folder)?;
    new.write_all(content.as_bytes())?;
    if let Ok(old) = std::fs::metadata(&path) {
        new.as_file().set_permissions(old.permissions())?;
    }
    new.persist(&path)?;
    Ok(())
}

/// Where each of our entries points begins like this.
fn below(root: &Path) -> String {
    format!("{}/", file_url::of(root))
}

/// Whether what follows that is a device. A folder further down is one the
/// user added.
fn is_device(rest: &str) -> bool {
    let url = rest.split([' ', '"']).next().unwrap_or(rest);
    let device = url.trim_end_matches('/');
    !device.is_empty() && !device.contains('/')
}

fn title(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    name.to_string_lossy().into_owned()
}

/// GTK's: a line with the URL and the name for each.
fn bookmarks(now: &str, root: &Path, folders: &[PathBuf]) -> Option<String> {
    let ours = below(root);
    let is_ours = |line: &&str| line.strip_prefix(&ours).is_some_and(is_device);
    let others = now.lines().filter(|line| !is_ours(line));
    let mut new: Vec<String> = others.map(String::from).collect();
    for folder in folders {
        new.push(format!("{} {}", file_url::of(folder), title(folder)));
    }
    Some(new.into_iter().map(|line| line + "\n").collect())
}

/// KDE's, in the same format as the recent files.
fn places(now: &str, root: &Path, folders: &[PathBuf]) -> Option<String> {
    const END: &str = "</xbel>";
    let mut new = now.to_string();
    let ours = format!("<bookmark href=\"{}", below(root));
    let mut from = 0;
    while let Some(start) = new[from..].find(&ours).map(|at| from + at) {
        const CLOSE: &str = "</bookmark>";
        if !is_device(&new[start + ours.len()..]) {
            from = start + ours.len();
            continue;
        }
        let end = start + new[start..].find(CLOSE)? + CLOSE.len();
        // With the rest of its lines.
        let start = new[..start].trim_end_matches([' ', '\t']).len();
        let end = end + usize::from(new[end..].starts_with('\n'));
        new.replace_range(start..end, "");
        from = start;
    }
    let end = new.rfind(END)?;
    for folder in folders.iter().rev() {
        let url = file_url::of(folder);
        let title = escape_markup(&title(folder));
        let entry = format!(
            r#" <bookmark href="{url}">
  <title>{title}</title>
  <info>
   <metadata owner="http://freedesktop.org">
    <bookmark:icon name="smartphone"/>
   </metadata>
   <metadata owner="http://www.kde.org">
    <ID>{url}</ID>
   </metadata>
  </info>
 </bookmark>
"#
        );
        new.insert_str(end, &entry);
    }
    Some(new)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const ROOT: &str = "/run/user/1/rust-connect/devices";

    fn phone(name: &str) -> PathBuf {
        Path::new(ROOT).join(name)
    }

    #[test]
    fn gtk_bookmarks_get_the_devices_and_keep_the_rest() {
        let own = "file:///home/me/Music\nfile:///home/me/a b Mine";
        let root = Path::new(ROOT);
        let with = bookmarks(own, root, &[phone("My S21"), phone("B")]).unwrap();
        assert_eq!(
            with,
            format!("{own}\nfile://{ROOT}/My%20S21 My S21\nfile://{ROOT}/B B\n")
        );
        let with = bookmarks(&with, root, &[phone("B")]).unwrap();
        assert_eq!(with, format!("{own}\nfile://{ROOT}/B B\n"));
        assert_eq!(bookmarks(&with, root, &[]).unwrap(), format!("{own}\n"));
        assert_eq!(bookmarks("", root, &[]).unwrap(), "");
        let all = format!("file://{ROOT}/ My devices\n");
        assert_eq!(bookmarks(&all, root, &[]).unwrap(), all);
        let deeper = format!("file://{ROOT}/B/DCIM My photos\n");
        assert_eq!(bookmarks(&deeper, root, &[]).unwrap(), deeper);
    }

    #[test]
    fn kde_places_get_the_devices_and_keep_the_rest() {
        let own = "<?xml version=\"1.0\"?>\n<xbel>\n <bookmark href=\"file:///home/me\">\n  <title>Home</title>\n </bookmark>\n</xbel>\n";
        let root = Path::new(ROOT);
        let with = places(own, root, &[phone("A & B"), phone("C")]).unwrap();
        assert!(with.contains("<title>A &amp; B</title>"), "{with}");
        let at = |what: &str| with.find(what).unwrap();
        assert!(at("<title>Home") < at("<title>A") && at("<title>A") < at("<title>C"));
        assert!(with.ends_with(" </bookmark>\n</xbel>\n"));
        assert_eq!(with.matches("</bookmark>").count(), 3);
        assert_eq!(places(&with, root, &[]).unwrap(), own);
        let deeper = with.replace("/C\"", "/C/DCIM\"");
        let without = places(&deeper, root, &[]).unwrap();
        assert!(without.contains("/C/DCIM\""), "{without}");
        assert_eq!(without.matches("</bookmark>").count(), 2);
        assert_eq!(places("no such file", root, &[phone("C")]), None);
    }

    #[test]
    fn a_file_is_written_only_when_something_changes() {
        let temp = tempfile::tempdir().unwrap();
        let file = |name: &str, create| (temp.path().join(name), bookmarks as Edit, create);
        let (missing, root) = (file("a", false), Path::new(ROOT));
        assert_eq!(changed(&missing, root, &[phone("C")]), None);
        let made = file("new/a", true);
        assert_eq!(changed(&made, root, &[]), None);
        let new = changed(&made, root, &[phone("C")]).unwrap();
        replace(&made.0, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&made.0).unwrap(), new);
        assert_eq!(changed(&made, root, &[phone("C")]), None);

        // The first cannot be replaced.
        let (bad, good) = (file("new/a", true), file("good", true));
        let locked = temp.path().join("new");
        let mode = |mode| std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(&locked, mode(0o500)).unwrap();
        let written = write_all(vec![bad, good], root, &[phone("D")]);
        std::fs::set_permissions(&locked, mode(0o700)).unwrap();
        assert!(written.is_err());
        assert!(temp.path().join("good").is_file());

        // A link stays one.
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&made.0, &link).unwrap();
        replace(&link, "x").unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&made.0).unwrap(), "x");

        // Also one that leads nowhere now.
        std::fs::remove_file(&made.0).unwrap();
        let link = (link, bookmarks as Edit, true);
        assert_eq!(changed(&link, root, &[phone("C")]), None);
    }
}
