//! Transfers on the desktop
//!
//! Single Responsibility: the popup that shows how far a transfer is, and
//! the words for how it ended.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::transfers::{Direction, Ongoing, Transfer, TransferState};
use crate::config::alerts::Occasion;
use crate::plugins::desktop_popup::{DesktopPopups, Popup, Stays};

/// One that is over sooner gets no popup of its own.
const SHOWN_AFTER: Duration = Duration::from_secs(1);
const CHANGED_EVERY: Duration = Duration::from_secs(1);

const CANCEL: &str = "cancel";

/// Show the transfer until it is over, with a button to end it.
pub(super) fn follow(popups: &Arc<DesktopPopups>, ongoing: &Ongoing) {
    let popups = popups.clone();
    let mut changes = ongoing.changes();
    let cancel = ongoing.cancel.clone();
    tokio::spawn(async move {
        if tokio::time::timeout(SHOWN_AFTER, over(&mut changes))
            .await
            .is_ok()
        {
            return;
        }
        let transfer = changes.borrow_and_update().clone();
        let device_id = transfer.device_id.clone();
        let Some(name) = popups.device_name(&device_id).await else {
            return;
        };
        let mut popup = progress(&transfer, &name);
        let Some(mut shown) = popups.post(&device_id, popup.clone()).await else {
            return;
        };
        let mut is_open = true;
        loop {
            tokio::select! {
                answer = shown.answer(), if is_open => {
                    if answer.as_deref() == Some(CANCEL) {
                        cancel.cancel();
                        // Some desktops leave it open.
                        shown.close().await;
                        return;
                    }
                    // Closed, it stays away; the transfer goes on.
                    is_open = false;
                }
                () = over(&mut changes) => break,
                () = tokio::time::sleep(CHANGED_EVERY), if is_open => {
                    let now = progress(&changes.borrow_and_update(), &name);
                    if now != popup {
                        shown.change(&device_id, &now).await;
                        popup = now;
                    }
                }
            }
        }
        if is_open {
            shown.close().await;
        }
    });
}

/// Say how sending ended. When it was quick and went well, whoever sent it
/// knows already.
pub(super) fn sent(popups: &Arc<DesktopPopups>, ongoing: &Ongoing) {
    let transfer = ongoing.now();
    if transfer.state == TransferState::Done && ongoing.started.elapsed() < SHOWN_AFTER {
        return;
    }
    let popups = popups.clone();
    tokio::spawn(async move {
        let device_id = &transfer.device_id;
        let Some(name) = popups.device_name(device_id).await else {
            return;
        };
        if let Some(popup) = ending(&transfer, &name) {
            popups.post(device_id, popup).await;
        }
    });
}

async fn over(changes: &mut watch::Receiver<Transfer>) {
    // Nobody left to change it: over as well.
    let _ = changes
        .wait_for(|transfer| transfer.state != TransferState::Running)
        .await;
}

fn progress(transfer: &Transfer, device: &str) -> Popup {
    let (file, count) = (&transfer.filename, transfer.files);
    let summary = match (transfer.direction, count) {
        (Direction::Receiving, 1) => tr!("Receiving {file} from {device}", file, device),
        (Direction::Receiving, _) => tr!("Receiving {count} files from {device}", count, device),
        (Direction::Sending, 1) => tr!("Sending {file} to {device}", file, device),
        (Direction::Sending, _) => tr!("Sending {count} files to {device}", count, device),
    };
    let mut body = Vec::new();
    if let Some(percent) = transfer.percent() {
        body.push(format!("{percent}%"));
    } else if transfer.bytes_done > 0 {
        body.push(format!("{:.1} MB", transfer.bytes_done as f64 / 1e6));
    }
    if transfer.files > 1 {
        let number = (transfer.files_done + transfer.files_failed + 1).min(transfer.files);
        body.push(tr!("file {number}: {file}", number, file));
    }
    Popup {
        summary,
        body: body.join(", "),
        buttons: vec![(CANCEL, tr!("Cancel"))],
        stays: Stays::Quietly,
        silent: true,
        about: Some(Occasion::Files),
        ..Popup::default()
    }
}

/// How it ended, for a popup, or `None` when the user ended it.
pub(super) fn ending(transfer: &Transfer, device: &str) -> Option<Popup> {
    use Direction::{Receiving, Sending};
    let Transfer {
        files: count,
        files_done: done,
        filename: file,
        ..
    } = transfer;
    let is_done = match transfer.state {
        TransferState::Running | TransferState::Cancelled => return None,
        TransferState::Done => true,
        TransferState::Failed => false,
    };
    let summary = match (transfer.direction, is_done, count) {
        (Receiving, true, 1) => tr!("Received {file} from {device}", file, device),
        (Receiving, true, _) => tr!("Received {count} files from {device}", count, device),
        (Receiving, false, 1) => tr!("{file} was not received from {device}", file, device),
        (Receiving, false, _) => tr!(
            "Received {done} of {count} files from {device}",
            done,
            count,
            device
        ),
        (Sending, true, 1) => tr!("Sent {file} to {device}", file, device),
        (Sending, true, _) => tr!("Sent {count} files to {device}", count, device),
        (Sending, false, 1) => tr!("{file} was not sent to {device}", file, device),
        (Sending, false, _) => tr!(
            "Sent {done} of {count} files to {device}",
            done,
            count,
            device
        ),
    };
    Some(Popup {
        summary,
        body: crate::l10n::text(transfer.error.as_deref().unwrap_or_default()).to_string(),
        stays: Stays::AsUsual,
        about: Some(Occasion::Files),
        ..Popup::default()
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::transfers::Transfers;
    use super::*;
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::plugins::desktop_popup::registry_with;

    async fn shown() -> (Desktop, Arc<DesktopPopups>) {
        let desktop = Desktop::start().await;
        let popups = Arc::new(DesktopPopups::default());
        desktop
            .show(&popups, registry_with("phone", "My phone").await)
            .await;
        (desktop, popups)
    }

    fn start(files: u32) -> Ongoing {
        let transfers = Arc::new(Transfers::default());
        transfers.start(Transfer {
            files,
            filename: "a.jpg".to_string(),
            bytes: Some(200),
            ..Transfer::new("phone", Direction::Receiving)
        })
    }

    #[tokio::test]
    async fn a_long_one_is_shown_and_can_be_cancelled() {
        let (desktop, popups) = shown().await;
        let quick = start(1);
        follow(&popups, &quick);
        quick.file_done();
        quick.finish();
        let ongoing = start(1);
        follow(&popups, &ongoing);
        let popup = desktop.popup(1).await;
        assert_eq!(popup.summary, "Receiving a.jpg from My phone");
        assert_eq!(popup.body, "0%");
        assert_eq!(popup.buttons, ["cancel", "Cancel"]);
        assert_eq!(u8::try_from(popup.hints["urgency"].clone()).unwrap(), 0);

        ongoing.update(|t| t.bytes_done = 50);
        let popup = desktop.popup(2).await;
        assert_eq!((popup.replaces, popup.body.as_str()), (1, "25%"));
        desktop.press(1, "cancel").await;
        until(|| ongoing.cancel.is_cancelled()).await;
        until(|| desktop.closed() == [1]).await;
        ongoing.finish();
        assert_eq!(desktop.count(), 2, "none for the quick one");
    }

    #[tokio::test]
    async fn its_popup_goes_when_it_is_over() {
        let (desktop, popups) = shown().await;
        let ongoing = start(2);
        follow(&popups, &ongoing);
        assert_eq!(desktop.popup(1).await.body, "0%, file 1: a.jpg");
        ongoing.file_done();
        ongoing.file_done();
        ongoing.finish();
        until(|| desktop.closed() == [1]).await;
        assert!(!ongoing.cancel.is_cancelled());
    }

    /// Closing the popup is not cancelling, and it does not come back.
    #[tokio::test]
    async fn a_closed_popup_leaves_the_transfer_alone() {
        let (desktop, popups) = shown().await;
        let ongoing = start(1);
        follow(&popups, &ongoing);
        desktop.popup(1).await;
        desktop.dismiss(1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        ongoing.update(|t| t.bytes_done = 100);
        tokio::time::sleep(CHANGED_EVERY + Duration::from_millis(200)).await;
        assert_eq!(desktop.count(), 1);
        assert!(!ongoing.cancel.is_cancelled());
    }

    #[tokio::test]
    async fn sending_that_was_quick_and_went_well_is_not_told() {
        let (desktop, popups) = shown().await;
        let quick = start(1);
        quick.file_done();
        quick.finish();
        sent(&popups, &quick);
        // Ends with nothing done.
        let failed = start(1);
        failed.finish();
        sent(&popups, &failed);
        assert!(desktop.popup(1).await.summary.contains("not"));
        assert_eq!(desktop.count(), 1);
    }

    #[test]
    fn the_ending_says_what_came_of_it() {
        let end = |direction, state, files, files_done| {
            let transfer = Transfer {
                state,
                files,
                files_done,
                filename: "a.jpg".to_string(),
                ..Transfer::new("phone", direction)
            };
            ending(&transfer, "X").map(|popup| popup.summary)
        };
        use Direction::{Receiving, Sending};
        use TransferState::{Cancelled, Done, Failed};
        for (direction, state, files, done, expected) in [
            (Receiving, Done, 1, 1, "Received a.jpg from X"),
            (Sending, Done, 3, 3, "Sent 3 files to X"),
            (Receiving, Failed, 1, 0, "a.jpg was not received from X"),
            (Sending, Failed, 1, 0, "a.jpg was not sent to X"),
            (Receiving, Failed, 5, 2, "Received 2 of 5 files from X"),
        ] {
            assert_eq!(
                end(direction, state, files, done).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(end(Receiving, Cancelled, 1, 0), None);
    }
}
