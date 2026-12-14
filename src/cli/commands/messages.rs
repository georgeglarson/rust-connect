//! Messages on the command line
//!
//! Single Responsibility: a phone's conversations: list them, read one,
//! send a message, and save a file that came with one.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde_json::json;

use super::{device_path, envelope_data, output, resolve_device_id};
use crate::cli::client::ApiClient;
use crate::cli::{CliError, MessagesAction};
use crate::plugins::sms::attachments::part_id;
use crate::plugins::sms::sending::MAX_FILES_BYTES;
use crate::plugins::sms::{SmsMessage, SmsThread};

/// As many conversations as the API gives at once.
const PAGE: usize = 200;

pub(super) fn run(
    client: &ApiClient,
    device_id: &str,
    action: Option<&MessagesAction>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device = device_path(&resolve_device_id(client, device_id)?);
    match action {
        None => list(client, &device, json, out),
        Some(MessagesAction::Show { conversation, last }) => {
            show(client, &device, *conversation, *last, json, out)
        }
        Some(MessagesAction::Send {
            text,
            to,
            conversation,
            file,
            sim,
        }) => {
            let mut message = json!({ "messageBody": text });
            match conversation {
                Some(conversation) => message["threadId"] = json!(conversation),
                None => message["addresses"] = json!(to),
            }
            if let Some(sim) = sim {
                message["subId"] = json!(sim);
            }
            check_size(file)?;
            let files = file.iter().map(|path| read(path));
            message["attachments"] = files.collect::<Result<_, _>>()?;
            // Pictures go to the phone before this is answered.
            let path = format!("{device}/sms/send");
            let body = client.post_json_within(&path, &message, None)?;
            if json {
                writeln!(out, "{body}")?;
            } else {
                // Whether it went on to the network, only the phone knows.
                writeln!(out, "{}", tr!("Given to the phone to send."))?;
            }
            Ok(())
        }
        Some(MessagesAction::Save { file, path }) => save(client, &device, *file, path, out),
    }
}

/// `data[key]` of what the daemon answers.
fn fetch<T: DeserializeOwned>(client: &ApiClient, path: &str, key: &str) -> Result<T, CliError> {
    let data = envelope_data(&client.get(path)?)?;
    let value = data.get(key).cloned().unwrap_or_default();
    serde_json::from_value(value)
        .map_err(|e| CliError::Api(format!("daemon reply has no \"{key}\": {e}")))
}

fn list(
    client: &ApiClient,
    device: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let mut threads: Vec<SmsThread> = Vec::new();
    for page in 1.. {
        let path = format!("{device}/sms/threads?page={page}&limit={PAGE}");
        let more: Vec<SmsThread> = fetch(client, &path, "threads")?;
        let last = more.len() < PAGE;
        threads.extend(more);
        if last {
            break;
        }
    }
    if json {
        let threads = json!({ "conversations": threads });
        writeln!(out, "{threads}")?;
        return Ok(());
    }
    if threads.is_empty() {
        writeln!(out, "{}", tr!("No conversations yet."))?;
    }
    for thread in threads {
        let addresses = thread.addresses.iter().filter_map(|a| a.address.as_deref());
        let who = match &thread.name {
            Some(name) => name.clone(),
            None => addresses.collect::<Vec<_>>().join(", "),
        };
        let new = if thread.unread {
            format!("{} ", tr!("new"))
        } else {
            String::new()
        };
        let said = match thread.snippet.as_deref() {
            None | Some("") => tr!("(picture or file)"),
            Some(text) => text,
        };
        let (id, date) = (
            thread.thread_id,
            output::local_time(thread.date.unwrap_or_default()),
        );
        writeln!(
            out,
            "{id:>6}  {date}  {new}{}: {}",
            output::one_line(&who),
            output::one_line(said)
        )?;
    }
    Ok(())
}

fn show(
    client: &ApiClient,
    device: &str,
    conversation: i64,
    last: usize,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let path = format!("{device}/sms/threads/{conversation}");
    // Until it was asked for, only its newest message is here. A phone that
    // is away has nobody to ask: what is here is shown.
    let asked = client.post_empty(&format!("{path}/request?wait=true"));
    let messages: Vec<SmsMessage> = fetch(client, &path, "messages")?;
    if let Err(e) = asked {
        // Beside what is shown, which may not be all of it.
        eprintln!("{}", e.why());
    }
    let messages = &messages[messages.len().saturating_sub(last)..];
    if json {
        let messages = json!({ "messages": messages });
        writeln!(out, "{messages}")?;
        return Ok(());
    }
    if messages.is_empty() {
        writeln!(
            out,
            "{}",
            tr!("Nothing here of conversation {conversation}.", conversation)
        )?;
    }
    for message in messages {
        // The first address is who wrote it, also in a group.
        let from = message.addresses.first().and_then(|a| a.address.as_deref());
        let who = if message.is_received() {
            from.unwrap_or(tr!("unknown"))
        } else {
            tr!("me")
        };
        let (date, who) = (
            output::local_time(message.date.unwrap_or_default()),
            output::one_line(who),
        );
        let body = message.body.as_deref().unwrap_or_default();
        writeln!(out, "{date}  {who}: {}", output::lines(body))?;
        for file in message.attachments.iter().flatten() {
            let kind = file["mime_type"].as_str().unwrap_or("unknown");
            if let Some(id) = part_id(file) {
                let kind = output::one_line(kind);
                writeln!(out, "    {}", tr!("file {id} ({kind})", id, kind))?;
            }
        }
    }
    Ok(())
}

fn unreadable(path: &Path, e: &std::io::Error) -> CliError {
    CliError::Usage(tr!(
        "cannot read {path}: {why}",
        path = path.display(),
        why = e
    ))
}

/// Before any is read: one picked by mistake may not fit in memory.
fn check_size(files: &[PathBuf]) -> Result<(), CliError> {
    let mut total = 0;
    for path in files {
        let size = std::fs::metadata(path).map_err(|e| unreadable(path, &e))?;
        // A pipe or a device may never end.
        if !size.is_file() {
            let why = tr!("{path} is not a file", path = path.display());
            return Err(CliError::Usage(why));
        }
        total += size.len();
    }
    if total > MAX_FILES_BYTES as u64 {
        let why = tr!("the files are larger than 20 MB together");
        return Err(CliError::Usage(why.to_string()));
    }
    Ok(())
}

fn read(path: &Path) -> Result<serde_json::Value, CliError> {
    use base64::Engine;
    let content = std::fs::read(path).map_err(|e| unreadable(path, &e))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok(json!({
        "fileName": name,
        "mimeType": mime_guess::from_path(path).first_or_octet_stream().essence_str(),
        "base64EncodedFile": base64::engine::general_purpose::STANDARD.encode(content),
    }))
}

fn save(
    client: &ApiClient,
    device: &str,
    file: i64,
    path: &PathBuf,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let failed = |e: std::io::Error| {
        CliError::Usage(tr!(
            "cannot write {path}: {why}",
            path = path.display(),
            why = e
        ))
    };
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    // Only a whole file gets the name, and none is written over.
    let mut part = tempfile::NamedTempFile::new_in(folder).map_err(failed)?;
    let size = client.get_file(&format!("{device}/sms/attachments/{file}"), &mut part)?;
    part.persist_noclobber(path).map_err(|e| failed(e.error))?;
    let path = path.display();
    writeln!(out, "{}", tr!("Saved {path} ({size} bytes).", path, size))?;
    Ok(())
}
