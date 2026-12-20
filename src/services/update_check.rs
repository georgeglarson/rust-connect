//! Whether there is a newer version of this program
//!
//! Single Responsibility: ask GitHub which version is the latest, once an
//! hour unless the user turned that off, and whenever the user asks. It is
//! the only thing the daemon asks the internet by itself. Nothing is
//! downloaded.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::app::AppState;
use crate::plugins::desktop_popup::{Popup, Stays};
use crate::plugins::share::{UrlOpener, XdgOpenUrlOpener};

/// GitHub answers with a redirect to the page of the latest release, which
/// has the version in its address. Drafts and test releases are not among
/// them.
const LATEST: &str = "https://github.com/georgeglarson/rust-connect/releases/latest";
/// What stands before the version in such an address.
const TAG: &str = "/releases/tag/v";

/// After the daemon has started: by then there usually is a network, and a
/// desktop that shows popups.
const FIRST: Duration = Duration::from_secs(60);
const AN_HOUR: Duration = Duration::from_secs(60 * 60);
/// A network that swallows everything gives no answer at all. Shorter than
/// the 30 seconds the web page and the command line wait for the daemon, also
/// when one check has to wait for another to end.
const NO_ANSWER: Duration = Duration::from_secs(10);

/// Shown to the user.
const NOT_REACHED: &str = "GitHub did not say what the latest version is. Try again later.";

/// The buttons of the popup: a click on it, and the one it shows.
const CLICKED: &str = "default";
const OPEN: &str = "open";

/// A newer version, as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Update {
    pub version: String,
    /// The page of the latest release, also when that is a newer one by now.
    pub url: String,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Checked {
    /// The version that runs here.
    pub version: String,
    /// The newer one there is. None: this is the latest.
    pub update: Option<Update>,
    pub checked_at: Timestamp,
}

type Answer = std::result::Result<Checked, String>;

/// One who waits for a check.
pub(crate) type Asking = oneshot::Sender<Answer>;

/// Ask GitHub now, also when the hourly check is turned off.
/// Otherwise the error is a text for the user.
pub async fn check_now(state: &AppState) -> std::result::Result<Checked, &'static str> {
    let (asking, answer) = oneshot::channel();
    let nobody = "nothing here checks for updates";
    if let Some(checker) = state.finding.checker.get() {
        // What is not taken is dropped, and that is an answer too.
        let _ = checker.send(asking).await;
    } else {
        drop(asking);
    }
    let found = answer.await.unwrap_or_else(|_| Err(nobody.into()));
    found.map_err(|error| {
        debug!(
            error,
            event = "update_check_failed",
            "Could not check for updates"
        );
        NOT_REACHED
    })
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

/// What is remembered, so that a restart does not tell again.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// When GitHub last answered.
    answered: Option<Timestamp>,
    latest: Option<String>,
    /// The version the user was told of.
    told: Option<String>,
}

impl Kept {
    async fn read(path: &Path) -> Self {
        let bytes = tokio::fs::read(path).await.unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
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
    let (checker, asked) = mpsc::channel(8);
    let _ = state.finding.checker.set(checker);
    let state = state.clone();
    tokio::spawn(async move {
        let opener = Arc::new(XdgOpenUrlOpener);
        let mut checker = Checker::new(state, LATEST, ours, opener).await;
        checker.keep_looking(asked).await;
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

    async fn keep_looking(&mut self, mut asked: mpsc::Receiver<Asking>) {
        let shutdown = self.state.shutdown.clone();
        let mut wanted = self.state.finding.update_check();
        self.show();
        let mut next = tokio::time::Instant::now() + FIRST;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                Some(asking) = asked.recv() => {
                    // One check for all who wait, also for who asks meanwhile.
                    let mut waiting = vec![asking];
                    let found = {
                        let check = self.check_for_the_user();
                        tokio::pin!(check);
                        loop {
                            tokio::select! {
                                () = shutdown.cancelled() => return,
                                found = &mut check => break found,
                                Some(asking) = asked.recv() => waiting.push(asking),
                            }
                        }
                    };
                    for asking in waiting {
                        let _ = asking.send(found.clone());
                    }
                    continue;
                }
                // Turned on, it asks at once.
                Ok(()) = wanted.changed() => {}
                () = tokio::time::sleep_until(next) => {}
            }
            next = tokio::time::Instant::now() + AN_HOUR;
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.look() => {}
            }
        }
    }

    fn is_wanted(&self) -> bool {
        *self.state.finding.update_check().borrow()
    }

    /// Ask, and keep the answer. One that did not come changes nothing.
    async fn check(&mut self) -> Answer {
        let latest = ask(self.latest.clone()).await?;
        debug!(%latest, event = "update_checked", "Asked GitHub for the latest version");
        let checked_at = Timestamp::now();
        self.kept.answered = Some(checked_at);
        self.kept.latest = Some(latest.to_string());
        self.save().await;
        Ok(Checked {
            version: self.ours.to_string(),
            update: self.show(),
            checked_at,
        })
    }

    /// Who asked sees the answer, and needs no popup of it as well.
    async fn check_for_the_user(&mut self) -> Answer {
        let found = self.check().await?;
        if let Some(update) = &found.update {
            self.kept.told = Some(update.version.clone());
            self.save().await;
        }
        Ok(found)
    }

    /// Ask if that is wanted, and tell of what is new.
    async fn look(&mut self) {
        if !self.is_wanted() {
            return;
        }
        if let Err(error) = self.check().await {
            debug!(
                error,
                event = "update_check_failed",
                "Could not check for updates; the next try is in an hour"
            );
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
                url: LATEST.into(),
            });
        let finding = &self.state.finding;
        finding.set_update(update.clone(), self.kept.answered);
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
            warn!(error = %e, event = "update_check_not_saved", "Could not keep what the latest version is");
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
            self.state.finding.update().0
        }

        async fn turn(&self, on: bool) {
            let wanted = ComputerChange {
                update_check: Some(on),
                ..ComputerChange::default()
            };
            change(&self.state, wanted).await.expect("changed");
        }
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
        checker.look().await;

        let update = Update {
            version: "1.10.0".into(),
            // Never the address that was sent, nor that of this one version:
            // there may be a newer one by the time somebody opens it.
            url: LATEST.into(),
        };
        assert_eq!(rig.update(), Some(update.clone()));
        let popup = rig.desktop.popup(1).await;
        assert_eq!(popup.summary, "Rust Connect 1.10.0 is available");

        // Neither the next look nor the next start tells of it again.
        checker.look().await;
        let mut restarted = rig.checker(&site).await;
        rig.state.finding.set_update(None, None);
        restarted.show();
        assert_eq!(rig.update(), Some(update.clone()));
        restarted.look().await;
        assert_eq!(rig.desktop.count(), 1);

        rig.desktop.press(1, "default").await;
        until(|| !rig.opened.0.lock().expect("lock").is_empty()).await;
        assert_eq!(*rig.opened.0.lock().expect("lock"), [update.url]);

        // The one after it is news.
        site.now_has("v1.11.0");
        restarted.look().await;
        assert_eq!(rig.desktop.count(), 2);

        restarted.ours = Version([1, 11, 0]);
        restarted.look().await;
        assert_eq!(rig.update(), None);
    }

    #[tokio::test]
    async fn the_request_says_nothing_of_this_computer() {
        let rig = Rig::new().await;
        let site = Site::with("v1.2.3");
        rig.checker(&site).await.look().await;
        let asked = site.asked();
        let mut lines: Vec<_> = asked[0].lines().collect();
        assert_eq!(lines.remove(0), "HEAD /releases/latest HTTP/1.1");
        let mut lines: Vec<_> = lines.iter().map(|line| line.to_lowercase()).collect();
        lines.retain(|line| !line.starts_with("host: "));
        lines.sort();
        assert_eq!(lines, ["accept: */*", "user-agent: rust-connect"]);
    }

    /// Under a clock that stands still: once the site was asked so often.
    async fn asked(site: &Site, times: usize) {
        while site.asked().len() < times {
            tokio::task::yield_now().await;
        }
        assert_eq!(site.asked().len(), times);
    }

    impl Rig {
        fn serve(&self, mut checker: Checker) {
            let (to, asked) = mpsc::channel(8);
            self.state.finding.checker.set(to).expect("the first");
            tokio::spawn(async move { checker.keep_looking(asked).await });
        }
    }

    #[tokio::test]
    async fn it_asks_every_hour_whatever_the_answer() {
        for answer in [redirect("v1.2.3"), String::new()] {
            let rig = Rig::new().await;
            let site = Site::new(&answer);
            rig.serve(rig.checker(&site).await);
            tokio::task::yield_now().await;
            tokio::time::pause();
            tokio::time::advance(FIRST - Duration::from_secs(1)).await;
            asked(&site, 0).await;
            tokio::time::advance(Duration::from_secs(2)).await;
            for times in 1..4 {
                asked(&site, times).await;
                tokio::time::sleep(AN_HOUR - Duration::from_secs(5)).await;
                asked(&site, times).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            tokio::time::resume();
            rig.state.shutdown.cancel();
        }
    }

    #[tokio::test]
    async fn who_asks_is_answered_at_once_even_with_the_check_turned_off() {
        let rig = Rig::new().await;
        assert!(check_now(&rig.state).await.is_err(), "nobody to ask");
        let site = Site::with("v1.2.3");
        rig.turn(false).await;
        rig.serve(rig.checker(&site).await);
        let latest = check_now(&rig.state).await.expect("answered");
        assert_eq!((latest.version.as_str(), latest.update), ("1.2.3", None));

        // Each time anew: a fix may come out a moment after a release.
        for version in ["1.3.0", "1.3.1"] {
            site.now_has(&format!("v{version}"));
            let found = check_now(&rig.state).await.expect("answered");
            assert_eq!(found.update.expect("newer").version, version);
        }
        assert_eq!(site.asked().len(), 3);
        let now = computer(&rig.state).expect("computer");
        assert_eq!((now.update, now.update_checked), (None, None), "off");

        // One check for all, also for who asks while GitHub is still asked.
        let (answer, checker) = (site.answer.clone(), &rig.state.finding.checker);
        let checker = checker.get().expect("a checker");
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (holds, held) = oneshot::channel();
        std::thread::spawn(move || {
            let _silent = answer.lock().expect("lock");
            let _ = holds.send(());
            let _ = wait.recv();
        });
        held.await.expect("held");
        let (first, (second, ())) = tokio::join!(check_now(&rig.state), async {
            until(|| site.asked().len() == 4).await;
            tokio::join!(check_now(&rig.state), async {
                until(|| checker.capacity() == checker.max_capacity()).await;
                go.send(()).expect("waits");
            })
        });
        assert!(first.is_ok());
        assert_eq!(first, second);
        assert_eq!(site.asked().len(), 4);

        // Nothing is made up when there is no answer, and nothing forgotten.
        *site.answer.lock().expect("lock") = String::new();
        assert_eq!(check_now(&rig.state).await, Err(NOT_REACHED));
        rig.turn(true).await;
        let now = computer(&rig.state).expect("computer");
        assert_eq!(now.update.expect("known").version, "1.3.1");
        assert!(now.update_checked.is_some());
        // Who asked has seen it.
        until(|| site.asked().len() == 6).await;
        assert!(check_now(&rig.state).await.is_err());
        assert_eq!(rig.desktop.count(), 0);
        rig.state.shutdown.cancel();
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
            checker.look().await;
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
        checker.look().await;
        // Nobody listens there.
        checker.latest = "http://127.0.0.1:1/".into();
        let answered = checker.kept.answered;
        assert!(answered.is_some());
        checker.look().await;
        assert_eq!(rig.update().expect("still there").version, "1.3.0");
        assert_eq!(checker.kept.answered, answered);
    }

    #[tokio::test]
    async fn turned_off_it_asks_nothing_and_says_nothing() {
        let rig = Rig::new().await;
        let site = Site::with("v1.3.0");
        let mut checker = rig.checker(&site).await;
        assert!(computer(&rig.state).expect("computer").update_check);
        rig.turn(false).await;
        checker.look().await;
        assert!(site.asked().is_empty());

        rig.turn(true).await;
        checker.look().await;
        assert_eq!(site.asked().len(), 1);
        let shown = computer(&rig.state).expect("computer").update;
        assert_eq!(shown.expect("shown").version, "1.3.0");

        // Gone and back at once, not with the next look.
        let shown = || computer(&rig.state).expect("computer").update;
        rig.turn(false).await;
        assert_eq!(shown(), None);
        checker.look().await;
        rig.turn(true).await;
        assert_eq!(shown().expect("back").version, "1.3.0");
        rig.turn(false).await;
        site.now_has("v1.4.0");
        checker.look().await;
        assert_eq!(site.asked().len(), 1);
        assert_eq!(shown(), None);

        // Nor of one it knew of before it was turned off.
        checker.kept.told = None;
        checker.look().await;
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
        checker.look().await;
        assert_eq!(checker.kept.told, None);
        rig.desktop
            .show(&state.popups, state.registry.clone())
            .await;
        checker.look().await;
        assert_eq!(rig.desktop.count(), 1);
    }
}
