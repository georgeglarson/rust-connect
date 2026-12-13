//! What can be on a clipboard
//!
//! Single Responsibility: tell text, a file and a picture apart, from the
//! types a program offers for what was copied.

use std::path::PathBuf;
use std::sync::Arc;

use crate::utils::file_url;

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Content {
    Text(String),
    /// A file copied in a file manager, or received for the clipboard.
    File(PathBuf),
    Picture(Picture),
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Picture {
    /// Of the file it becomes.
    pub extension: &'static str,
    pub bytes: Arc<[u8]>,
}

/// Without what was copied: it may be a password.
impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => write!(f, "Text({} bytes)", text.len()),
            Self::File(_) => write!(f, "File"),
            Self::Picture(picture) => {
                write!(f, "{}({} bytes)", picture.extension, picture.bytes.len())
            }
        }
    }
}

impl Content {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::File(_) | Self::Picture(_) => None,
        }
    }

    /// What the file is called, unless it is text.
    pub fn filename(&self) -> Option<String> {
        match self {
            Self::Text(_) => None,
            Self::File(path) => Some(path.file_name()?.to_string_lossy().into_owned()),
            Self::Picture(picture) => Some(format!("picture.{}", picture.extension)),
        }
    }
}

/// A form in which the clipboard can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    Text,
    Files,
    Picture {
        mime: &'static str,
        extension: &'static str,
    },
}

pub(super) const FILES: &str = "text/uri-list";

/// The pictures that are passed on, the preferred one first: most programs
/// offer the same one in several formats.
const PICTURES: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
    ("image/svg+xml", "svg"),
    ("image/tiff", "tiff"),
    ("image/bmp", "bmp"),
];

/// The forms to try, in order, for the types on offer, one a line.
///
/// Files come first, as a file manager also offers their paths as text.
/// Text comes before a picture, as office programs add a picture of it.
/// Text that is only markup comes last: browsers add it to a picture.
pub(super) fn forms(types: &str) -> Vec<Form> {
    let offers = |wanted: &dyn Fn(&str) -> bool| types.lines().any(|line| wanted(line.trim()));
    let plain =
        offers(&|t| t.starts_with("text/plain") || ["UTF8_STRING", "STRING", "TEXT"].contains(&t));
    let picture = PICTURES
        .iter()
        .find(|(mime, _)| offers(&|t| t == *mime))
        .map(|&(mime, extension)| Form::Picture { mime, extension });

    let mut forms = Vec::new();
    if offers(&|t| t == FILES) {
        forms.push(Form::Files);
    }
    if plain {
        forms.push(Form::Text);
    } else {
        forms.extend(picture);
    }
    if forms.is_empty() || (forms == [Form::Files] && offers(&|t| t != FILES)) {
        forms.push(Form::Text);
    }
    forms
}

impl Form {
    /// What was read in this form, or `None` when there is nothing in it.
    pub(super) fn content(self, bytes: Vec<u8>) -> Option<Content> {
        if bytes.is_empty() {
            return None;
        }
        match self {
            Self::Text => Some(Content::Text(String::from_utf8_lossy(&bytes).into_owned())),
            // Upstream takes the first too (clipboardlistener.cpp:88-94):
            // a clipboard packet carries one file.
            Self::Files => bytes
                .split(|b| *b == b'\n')
                .map(<[u8]>::trim_ascii)
                .find(|line| !line.is_empty() && !line.starts_with(b"#"))
                .and_then(file_url::path)
                .map(Content::File),
            Self::Picture { extension, .. } => Some(Content::Picture(Picture {
                extension,
                bytes: bytes.into(),
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const PNG: Form = Form::Picture {
        mime: "image/png",
        extension: "png",
    };

    #[test]
    fn what_was_copied_is_told_from_its_types() {
        for (types, wanted) in [
            // A text editor, and one that names its type the X11 way.
            ("text/plain\ntext/plain;charset=utf-8", vec![Form::Text]),
            ("TARGETS\nUTF8_STRING", vec![Form::Text]),
            // A file manager.
            ("text/uri-list\ntext/plain", vec![Form::Files, Form::Text]),
            ("text/uri-list", vec![Form::Files]),
            // A screenshot, and a picture in a browser.
            ("image/jpeg\nimage/png", vec![PNG]),
            ("text/html\nimage/png", vec![PNG]),
            // Cells of a spreadsheet, with a picture of them.
            ("image/png\ntext/plain\ntext/html", vec![Form::Text]),
            // Nothing known is left to the text request, which then fails.
            ("text/html", vec![Form::Text]),
            ("", vec![Form::Text]),
        ] {
            assert_eq!(forms(types), wanted, "{types:?}");
        }
    }

    #[test]
    fn the_first_file_of_a_list_is_taken() {
        let of = |list: &str| Form::Files.content(list.into());
        let file = |path: &str| Some(Content::File(path.into()));
        assert_eq!(
            of("# copied\r\nfile:///a%20b.txt\r\nfile:///c\r\n"),
            file("/a b.txt")
        );
        assert_eq!(of("file:///last"), file("/last"));
        assert_eq!(of("smb://server/share/a"), None);
        assert_eq!(of(""), None);
    }

    #[test]
    fn copied_text_is_not_in_the_debug_output() {
        let text = format!("{:?}", Content::Text("hunter2".into()));
        assert!(!text.contains("hunter2"), "{text}");
    }
}
