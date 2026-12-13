//! The desktop's list of recent files
//!
//! Single Responsibility: add files to `recently-used.xbel`, which file
//! managers and "open" dialogs show as "recent files".
//!
//! The packaged service cannot write that file, so the daemon has the
//! command `rust-connect remember-files` do it outside its sandbox.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use tracing::debug;

const EMPTY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0"
      xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks"
      xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info"
>
</xbel>
"#;
const END: &str = "</xbel>";

/// Have the files added, without waiting for it.
pub(super) fn remember(files: &[PathBuf]) {
    // Never the list of whoever runs the tests.
    if cfg!(any(test, feature = "test-helpers")) || files.is_empty() {
        return;
    }
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    // What Linux calls the program once an update has replaced it.
    let program = program.to_string_lossy().replace(" (deleted)", "");
    let mut args = vec![OsString::from("remember-files"), OsString::from("--")];
    args.extend(files.iter().map(OsString::from));
    let mut command = tokio::process::Command::from(crate::utils::outside::command(program, &args));
    command.stdin(std::process::Stdio::null());
    // Each reads the list and replaces it: two at once would lose one's files.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    tokio::spawn(async move {
        let _turn = ONE_AT_A_TIME.lock().await;
        let ended = command.output().await;
        if !ended.as_ref().is_ok_and(|output| output.status.success()) {
            debug!(
                ?ended,
                event = "recent_files_failed",
                "Could not add to the recent files"
            );
        }
    });
}

/// Add the files to the user's list.
pub fn add(files: &[PathBuf]) -> std::io::Result<()> {
    let data = dirs::data_dir().ok_or(std::io::ErrorKind::NotFound)?;
    add_to(&data.join("recently-used.xbel"), files, Timestamp::now())
}

fn add_to(list: &Path, files: &[PathBuf], now: Timestamp) -> std::io::Result<()> {
    let mut known = match std::fs::read_to_string(list) {
        Ok(known) => known,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => EMPTY.to_string(),
        Err(e) => return Err(e),
    };
    for file in files {
        known = with(&known, file, now).ok_or(std::io::ErrorKind::InvalidData)?;
    }
    use std::io::Write;
    let folder = list.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    // Beside the list, readable to the user only as GTK has it.
    let mut new = tempfile::NamedTempFile::new_in(folder)?;
    new.write_all(known.as_bytes())?;
    new.persist(list)?;
    Ok(())
}

/// The list with this file in it, or `None` if it is not one, or has no
/// names for what goes in.
fn with(list: &str, file: &Path, now: Timestamp) -> Option<String> {
    if !["xmlns:bookmark=", "xmlns:mime="]
        .iter()
        .all(|name| list.contains(name))
    {
        return None;
    }
    let (list, others) = without(list, file);
    let (before, after) = list.rsplit_once(END)?;
    let url = crate::utils::file_url::of(file);
    let mime = mime_guess::from_path(file).first_or_octet_stream();
    let now = now.strftime("%Y-%m-%dT%H:%M:%SZ");
    Some(format!(
        r#"{before}  <bookmark href="{url}" added="{now}" modified="{now}" visited="{now}">
    <info>
      <metadata owner="http://freedesktop.org">
        <mime:mime-type type="{mime}"/>
        <bookmark:applications>
{others}          <bookmark:application name="Rust Connect" exec="&apos;xdg-open %u&apos;" modified="{now}" count="1"/>
        </bookmark:applications>
      </metadata>
    </info>
  </bookmark>
{END}{after}"#
    ))
}

/// An earlier file of that name may be in it. Returns the list without it,
/// and the other programs that opened it.
fn without(list: &str, file: &Path) -> (String, String) {
    const CLOSE: &str = "</bookmark>\n";
    let open = format!("  <bookmark href=\"{}\"", crate::utils::file_url::of(file));
    let found = list.find(&open).and_then(|start| {
        let length = list[start..].find(CLOSE)?;
        Some((start, start + length + CLOSE.len()))
    });
    let Some((start, end)) = found else {
        return (list.to_string(), String::new());
    };
    let others = list[start..end].split_inclusive('\n').filter(|line| {
        let line = line.trim();
        line.starts_with("<bookmark:application ")
            && line.ends_with("/>")
            && !line.contains(r#"name="Rust Connect""#)
    });
    let rest = format!("{}{}", &list[..start], &list[end..]);
    (rest, others.collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn files_are_added_and_the_rest_is_kept() {
        let temp = tempfile::TempDir::new().unwrap();
        let list = temp.path().join("share/recently-used.xbel");
        let at = |second| Timestamp::from_second(second).unwrap();
        let photo = PathBuf::from("/home/me/a photo & more.jpg");
        add_to(&list, &[photo.clone(), "/home/me/b".into()], at(0)).unwrap();
        add_to(&list, &[photo], at(60)).unwrap();
        let now = std::fs::read_to_string(&list).unwrap();
        assert!(now.starts_with("<?xml"));
        assert!(now.ends_with("</xbel>\n"));
        assert_eq!(now.matches("<bookmark href").count(), 2, "{now}");
        assert_eq!(now.matches("</bookmark>").count(), 2, "{now}");
        assert!(
            now.contains(
                r#"href="file:///home/me/a%20photo%20%26%20more.jpg" added="1970-01-01T00:01:00Z""#
            ),
            "{now}"
        );
        assert!(now.contains(r#"type="image/jpeg""#));
        assert!(now.contains(r#"href="file:///home/me/b" added="1970-01-01T00:00:00Z""#));
    }

    #[test]
    fn what_is_no_such_list_is_left_alone() {
        let temp = tempfile::TempDir::new().unwrap();
        let list = temp.path().join("recently-used.xbel");
        for other in ["something else", "<xbel version=\"1.0\"></xbel>"] {
            std::fs::write(&list, other).unwrap();
            assert!(add_to(&list, &["/a".into()], Timestamp::now()).is_err());
            assert_eq!(std::fs::read_to_string(&list).unwrap(), other);
        }
    }

    #[test]
    fn who_else_opened_the_file_stays_known() {
        let editor = r#"<bookmark:application name="Editor" exec="x" count="3"/>"#;
        let at = |second| Timestamp::from_second(second).unwrap();
        let file = Path::new("/a");
        let list = with(EMPTY, file, at(0)).unwrap();
        let ours = "<bookmark:application name";
        let list = list.replacen(ours, &format!("{editor}\n          {ours}"), 1);
        let list = with(&list, file, at(60)).unwrap();
        assert_eq!(list.matches(editor).count(), 1, "{list}");
        assert_eq!(list.matches(ours).count(), 2, "{list}");
    }
}
