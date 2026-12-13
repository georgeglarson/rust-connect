//! The address book of this computer
//!
//! Single Responsibility: the contacts that desktop programs share: those
//! of Evolution, GNOME Contacts and online accounts, from Evolution Data
//! Server, and vCard files in the folder that KDE's programs read.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zbus::wire::OwnedObjectPath;

use super::Contact;

/// How long what was read is good for.
const FRESH: Duration = Duration::from_secs(5 * 60);

/// One that waits for a server on the internet is not waited for.
const BOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// The vCards of the address book.
#[async_trait::async_trait]
pub trait AddressBook: Send + Sync {
    async fn vcards(&self) -> Vec<String>;
}

/// The last contacts read, and who reads them.
#[derive(Default)]
pub(super) struct Computer {
    book: Mutex<Option<Arc<dyn AddressBook>>>,
    read: Mutex<Read>,
}

#[derive(Default)]
struct Read {
    contacts: Vec<Contact>,
    at: Option<Instant>,
    /// Somebody is at it.
    now: bool,
}

impl Computer {
    pub(super) fn set_book(&self, book: Arc<dyn AddressBook>) {
        *self.book.lock().unwrap_or_else(PoisonError::into_inner) = Some(book);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Read> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What was read last, perhaps nothing yet. When that was a while ago it
    /// is read again, and `changed` called if it is not the same.
    pub(super) fn contacts(
        self: &Arc<Self>,
        changed: impl FnOnce() + Send + 'static,
    ) -> Vec<Contact> {
        let mut read = self.lock();
        let is_fresh = read.at.is_some_and(|at| at.elapsed() < FRESH);
        let book = self.book.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(book), false, false) = (book.clone(), is_fresh, read.now) {
            read.now = true;
            let computer = self.clone();
            tokio::spawn(async move {
                let vcards = book.vcards().await;
                if computer.keep(&vcards) {
                    changed();
                }
            });
        }
        read.contacts.clone()
    }

    /// Have the next one who asks read it again.
    pub(super) fn is_old(&self) {
        self.lock().at = None;
    }

    /// Whether they are others than before.
    fn keep(&self, vcards: &[String]) -> bool {
        let contacts: Vec<_> = vcards
            .iter()
            .enumerate()
            .map(|(i, vcard)| Contact::read(i.to_string(), vcard.clone()))
            .filter(|contact| contact.name.is_some())
            .collect();
        let mut read = self.lock();
        read.now = false;
        read.at = Some(Instant::now());
        let is_other = read.contacts != contacts;
        read.contacts = contacts;
        is_other
    }
}

/// What the session has.
pub struct SessionAddressBook;

#[async_trait::async_trait]
impl AddressBook for SessionAddressBook {
    async fn vcards(&self) -> Vec<String> {
        let folder = std::env::var_os("XDG_DATA_HOME")
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(Path::new(&std::env::var_os("HOME")?).join(".local/share")));
        let mut vcards = match folder {
            Some(folder) => {
                let read = move || vcards_in(&folder.join("kpeoplevcard"));
                tokio::task::spawn_blocking(read).await.unwrap_or_default()
            }
            None => Vec::new(),
        };
        match of_evolution().await {
            Ok(more) => vcards.extend(more),
            Err(e) => tracing::info!(
                error = %e,
                event = "address_book_unavailable",
                "Could not read the desktop's address book"
            ),
        }
        vcards
    }
}

/// The `.vcf` files in a folder and in those below it. KDE Connect keeps
/// what it got from a phone there too, which is not this computer's own.
fn vcards_in(folder: &Path) -> Vec<String> {
    let files_in = |folder: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(folder).into_iter().flatten();
        let mut paths: Vec<_> = entries.filter_map(|e| Some(e.ok()?.path())).collect();
        paths.sort();
        paths
    };
    let mut found = Vec::new();
    for path in files_in(folder) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if !path.is_dir() {
            found.push(path);
        } else if !name.starts_with("kdeconnect-") {
            found.extend(files_in(&path));
        }
    }
    found.retain(|path| path.extension().is_some_and(|ending| ending == "vcf"));
    let contents = found.iter().filter_map(|path| std::fs::read(path).ok());
    contents
        .flat_map(|content| split(&String::from_utf8_lossy(&content)))
        .collect()
}

/// A file can hold several.
fn split(content: &str) -> Vec<String> {
    let mut cards = Vec::new();
    let mut card = String::new();
    for line in content.lines() {
        if line.trim().eq_ignore_ascii_case("BEGIN:VCARD") {
            card.clear();
        }
        card.push_str(line);
        card.push_str("\r\n");
        if line.trim().eq_ignore_ascii_case("END:VCARD") {
            cards.push(std::mem::take(&mut card));
        }
    }
    cards
}

const SERVER: &str = "org.gnome.evolution.dataserver";

/// The contacts in every address book that Evolution Data Server has
/// turned on. No server, no contacts.
async fn of_evolution() -> zbus::Result<Vec<String>> {
    // Its own: a book is closed when the connection that opened it is.
    let bus = zbus::Connection::session().await?;
    let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
    let names: Vec<String> = dbus
        .list_activatable_names()
        .await?
        .iter()
        .map(ToString::to_string)
        .collect();
    let (Some(sources), Some(books)) = (
        newest(&names, &format!("{SERVER}.Sources")),
        newest(&names, &format!("{SERVER}.AddressBook")),
    ) else {
        return Ok(Vec::new());
    };
    let path = "/org/gnome/evolution/dataserver/SourceManager";
    let sources = zbus::fdo::ObjectManagerProxy::new(&bus, sources, path).await?;
    let mut vcards = Vec::new();
    for source in sources.get_managed_objects().await?.into_values() {
        let source_interface = format!("{SERVER}.Source");
        let Some((_, source)) = source
            .into_iter()
            .find(|(interface, _)| interface.as_str() == source_interface)
        else {
            continue;
        };
        let text = |key: &str| {
            source
                .get(key)
                .and_then(|v| v.downcast_ref::<String>().ok())
        };
        let (Some(uid), Some(data)) = (text("UID"), text("Data")) else {
            continue;
        };
        if !is_address_book(&data) {
            continue;
        }
        match tokio::time::timeout(BOOK_TIMEOUT, contacts_of(&bus, &books, &uid)).await {
            Ok(Ok(more)) => vcards.extend(more),
            failed => tracing::info!(
                book = uid,
                ?failed,
                event = "address_book_unreadable",
                "Could not read one of the desktop's address books"
            ),
        }
    }
    Ok(vcards)
}

/// The names end in the version of the interface.
fn newest(names: &[String], start: &str) -> Option<String> {
    let versions = names.iter().filter_map(|name| {
        let version: u32 = name.strip_prefix(start)?.parse().ok()?;
        Some((version, name))
    });
    Some(versions.max()?.1.clone())
}

/// From a source's key file: an address book that is turned on, and not
/// only a template for one.
fn is_address_book(data: &str) -> bool {
    let mut group = "";
    let (mut is_one, mut has_backend, mut is_on) = (false, false, true);
    for line in data.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name;
            is_one |= name == "Address Book";
        } else if let Some((key, value)) = line.split_once('=') {
            match (group, key.trim()) {
                ("Data Source", "Enabled") => is_on = value.trim() != "false",
                ("Address Book", "BackendName") => has_backend = !value.trim().is_empty(),
                _ => {}
            }
        }
    }
    is_one && has_backend && is_on
}

async fn contacts_of(bus: &zbus::Connection, books: &str, uid: &str) -> zbus::Result<Vec<String>> {
    let factory = zbus::Proxy::new(
        bus,
        books,
        "/org/gnome/evolution/dataserver/AddressBookFactory",
        format!("{SERVER}.AddressBookFactory"),
    )
    .await?;
    let (path, name): (String, String) = factory.call("OpenAddressBook", &(uid,)).await?;
    let path = OwnedObjectPath::try_from(path)?;
    let interface = format!("{SERVER}.AddressBook");
    let book = zbus::Proxy::new(bus, name, path, interface).await?;
    book.call_method("Open", &()).await?;
    // All of them, in its query language.
    book.call("GetContactList", &("#t",)).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::vcard;
    use super::*;

    const CARD: &str = "BEGIN:VCARD\r\nFN:A\r\nEND:VCARD\r\n";

    #[test]
    fn only_address_books_that_are_turned_on_are_read() {
        let source = |on: &str, rest: &str| format!("\n[Data Source]\nEnabled={on}\n{rest}");
        let book = "\n[Address Book]\nBackendName=local\n";
        assert!(is_address_book(&source("true", book)));
        assert!(!is_address_book(&source("false", book)));
        assert!(!is_address_book(&source(
            "true",
            "[Address Book]\nBackendName=\n"
        )));
        assert!(!is_address_book(&source(
            "true",
            "[Calendar]\nBackendName=local\n"
        )));
    }

    #[test]
    fn the_newest_interface_is_used() {
        let names = ["x.Book9", "x.Book10", "x.Bookish", "y.Book11"].map(String::from);
        assert_eq!(newest(&names, "x.Book").as_deref(), Some("x.Book10"));
        assert_eq!(newest(&names, "z.Book"), None);
    }

    #[test]
    fn files_with_one_or_several_are_read_but_not_kde_connects() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, content: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        let two = format!("{CARD}{}", CARD.replace("FN:A", "FN:B"));
        write("a.vcf", &two);
        write("more/c.vcf", "begin:vcard\nFN:C\nend:vcard");
        write("more/note.txt", CARD);
        write("kdeconnect-1/d.vcf", CARD);
        let found = vcards_in(dir.path());
        let names: Vec<_> = found.iter().map(|c| vcard::fields(c).0.unwrap()).collect();
        assert_eq!(names, ["A", "B", "C"]);
        assert!(vcards_in(&dir.path().join("none")).is_empty());
    }

    struct Book(Mutex<Vec<Vec<String>>>);

    #[async_trait::async_trait]
    impl AddressBook for Book {
        async fn vcards(&self) -> Vec<String> {
            self.0.lock().unwrap().remove(0)
        }
    }

    #[tokio::test]
    async fn it_is_read_when_somebody_asks_and_it_has_been_a_while() {
        let named = |name: &str| {
            vec![
                CARD.replace("FN:A", &format!("FN:{name}")),
                "no card".to_string(),
            ]
        };
        let reads = vec![named("A"), named("A"), named("B")];
        let computer = Arc::new(Computer::default());
        assert!(computer.contacts(|| ()).is_empty(), "no book yet");
        computer.set_book(Arc::new(Book(Mutex::new(reads))));

        let names = |contacts: Vec<Contact>| -> Vec<_> {
            contacts.into_iter().filter_map(|c| c.name).collect()
        };
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (tell, told) = tokio::sync::oneshot::channel();
            let before = computer.contacts(move || {
                let _ = tell.send(());
            });
            computer.contacts(|| panic!("somebody is at it"));
            // Only what is new is told; an error is the sender gone.
            let is_new = told.await.is_ok();
            computer.contacts(|| panic!("it is fresh"));
            seen.push((names(before), is_new));
            computer.is_old();
        }
        let a = || vec!["A".to_string()];
        assert_eq!(seen, [(vec![], true), (a(), false), (a(), true)]);
    }
}
