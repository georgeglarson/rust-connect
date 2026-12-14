//! Notifications on the command line
//!
//! Single Responsibility: the devices' notifications, listed and answered,
//! and one sent to a device.

use std::io::Write;

use serde_json::json;

use super::{device_path, envelope_data, list_in, match_one, output, resolve_device_id, say};
use crate::cli::client::{percent_encode, ApiClient};
use crate::cli::{CliError, NotificationsAction};

pub(super) fn run(
    client: &ApiClient,
    device_id: &str,
    action: Option<&NotificationsAction>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let wanted = percent_encode(&device_id);
    let body = client.get(&format!(
        "/api/v1/notifications?device_id={wanted}&limit=200"
    ))?;
    let all = list_in(&envelope_data(&body)?, "notifications")?;
    let there: Vec<_> = all.iter().filter(|n| n["isCancel"] != true).collect();
    let Some(action) = action else {
        if json {
            writeln!(out, "{body}")?;
            return Ok(());
        }
        if there.is_empty() {
            writeln!(out, "{}", tr!("None."))?;
        }
        for note in there {
            show(note, out)?;
        }
        return Ok(());
    };
    let (id, what, request) = match action {
        NotificationsAction::Reply { id, text } => (id, "reply", json!({ "message": text })),
        NotificationsAction::Press { id, button } => (id, "action", json!({ "action": button })),
        NotificationsAction::Dismiss { id } => (id, "dismiss", json!({})),
    };
    let ids = there.iter().map(|n| n["id"].as_str().unwrap_or_default());
    let id = match_one(ids, id)?;
    let path = format!(
        "{}/notification/{}/{what}",
        device_path(&device_id),
        percent_encode(id)
    );
    let body = client.post_json(&path, &request)?;
    say(json, &body, tr!("Sent."), out)
}

fn show(note: &serde_json::Value, out: &mut impl Write) -> Result<(), CliError> {
    let text = |key: &str| output::one_line(note[key].as_str().unwrap_or_default());
    let title = Some(text("groupName")).filter(|name| !name.is_empty());
    let title = title.unwrap_or_else(|| text("title"));
    writeln!(out, "{}: {title}", text("appName"))?;
    let said = note["conversation"].as_array().into_iter().flatten();
    let mut said = said.filter(|m| m["content"].is_string()).peekable();
    if said.peek().is_none() {
        let words = note["text"].as_str().unwrap_or_default();
        writeln!(out, "    {}", output::lines(words))?;
    }
    for message in said {
        let part = |key: &str| message[key].as_str().unwrap_or_default();
        let (who, words) = (
            output::one_line(part("sender")),
            output::lines(part("content")),
        );
        writeln!(out, "    {who}: {words}")?;
    }
    let mut can = Vec::new();
    if note["replyId"].is_string() {
        can.push(tr!("reply").to_string());
    }
    let buttons = note["actions"].as_array().into_iter().flatten();
    let buttons = buttons.filter_map(|b| b.as_str());
    can.extend(buttons.map(|b| {
        let button = format!("{:?}", output::one_line(b));
        tr!("press {button}", button)
    }));
    if note["isClearable"] != false {
        can.push(tr!("dismiss").to_string());
    }
    writeln!(out, "    id {}", text("id"))?;
    if !can.is_empty() {
        writeln!(out, "    {}", can.join(", "))?;
    }
    Ok(())
}

pub(super) fn notify(
    client: &ApiClient,
    device_id: &str,
    title: &str,
    text: &str,
    app: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/notification", device_path(&device_id));
    let note = json!({ "title": title, "text": text, "appName": app });
    let body = client.post_json(&path, &note)?;
    say(json, &body, &tr!("Sent to {device_id}.", device_id), out)
}
