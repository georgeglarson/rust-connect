//! The moment between the end of this daemon and the next one
//!
//! Single Responsibility: stay away long enough for devices to see that this
//! computer was gone.
//!
//! KDE Connect on Android gives a link that ended 300 ms to come back
//! (LanLink.kt, `startListening`). With one that does, it goes on as if
//! nothing had been, and does not tell again what it has told: how full its
//! battery is comes only when that changes.

use std::time::Duration;

use crate::protocol::ConnectionManager;

/// With time for the end of the link to get there.
const AWAY: Duration = Duration::from_secs(1);

/// A link that does not end is not waited for any longer.
const ENDS_WITHIN: Duration = Duration::from_secs(3);

/// Returns once every link has been closed for a while; at once when that is
/// so already.
pub(super) async fn stay_away(links: &ConnectionManager) {
    let ended = async {
        while !links.connected_device_ids().await.is_empty() || links.closing.are_any() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let _ = tokio::time::timeout(ENDS_WITHIN, ended).await;
    if let Some(last) = links.closing.last() {
        tokio::time::sleep_until(last + AWAY).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::api::handlers::device_tests::{connect_paired_peer, test_state, PEER_ID};
    use std::time::Instant;

    /// What the phone gives a link to come back, and as much again.
    const NOTICED: Duration = Duration::from_millis(600);

    #[tokio::test]
    async fn devices_see_that_this_computer_is_gone() {
        let (state, _dir) = test_state();
        let links = &state.connection_manager;
        let since = Instant::now();
        stay_away(links).await;
        assert!(since.elapsed() < NOTICED, "nobody was there");

        let _peer = connect_paired_peer(&state).await;
        let phone = PEER_ID.to_string();
        let generation = links.get_generation(&phone).await.unwrap();
        let ends = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            links.disconnect(&phone, generation).await.unwrap();
            Instant::now()
        };
        let (ended, ()) = tokio::join!(ends, stay_away(links));
        assert!(ended.elapsed() >= NOTICED);

        // Nothing is left to wait for.
        let since = Instant::now();
        stay_away(links).await;
        assert!(since.elapsed() < NOTICED);
    }

    /// One is out of the map before it is closed.
    #[tokio::test]
    async fn a_link_that_is_being_closed_is_waited_for() {
        let (state, _dir) = test_state();
        let links = &state.connection_manager;
        let one = links.closing.begin();
        let closes = async {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            drop(one);
            Instant::now()
        };
        let (closed, ()) = tokio::join!(closes, stay_away(links));
        assert!(closed.elapsed() >= NOTICED);
    }
}
