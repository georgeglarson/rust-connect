//! A log for a report, on the command line
//!
//! Single Responsibility: start it, and write it to a file.

use std::io::Write;

use crate::cli::client::ApiClient;
use crate::cli::{CliError, ReportAction};

pub(super) fn run(
    client: &ApiClient,
    action: &ReportAction,
    json: bool,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let record = |on: bool| {
        let change = serde_json::json!({ "recording": on });
        client.put_json("/api/v1/report", &change)
    };
    let ReportAction::Save { file } = action else {
        let body = record(true)?;
        if json {
            writeln!(out, "{body}")?;
        } else {
            writeln!(
                out,
                "{}",
                tr!("Everything is logged in detail now. Do what does not work, then: rust-connect report save")
            )?;
        }
        return Ok(());
    };
    // Not over what is there: it may be an earlier one.
    let mut to = std::fs::File::create_new(file).map_err(|e| {
        CliError::Usage(tr!(
            "cannot write {path}: {why}",
            path = file.display(),
            why = e
        ))
    })?;
    let saved = record(false).and_then(|body| {
        client.get_file("/api/v1/report/log", &mut to)?;
        Ok(body)
    });
    let body = saved.inspect_err(|_| {
        // Half of one is no use, and would be in the way of the next.
        let _ = std::fs::remove_file(file);
    })?;
    if json {
        writeln!(out, "{body}")?;
    } else {
        let file = file.display();
        writeln!(out, "{}", tr!("Saved {file}. Look through it before you give it away: the names of files and of what is played can be in it.", file))?;
    }
    Ok(())
}
