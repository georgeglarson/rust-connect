//! A device's own files on the command line
//!
//! Single Responsibility: mount and unmount them, and open them in the file
//! manager.

use std::io::Write;
use std::time::Duration;

use serde_json::json;

use super::{device_path, envelope_data, resolve_device_id};
use crate::cli::client::ApiClient;
use crate::cli::CliError;

/// The daemon gives up on the device well before.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) fn mount(
    client: &ApiClient,
    device_id: &str,
    folder: Option<&str>,
    open: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let path = format!("{}/sftp/browse", device_path(&device_id));
    let wanted = json!({ "open": open, "folder": folder });
    let body = client.post_json_within(&path, &wanted, ANSWER_TIMEOUT)?;
    if json {
        writeln!(out, "{body}")?;
        return Ok(());
    }
    let files = envelope_data(&body)?;
    let missing = || CliError::Api("daemon reply does not say where the files are".to_string());
    writeln!(out, "{}", files["path"].as_str().ok_or_else(missing)?)?;
    let folders = files["folders"].as_array().map_or(&[][..], Vec::as_slice);
    for name in folders.iter().filter_map(|folder| folder["name"].as_str()) {
        writeln!(out, "  {name}")?;
    }
    if open && files["opened"] != true {
        writeln!(out, "{}", tr!("No file manager could be started."))?;
    }
    Ok(())
}

pub(super) fn unmount(
    client: &ApiClient,
    device_id: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let device_id = resolve_device_id(client, device_id)?;
    let body = client.delete(&format!("{}/sftp/mount", device_path(&device_id)))?;
    if json {
        writeln!(out, "{body}")?;
    }
    let state = envelope_data(&body)?;
    if state["mount_state"] != "unmounted" {
        let why = tr!("the files are still in use; close what has them open and try again");
        return Err(CliError::Api(why.to_string()));
    }
    if !json {
        writeln!(
            out,
            "{}",
            tr!("Unmounted the files of {device_id}.", device_id)
        )?;
    }
    Ok(())
}
