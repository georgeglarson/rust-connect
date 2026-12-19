//! Whether there is a newer version of this program
//!
//! Single Responsibility: ask GitHub once a day which version is the latest,
//! unless the user turned that off, and tell of a newer one. It is the only
//! thing the daemon asks the internet by itself. Nothing is downloaded.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::app::AppState;
use crate::plugins::desktop_popup::{Popup, Stays};
use crate::plugins::share::{UrlOpener, XdgOpenUrlOpener};

/// GitHub answers with a redirect to the page of the latest release, which
/// has the version in its address. Drafts and test releases are not among
/// them.
const LATEST: &str = "https://github.com/georgeglarson/rust-connect/releases/latest";
const RELEASE: &str = "https://github.com/georgeglarson/rust-connect/releases/tag/v";
/// What stands before the version in such an address.
const TAG: &str = "/releases/tag/v";

/// After the daemon has started: by then there usually is a network, and a
/// desktop that shows popups.
const FIRST: Duration = Duration::from_secs(60);
/// How long the answer of one check will do.
const A_DAY: SignedDuration = SignedDuration::from_hours(24);
/// How often to see whether that is over. Not one long sleep: the time a
/// laptop is suspended does not count in it.
const LOOK: Duration = Duration::from_secs(60 * 60);
/// A network that swallows everything gives no answer at all.
const NO_ANSWER: Duration = Duration::from_secs(30);

/// The buttons of the popup: a click on it, and the one it shows.
const CLICKED: &str = "default";
const OPEN: &str = "open";

/// A newer version, as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Update {
    pub version: String,
    /// The page that says what is new in it.
    pub url: String,
}

/// `1.2.3`, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version([u32; 3]);

impl Version {
    fn read(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|number| {
            let digits = number.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| number.parse().ok()).flatten()
        });
        let version = [numbers.next()??, numbers.next()??, numbers.next()??];
        numbers.next().is_none().then_some(Self(version))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// What is remembered, so that a restart neither asks nor tells again.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// When it last asked, whatever came of it.
    asked: Option<Timestamp>,
    latest: Option<String>,
    /// The version there was a popup of.
    told: Option<String>,
}

impl Kept {
    async fn read(path: &Path) -> Self {
        let bytes = tokio::fs::read(path).await.unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// A clock that was set back does not put it off.
    fn is_due(&self, now: Timestamp) -> bool {
        self.asked
            .is_none_or(|asked| asked > now || now.duration_since(asked) >= A_DAY)
    }
}

struct Checker {
    state: Arc<AppState>,
    latest: String,
    ours: Version,
    opener: Arc<dyn UrlOpener>,
    path: PathBuf,
    kept: Kept,
}

/// Until shutdown: see to it that the user hears of a new version.
pub(crate) fn watch(state: &Arc<AppState>) {
    // No test run is to ask GitHub.
    if cfg!(any(test, feature = "test-helpers")) {
        return;
    }
    let Some(ours) = Version::read(env!("CARGO_PKG_VERSION")) else {
        return;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let opener = Arc::new(XdgOpenUrlOpener);
        let mut checker = Checker::new(state, LATEST, ours, opener).await;
        checker.keep_looking().await;
    });
}

impl Checker {
    async fn new(
        state: Arc<AppState>,
        latest: &str,
        ours: Version,
        opener: Arc<dyn UrlOpener>,
    ) -> Self {
        let path = state.settings.data_dir.join("update-check.json");
        Self {
            kept: Kept::read(&path).await,
            latest: latest.to_string(),
            state,
            ours,
            opener,
            path,
        }
    }

    async fn keep_looking(&mut self) {
        let shutdown = self.state.shutdown.clone();
        let mut wanted = self.state.finding.update_check();
        self.show();
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(FIRST) => {}
        }
        loop {
            let on = *wanted.borrow_and_update();
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.look(Timestamp::now()) => {}
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                Ok(()) = wanted.changed() => {}
                () = tokio::time::sleep(LOOK), if on => {}
            }
        }
    }

    fn is_wanted(&self) -> bool {
        *self.state.finding.update_check().borrow()
    }

    /// Ask if it is time, and tell of what is new.
    async fn look(&mut self, now: Timestamp) {
        if self.is_wanted() && self.kept.is_due(now) {
            // First, so that one that is stopped meanwhile does not ask again.
            self.kept.asked = Some(now);
            self.save().await;
            match ask(self.latest.clone()).await {
                Ok(latest) => {
                    debug!(%latest, event = "update_checked", "Asked GitHub for the latest version");
                    self.kept.latest = Some(latest.to_string());
                }
                Err(error) => {
                    debug!(
                        error,
                        event = "update_check_failed",
                        "Could not ask GitHub for the latest version; the next try is in a day"
                    );
                }
            }
            self.save().await;
        }
        let Some(update) = self.show() else {
            return;
        };
        // It may have been turned off while the answer was on its way.
        if !self.is_wanted() {
            return;
        }
        if self.kept.told.as_ref() != Some(&update.version) && self.tell(&update).await {
            self.kept.told = Some(update.version);
            self.save().await;
        }
    }

    /// Have the API say what there is, as long as that is wanted, and give it
    /// back.
    fn show(&self) -> Option<Update> {
        let latest = self.kept.latest.as_deref().and_then(Version::read);
        let update = latest
            .filter(|latest| *latest > self.ours)
            .map(|latest| Update {
                version: latest.to_string(),
                url: format!("{RELEASE}{latest}"),
            });
        self.state.finding.set_update(update.clone());
        update
    }

    /// Whether there was a popup. While the desktop shows none, the next look
    /// tries again.
    async fn tell(&self, update: &Update) -> bool {
        let see = tr!("See what is new");
        let popup = Popup {
            summary: tr!(
                "Rust Connect {version} is available",
                version = update.version
            ),
            buttons: vec![(CLICKED, see), (OPEN, see)],
            stays: Stays::AsUsual,
            ..Popup::default()
        };
        // About no device.
        let Some(mut shown) = self.state.popups.post("", popup).await else {
            return false;
        };
        info!(version = %update.version, event = "update_available", "There is a newer version of Rust Connect");
        let (opener, url) = (self.opener.clone(), update.url.clone());
        let shutdown = self.state.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => {}
                button = shown.answer() => {
                    if matches!(button.as_deref(), Some(CLICKED | OPEN)) {
                        opener.open(&url).await;
                    }
                }
            }
        });
        true
    }

    async fn save(&self) {
        if let Err(e) = crate::utils::json_file::save(&self.path, &self.kept).await {
            warn!(error = %e, event = "update_check_not_saved", "Could not keep when the latest version was asked for");
        }
    }
}

/// The latest version there is at this address.
async fn ask(latest: String) -> std::result::Result<Version, String> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    // A thread of its own, not one of tokio's: those hold up the end of the
    // daemon until they are done.
    std::thread::spawn(move || {
        let _ = answer.send(redirected_to(&latest).and_then(|address| {
            let version = address.rsplit_once(TAG);
            version
                .and_then(|(_, version)| Version::read(version))
                .ok_or_else(|| format!("no version in {address:?}"))
        }));
    });
    answered.await.unwrap_or_else(|e| Err(e.to_string()))
}

/// Where this address redirects to. Only that is read, and it says nothing of
/// this computer but the name of the program.
fn redirected_to(address: &str) -> std::result::Result<String, String> {
    let agent = ureq::Agent::config_builder()
        .tls_config(crate::utils::https::tls())
        .user_agent("rust-connect")
        .max_redirects(0)
        .timeout_global(Some(NO_ANSWER))
        .build()
        .new_agent();
    let answer = agent.head(address).call().map_err(|e| e.to_string())?;
    let status = answer.status();
    let location = answer.headers().get("location");
    location
        .filter(|_| status.is_redirection())
        .and_then(|location| location.to_str().ok())
        .map(str::to_string)
        .ok_or_else(|| format!("{status} and no redirect"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::api::handlers::device_tests::test_state;
    use crate::plugins::desktop_popup::fake::{until, Desktop};
    use crate::services::finding::{change, computer, ComputerChange};
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Mutex;

    /// Stands in for GitHub: answers each request with this, and keeps it.
    struct Site {
        address: String,
        answer: Arc<Mutex<String>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Site {
        fn new(answer: &str) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("address").port();
            let answer = Arc::new(Mutex::new(answer.to_string()));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (says, seen) = (answer.clone(), asked.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.expect("stream");
                    let lines = BufReader::new(stream.try_clone().expect("clone")).lines();
                    let request: Vec<_> = lines
                        .map(|line| line.expect("line"))
                        .take_while(|line| !line.is_empty())
                        .collect();
                    seen.lock().expect("lock").push(request.join("\n"));
                    let says = says.lock().expect("lock").clone();
                    let _ = stream.write_all(says.as_bytes());
                }
            });
            Self {
                address: format!("http://127.0.0.1:{port}/releases/latest"),
                answer,
                asked,
            }
        }

        fn with(version: &str) -> Self {
            Self::new(&redirect(version))
        }

        fn now_has(&self, version: &str) {
            *self.answer.lock().expect("lock") = redirect(version);
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().expect("lock").clone()
        }
    }

    fn redirect(tag: &str) -> String {
        format!("HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/x/releases/tag/{tag}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    #[derive(Default)]
    struct Opened(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl UrlOpener for Opened {
        async fn open(&self, url: &str) -> bool {
            self.0.lock().expect("lock").push(url.to_string());
            true
        }
    }

    struct Rig {
        state: Arc<AppState>,
        desktop: Desktop,
        opened: Arc<Opened>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        async fn new() -> Self {
            let (state, dir) = test_state();
            state.connection_manager.set_device_identity("ours", "desk");
            let desktop = Desktop::start().await;
            desktop.show(&state.popups, state.registry.clone()).await;
            Self {
                state,
                desktop,
                opened: Arc::default(),
                _dir: dir,
            }
        }

        /// As the daemon has one after each start. It is 1.2.3.
        async fn checker(&self, site: &Site) -> Checker {
            let ours = Version([1, 2, 3]);
            Checker::new(self.state.clone(), &site.address, ours, self.opened.clone()).await
        }

        fn update(&self) -> Option<Update> {
            self.state.finding.update()
        }

        async fn turn(&self, on: bool) {
            let wanted = ComputerChange {
                update_check: Some(on),
                ..ComputerChange::default()
            };
            change(&self.state, wanted).await.expect("changed");
        }
    }

    fn at(hours: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + hours * 3600).expect("time")
    }

    #[test]
    fn a_version_is_three_numbers() {
        for (text, version) in [
            ("0.6.2", Some([0, 6, 2])),
            ("10.0.12", Some([10, 0, 12])),
            ("0.7", None),
            ("0.7.0.1", None),
            ("0.7.0-rc1", None),
            ("v0.7.0", None),
            ("0.7.+1", None),
            ("0..1", None),
            ("0.7.99999999999", None),
            ("", None),
        ] {
            assert_eq!(Version::read(text), version.map(Version), "{text}");
        }
        assert!(Version([0, 10, 0]) > Version([0, 9, 9]));
        assert!(Version::read(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[tokio::test]
    async fn a_newer_version_is_told_once_and_shown_until_it_is_there() {
        let rig = Rig::new().await;
        let site = Site::with("v1.10.0");
        let mut checker = rig.checker(&site).await;
        checker.look(at(0)).await;

        let update = Update {
            version: "1.10.0".into(),
            // Never the address that was sent.
            url: format!("{RELEASE}1.10.0"),
        };
        assert_eq!(rig.update(), Some(update.clone()));
        let popup = rig.desktop.popup(1).await;
        assert_eq!(popup.summary, "Rust Connect 1.10.0 is available");

        // Neither the next look nor the next start tells of it again.
        checker.look(at(1)).await;
        let mut restarted = rig.checker(&site).await;
        rig.state.finding.set_update(None);
        restarted.show();
        assert_eq!(rig.update(), Some(update.clone()));
        restarted.look(at(2)).await;
        assert_eq!(rig.desktop.count(), 1);
        assert_eq!(site.asked().len(), 1);

        rig.desktop.press(1, "default").await;
        until(|| !rig.opened.0.lock().expect("lock").is_empty()).await;
        assert_eq!(*rig.opened.0.lock().expect("lock"), [update.url]);

        // The one after it is news.
        site.now_has("v1.11.0");
        restarted.look(at(24)).await;
        assert_eq!(rig.desktop.count(), 2);

        restarted.ours = Version([1, 11, 0]);
        restarted.look(at(25)).await;
        assert_eq!(rig.update(), None);
    }

    #[tokio::test]
    async fn the_request_says_nothing_of_this_computer() {
        let rig = Rig::new().await;
        let site = Site::with("v1.2.3");
        rig.checker(&site).await.look(at(0)).await;
        let asked = site.asked();
        let mut lines: Vec<_> = asked[0].lines().collect();
        assert_eq!(lines.remove(0), "HEAD /releases/latest HTTP/1.1");
        let mut lines: Vec<_> = lines.iter().map(|line| line.to_lowercase()).collect();
        lines.retain(|line| !line.starts_with("host: "));
        lines.sort();
        assert_eq!(lines, ["accept: */*", "user-agent: rust-connect"]);
    }

    #[tokio::test]
    async fn it_asks_once_a_day_whatever_the_answer() {
        let rig = Rig::new().await;
        for answer in [redirect("v1.2.3"), String::new()] {
            let site = Site::new(&answer);
            let mut checker = rig.checker(&site).await;
            checker.kept = Kept::default();
            for (hour, asked) in [(0, 1), (1, 1), (23, 1), (24, 2), (25, 2), (2, 3)] {
                checker.look(at(hour)).await;
                assert_eq!(site.asked().len(), asked, "hour {hour}");
            }
        }
    }

    #[tokio::test]
    async fn what_is_not_a_newer_version_is_not_told() {
        let rig = Rig::new().await;
        for answer in [
            redirect("v1.2.3"),
            redirect("v1.2.2"),
            redirect("v0.9.9"),
            redirect("v2.0.0-rc1"),
            redirect("v2.0.0/../../evil"),
            redirect("latest"),
            "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            redirect("v9.9.9").replace("302 Found", "200 OK"),
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "nonsense\r\n\r\n".into(),
            String::new(),
        ] {
            let site = Site::new(&answer);
            let mut checker = rig.checker(&site).await;
            checker.kept = Kept::default();
            checker.look(at(0)).await;
            assert_eq!(site.asked().len(), 1);
            assert_eq!(rig.update(), None, "{answer}");
        }
        assert!(rig.desktop.count() == 0);
    }

    #[tokio::test]
    async fn a_failed_check_keeps_what_the_last_one_found() {
        let rig = Rig::new().await;
        let site = Site::with("v1.3.0");
        let mut checker = rig.checker(&site).await;
        checker.look(at(0)).await;
        // Nobody listens there.
        checker.latest = "http://127.0.0.1:1/".into();
        checker.look(at(24)).await;
        assert_eq!(rig.update().expect("still there").version, "1.3.0");
        assert_eq!(checker.kept.asked, Some(at(24)));
    }

    #[tokio::test]
    async fn one_cut_off_while_it_asks_does_not_ask_again_that_day() {
        let rig = Rig::new().await;
        // Takes the request and never answers.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = silent.local_addr().expect("address").port();
        let mut checker = rig.checker(&Site::with("v1.3.0")).await;
        checker.latest = format!("http://127.0.0.1:{port}/");
        let accepted = tokio::task::spawn_blocking(move || silent.accept());
        tokio::select! {
            () = checker.look(at(0)) => panic!("there was no answer"),
            stream = accepted => drop(stream.expect("joined").expect("asked")),
        }
        let site = Site::with("v1.3.0");
        rig.checker(&site).await.look(at(1)).await;
        assert!(site.asked().is_empty());
    }

    #[tokio::test]
    async fn turned_off_it_asks_nothing_and_says_nothing() {
        let rig = Rig::new().await;
        let site = Site::with("v1.3.0");
        let mut checker = rig.checker(&site).await;
        assert!(computer(&rig.state).expect("computer").update_check);
        rig.turn(false).await;
        checker.look(at(0)).await;
        assert!(site.asked().is_empty());

        rig.turn(true).await;
        checker.look(at(0)).await;
        assert_eq!(site.asked().len(), 1);
        let shown = computer(&rig.state).expect("computer").update;
        assert_eq!(shown.expect("shown").version, "1.3.0");

        // Gone and back at once, not with the next look.
        let shown = || computer(&rig.state).expect("computer").update;
        rig.turn(false).await;
        assert_eq!(shown(), None);
        checker.look(at(1)).await;
        rig.turn(true).await;
        assert_eq!(shown().expect("back").version, "1.3.0");
        rig.turn(false).await;
        site.now_has("v1.4.0");
        checker.look(at(48)).await;
        assert_eq!(site.asked().len(), 1);
        assert_eq!(shown(), None);

        // Nor of one it knew of before it was turned off.
        checker.kept.told = None;
        checker.look(at(49)).await;
        assert_eq!(rig.desktop.count(), 1);
    }

    #[tokio::test]
    async fn a_popup_nobody_could_see_is_shown_later() {
        let rig = Rig::new().await;
        let site = Site::with("v1.3.0");
        let (state, _dir) = test_state();
        let ours = Version([1, 2, 3]);
        let mut checker =
            Checker::new(state.clone(), &site.address, ours, rig.opened.clone()).await;
        checker.look(at(0)).await;
        assert_eq!(checker.kept.told, None);
        rig.desktop
            .show(&state.popups, state.registry.clone())
            .await;
        checker.look(at(1)).await;
        assert_eq!(rig.desktop.count(), 1);
        assert_eq!(site.asked().len(), 1);
    }
}
