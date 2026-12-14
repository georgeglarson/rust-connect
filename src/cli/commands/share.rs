//! Files on the command line
//!
//! Single Responsibility: send files to a device, and show or cancel what
//! is on its way.

use std::io::{IsTerminal, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;

use super::{device_path, envelope_data, resolve_device_id, say};
use crate::cli::client::{percent_encode, ApiClient};
use crate::cli::CliError;
use crate::plugins::share::{Direction, Transfer, TransferState};

const TRANSFERS: &str = "/api/v1/transfers";

struct Sending {
    path: PathBuf,
    name: String,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

pub(super) fn send(
    client: &ApiClient,
    device_id: &str,
    files: &[PathBuf],
    open: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let (links, files): (Vec<&PathBuf>, Vec<&PathBuf>) = files.iter().partition(|f| is_link(f));
    if open && !links.is_empty() {
        let why = tr!("--open is for files: a device opens links as it is set to");
        return Err(CliError::Usage(why.to_string()));
    }
    // All of them can be read, or none is sent.
    let files = files
        .into_iter()
        .map(|f| look_at(f))
        .collect::<Result<Vec<_>, _>>()?;
    let device_id = resolve_device_id(client, device_id)?;
    for link in links {
        let path = format!("{}/share/url", device_path(&device_id));
        let link = link.to_string_lossy();
        let body = client.post_json(&path, &json!({ "url": link }))?;
        say(
            json,
            &body,
            &tr!("Sent {link} to {device_id}.", link, device_id),
            out,
        )?;
    }
    let total = files.iter().map(|f| f.size).sum();
    let batch = uuid::Uuid::new_v4().to_string();
    let mut progress = Progress::new(total);

    for (done, file) in files.iter().enumerate() {
        let mut path = format!(
            "{}/share/send?filename={}&open={open}&batch={batch}&files={}&total_size={total}",
            device_path(&device_id),
            percent_encode(&file.name),
            files.len(),
        );
        for (key, time) in [
            ("last_modified", file.modified),
            ("creation_time", file.created),
        ] {
            let since = time.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
            if let Some(since) = since {
                path.push_str(&format!("&{key}={}", since.as_millis()));
            }
        }
        let content = std::fs::File::open(&file.path).map_err(|e| {
            let e = CliError::Api(e.to_string());
            why(client, &batch, &file.name, done, files.len(), e)
        })?;
        progress.start(&file.name);
        let sent = client.post_file(&path, file.size, progress.of(content, file.size));
        progress.clear();
        let body = sent.map_err(|e| why(client, &batch, &file.name, done, files.len(), e))?;
        if json {
            writeln!(out, "{body}")?;
        } else {
            let (name, size) = (&file.name, file.size);
            writeln!(
                out,
                "{}",
                tr!(
                    "Sent {name} ({size} bytes) to {device_id}.",
                    name,
                    size,
                    device_id
                )
            )?;
        }
    }
    Ok(())
}

pub(super) fn text(
    client: &ApiClient,
    device_id: &str,
    text: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/share/text", device_path(&device_id));
    let body = client.post_json(&path, &json!({ "text": text }))?;
    say(
        json,
        &body,
        &tr!("Sent the text to {device_id}.", device_id),
        out,
    )
}

/// `https://…`, `tel:…` and the like. `file://` is a file, and so is
/// whatever there is one of here.
pub(super) fn is_link(file: &Path) -> bool {
    let text = file.to_string_lossy();
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    let mut letters = scheme.chars();
    letters.next().is_some_and(|c| c.is_ascii_alphabetic())
        && letters.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        && !rest.is_empty()
        && !scheme.eq_ignore_ascii_case("file")
        && !file.exists()
}

fn unreadable(path: &Path, e: &std::io::Error) -> CliError {
    CliError::Usage(tr!(
        "cannot read {path}: {why}",
        path = path.display(),
        why = e
    ))
}

fn look_at(file: &Path) -> Result<Sending, CliError> {
    let path = from_url(file);
    let metadata = std::fs::metadata(&path).map_err(|e| unreadable(&path, &e))?;
    if !metadata.is_file() {
        let path = path.display();
        return Err(CliError::Usage(tr!("{path} is not a regular file", path)));
    }
    let mut content = std::fs::File::open(&path).map_err(|e| unreadable(&path, &e))?;
    // As everything below /proc.
    let hides =
        metadata.len() == 0 && content.read(&mut [0]).map_err(|e| unreadable(&path, &e))? > 0;
    if hides {
        let path = path.display();
        return Err(CliError::Usage(tr!(
            "{path} does not say how large it is; send a copy of it",
            path
        )));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok(Sending {
        name: name.into_owned(),
        size: metadata.len(),
        modified: metadata.modified().ok(),
        created: metadata.created().ok(),
        path,
    })
}

/// The path a `file://` URL stands for, as file managers pass them.
/// Anything else is a path already.
pub(super) fn from_url(file: &Path) -> PathBuf {
    crate::utils::file_url::path(file.as_os_str().as_bytes()).unwrap_or_else(|| file.to_path_buf())
}

/// What went wrong. When the connection broke while a file was going out,
/// the daemon knows better than we do.
fn why(
    client: &ApiClient,
    batch: &str,
    name: &str,
    done: usize,
    files: usize,
    error: CliError,
) -> CliError {
    let transfer = list(client)
        .ok()
        .and_then(|all| all.into_iter().find(|t| t.batch.as_deref() == Some(batch)));
    let mut error = error;
    if let Some(transfer) = transfer {
        if transfer.state == TransferState::Running {
            // Nothing more is coming; it need not wait for it.
            let _ = client.delete(&format!("{TRANSFERS}/{}", transfer.id));
        }
        if let (CliError::Unreachable(_), Some(reason)) = (&error, transfer.error) {
            error = CliError::Api(reason);
        }
    }
    let CliError::Api(reason) = &error else {
        return error;
    };
    let reason = crate::l10n::text(reason);
    CliError::Api(if files > 1 {
        tr!(
            "{name} was not sent (after {done} of {files} files): {reason}",
            name,
            done,
            files,
            reason
        )
    } else {
        tr!("{name} was not sent: {reason}", name, reason)
    })
}

fn list(client: &ApiClient) -> Result<Vec<Transfer>, CliError> {
    let data = envelope_data(&client.get(TRANSFERS)?)?;
    let list = data.get("transfers").cloned().unwrap_or_default();
    serde_json::from_value(list)
        .map_err(|e| CliError::Api(format!("daemon reply has no list of transfers: {e}")))
}

pub(super) fn transfers(
    client: &ApiClient,
    cancel: Option<u64>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    if let Some(id) = cancel {
        let body = client.delete(&format!("{TRANSFERS}/{id}"))?;
        if json {
            writeln!(out, "{body}")?;
        } else {
            writeln!(out, "{}", tr!("Cancelled transfer {id}.", id))?;
        }
        return Ok(());
    }
    if json {
        writeln!(out, "{}", client.get(TRANSFERS)?)?;
        return Ok(());
    }
    let all = list(client)?;
    if all.is_empty() {
        writeln!(out, "{}", tr!("No files were sent or received."))?;
    }
    for transfer in all {
        writeln!(out, "{}", line(&transfer))?;
    }
    Ok(())
}

fn line(t: &Transfer) -> String {
    let what = match t.files {
        // The other side names it, and this is a terminal.
        1 => t.filename.escape_debug().to_string(),
        files => tr!("{count} files", count = files),
    };
    let device = &t.device_id;
    let what = match t.direction {
        Direction::Receiving => tr!("{what} from {device}", what, device),
        Direction::Sending => tr!("{what} to {device}", what, device),
    };
    let state = match t.state {
        TransferState::Running => match t.percent() {
            Some(percent) => format!("{percent}%"),
            None => tr!("{size} bytes so far", size = t.bytes_done),
        },
        TransferState::Done => tr!("done").to_string(),
        TransferState::Cancelled => tr!("cancelled").to_string(),
        TransferState::Failed if t.files > 1 => {
            tr!(
                "failed, {done} of {count} done",
                done = t.files_done,
                count = t.files
            )
        }
        TransferState::Failed => tr!("failed").to_string(),
    };
    let why = t
        .error
        .as_ref()
        .map(|e| format!(" ({})", crate::l10n::text(e)));
    let id = t.id;
    format!("{id:>4}  {what}: {state}{}", why.unwrap_or_default())
}

/// The share of it that is read so far, on a terminal.
struct Progress {
    shown: bool,
    total: u64,
    read: u64,
    name: String,
    last: Option<Instant>,
}

impl Progress {
    fn new(total: u64) -> Self {
        Self {
            shown: std::io::stderr().is_terminal(),
            total,
            read: 0,
            name: String::new(),
            last: None,
        }
    }

    fn start(&mut self, name: &str) {
        self.name = name.to_string();
    }

    /// `size` bytes of it, as was announced.
    fn of<R: Read>(&mut self, content: R, size: u64) -> Counted<'_, R> {
        Counted {
            content: content.take(size),
            progress: self,
        }
    }

    fn moved(&mut self, bytes: usize) {
        self.read += bytes as u64;
        let due = self
            .last
            .is_none_or(|t| t.elapsed() > Duration::from_millis(200));
        if self.shown && due {
            self.last = Some(Instant::now());
            let percent = u128::from(self.read) * 100 / u128::from(self.total.max(1));
            eprint!(
                "\r\x1b[K{:>3}% {}",
                percent.min(100),
                self.name.escape_debug()
            );
        }
    }

    fn clear(&mut self) {
        if self.shown && self.last.take().is_some() {
            eprint!("\r\x1b[K");
        }
    }
}

struct Counted<'a, R> {
    content: std::io::Take<R>,
    progress: &'a mut Progress,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let bytes = self.content.read(buffer)?;
        if bytes == 0 && self.content.limit() > 0 && !buffer.is_empty() {
            // The rest would be waited for without end.
            return Err(std::io::Error::other("the file became shorter"));
        }
        self.progress.moved(bytes);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_file_url_is_its_path() {
        for (given, path) in [
            ("file:///tmp/a%20b%25.txt", "/tmp/a b%.txt"),
            ("file://localhost/tmp/%C3%BC", "/tmp/ü"),
            ("file:///tmp/100%", "/tmp/100%"),
            ("/tmp/a%20b", "/tmp/a%20b"),
            ("a.txt", "a.txt"),
        ] {
            assert_eq!(from_url(Path::new(given)), Path::new(path), "{given}");
        }
    }

    #[test]
    fn what_is_sent_is_as_long_as_was_announced() {
        let mut read = Vec::new();
        let mut progress = Progress::new(3);
        let longer = progress.of(&b"abcd"[..], 3).read_to_end(&mut read);
        assert_eq!((longer.unwrap(), read.as_slice()), (3, &b"abc"[..]));
        let shorter = progress.of(&b"ab"[..], 3).read_to_end(&mut read);
        assert_eq!(shorter.unwrap_err().to_string(), "the file became shorter");
    }

    #[test]
    fn a_file_that_hides_its_size_is_not_sent_as_an_empty_one() {
        let error = look_at(Path::new("/proc/self/status")).err().unwrap();
        assert!(error.to_string().contains("does not say how large"));
        let empty = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(look_at(empty.path()).ok().unwrap().size, 0);
    }

    #[test]
    fn a_transfer_is_a_line() {
        let one = Transfer {
            id: 3,
            filename: "a\u{1b}.jpg".to_string(),
            bytes: Some(10),
            bytes_done: 5,
            ..Transfer::new("phone", Direction::Sending)
        };
        assert_eq!(line(&one), "   3  a\\u{1b}.jpg to phone: 50%");
        let failed = Transfer {
            state: TransferState::Failed,
            files: 3,
            files_done: 1,
            error: Some("gone".to_string()),
            ..Transfer::new("phone", Direction::Receiving)
        };
        assert_eq!(
            line(&failed),
            "   0  3 files from phone: failed, 1 of 3 done (gone)"
        );
    }
}
