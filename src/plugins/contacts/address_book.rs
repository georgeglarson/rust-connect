//! The address book of this computer
//!
//! Single Responsibility: the contacts that desktop programs share: those
//! of Evolution, GNOME Contacts and online accounts, from Evolution Data
//! Server, and vCard files in the folder that KDE's programs read.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zbus::wire::OwnedObjectPath;

use super::Contact;

/// How long what was read is good for.
const FRESH: Duration = Duration::from_secs(5 * 60);

/// One that waits for a server on the internet is not waited for.
const BOOK_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// It changed while somebody was at it.
    again: bool,
    /// The devices they were read for, which are told when they change.
    devices: HashSet<String>,
}

impl Computer {
    pub(super) fn set_book(&self, book: Arc<dyn AddressBook>) {
        *self.book.lock().unwrap_or_else(PoisonError::into_inner) = Some(book);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Read> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What was read last, perhaps nothing yet. When that was a while ago it
    /// is read again, and `changed` called for every device they were ever
    /// read for if it is not the same.
    pub(super) fn contacts(
        self: &Arc<Self>,
        device_id: &str,
        changed: impl Fn(&str) + Send + 'static,
    ) -> Vec<Contact> {
        let mut read = self.lock();
        if !read.devices.contains(device_id) {
            read.devices.insert(device_id.to_string());
        }
        let is_fresh = read.at.is_some_and(|at| at.elapsed() < FRESH);
        let book = self.book.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(book), false, false) = (book.clone(), is_fresh, read.now) {
            read.now = true;
            let computer = self.clone();
            tokio::spawn(async move {
                loop {
                    let vcards = book.vcards().await;
                    let (devices, is_done) = computer.keep(vcards);
                    devices.iter().for_each(|id| changed(id));
                    if is_done {
                        break;
                    }
                }
            });
        }
        read.contacts.clone()
    }

    /// Have the next one who asks read it again.
    pub(super) fn is_old(&self) {
        let mut read = self.lock();
        read.at = None;
        read.again = read.now;
    }

    /// Who is to be told that they are others than before, and whether that
    /// was all there is to read.
    fn keep(&self, mut vcards: Vec<String>) -> (Vec<String>, bool) {
        // Evolution's books come in any order. Two of the same are one.
        vcards.sort();
        vcards.dedup();
        let contacts: Vec<_> = vcards
            .into_iter()
            .map(|vcard| Contact::read(uid_of(&vcard), vcard))
            .filter(|contact| contact.name.is_some())
            .collect();
        let mut read = self.lock();
        read.now = std::mem::take(&mut read.again);
        read.at = Some(Instant::now());
        let is_done = !read.now;
        if read.contacts == contacts {
            return (Vec::new(), is_done);
        }
        read.contacts = contacts;
        (read.devices.iter().cloned().collect(), is_done)
    }
}

/// The same for as long as the card is, wherever it is in the list: its
/// picture is asked for by this.
fn uid_of(vcard: &str) -> String {
    let mut hasher = DefaultHasher::new();
    vcard.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// What the session has.
#[derive(Default)]
pub struct SessionAddressBook {
    /// What each book held when it could last be read.
    last: tokio::sync::Mutex<HashMap<String, Vec<String>>>,
}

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
        match of_evolution(&mut *self.last.lock().await).await {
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

/// In its query language, as Evolution's LDAP books know it word for word
/// (e-book-backend-ldap.c). The shorter `#t` is an error before 3.62 or so:
/// 3.56 refuses it.
const EVERY_CONTACT: &str = r#"(contains "x-evolution-any-field" "")"#;

/// The contacts in every address book that Evolution Data Server has
/// turned on. No server, no contacts. One that does not answer, perhaps
/// because it is on the internet, has what it had `last`.
async fn of_evolution(last: &mut HashMap<String, Vec<String>>) -> zbus::Result<Vec<String>> {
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
    let mut uids = Vec::new();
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
        if is_address_book(&data) {
            uids.push(uid);
        }
    }
    // At once: one that does not answer holds up the others only once.
    let reads = uids.iter().map(|uid| {
        let read = contacts_of(&bus, &books, uid);
        tokio::time::timeout(BOOK_TIMEOUT, read)
    });
    let reads = futures::future::join_all(reads).await;
    let mut vcards = Vec::new();
    for (uid, read) in uids.into_iter().zip(reads) {
        match read {
            Ok(Ok(more)) => {
                last.insert(uid.clone(), more);
            }
            failed => tracing::info!(
                book = uid,
                ?failed,
                event = "address_book_unreadable",
                "Could not read one of the desktop's address books"
            ),
        }
        vcards.extend(last.get(&uid).into_iter().flatten().cloned());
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
    book.call("GetContactList", &(EVERY_CONTACT,)).await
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
        assert!(computer.contacts("a", |_| ()).is_empty(), "no book yet");
        computer.set_book(Arc::new(Book(Mutex::new(reads))));

        let names = |contacts: Vec<Contact>| -> Vec<_> {
            contacts.into_iter().filter_map(|c| c.name).collect()
        };
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
            let before = computer.contacts("a", move |id| {
                let _ = tell.send(id.to_string());
            });
            computer.contacts("b", |_| panic!("somebody is at it"));
            // Only what is new is told, to both; then the sender is gone.
            let mut who = Vec::new();
            while let Some(device) = told.recv().await {
                who.push(device);
            }
            who.sort();
            computer.contacts("b", |_| panic!("it is fresh"));
            seen.push((names(before), who.concat()));
            computer.is_old();
        }
        let a = || vec!["A".to_string()];
        let seen: Vec<_> = seen.iter().map(|(n, who)| (n.clone(), &**who)).collect();
        assert_eq!(seen, [(vec![], "ab"), (a(), ""), (a(), "ab")]);
    }

    #[test]
    fn a_contact_is_the_same_one_wherever_it_is_in_the_list() {
        let computer = Computer::default();
        let other = CARD.replace("FN:A", "FN:B");
        let read = |cards: &[&str]| {
            computer.keep(cards.iter().map(ToString::to_string).collect());
            computer.lock().contacts.clone()
        };
        let before = read(&[&other, CARD, &other]);
        assert_eq!(before.len(), 2);
        assert_ne!(before[0].uid, before[1].uid);
        assert_eq!(read(&[CARD, &other]), before);
    }

    /// Reads what there is when it is told to.
    struct Slow(Mutex<Vec<String>>, tokio::sync::Semaphore);

    #[async_trait::async_trait]
    impl AddressBook for Slow {
        async fn vcards(&self) -> Vec<String> {
            let read = self.0.lock().unwrap().clone();
            self.1.acquire().await.unwrap().forget();
            read
        }
    }

    #[tokio::test]
    async fn a_change_while_it_is_read_is_read_too() {
        let cards = Mutex::new(vec![CARD.to_string()]);
        let book = Arc::new(Slow(cards, tokio::sync::Semaphore::new(0)));
        let computer = Arc::new(Computer::default());
        computer.set_book(book.clone());
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        computer.contacts("a", move |_| tell.send(()).unwrap());
        tokio::task::yield_now().await;
        *book.0.lock().unwrap() = vec![CARD.replace("FN:A", "FN:B")];
        computer.is_old();
        book.1.add_permits(2);
        while told.recv().await.is_some() {}
        let now = computer.contacts("a", |_| ());
        assert_eq!(now[0].name.as_deref(), Some("B"));
        assert_eq!(book.1.available_permits(), 0);
    }
}
