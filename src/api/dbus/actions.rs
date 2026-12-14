//! What is asked of a device
//!
//! Single Responsibility: kdeconnect-kde's clipboard, contacts, ping, find
//! my phone, share and SFTP plugins.

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use axum::extract::{Path, State};
use zbus::fdo;

use super::object::{differing, one, Asked, Member, Object, Properties, Said, Value};
use super::{answered, done, failed, texts, Of};
use crate::api::extractors::{ApiJson, OptionalApiJson};
use crate::api::handlers::{self, BrowseRequest};
use crate::api::types::{SendPingRequest, ShareTextRequest, ShareUrlRequest};
use crate::plugins::sftp::MountState;
use crate::plugins::share::{BatchOf, FileToSend};
use crate::utils::file_url;
use Member::{Method, Property, Signal};

pub(super) struct Clipboard(pub(super) Of);

#[async_trait]
impl Object for Clipboard {
    const NAME: &'static str = "org.kde.kdeconnect.device.clipboard";
    const MEMBERS: &'static [Member] = &[
        Property("isAutoShareDisabled", "b"),
        Method("sendClipboard", "", ""),
        Signal("autoShareDisabledChanged", "b"),
    ];

    async fn properties(&self) -> Properties {
        let settings = self.0.state.device_settings.get(&self.0.id);
        vec![("isAutoShareDisabled", Value::from(!settings.clipboard_send))]
    }

    async fn call(&self, _: &str, _: Asked) -> fdo::Result<Option<Value>> {
        let clipboard = &self.0.state.plugins.clipboard;
        let sent = clipboard.send_to(&self.0.id, None).await;
        sent.map(|()| None).map_err(failed)
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let told = [("isAutoShareDisabled", "autoShareDisabledChanged")];
        let told = differing(before, now, &told).into_iter();
        told.map(|(signal, value)| (signal, vec![value])).collect()
    }
}

/// It says `localCacheSynchronized` with [`super::plugin_news`].
pub(super) struct Contacts(pub(super) Of);

impl Contacts {
    pub(super) const SYNCHRONIZED: &'static str = "localCacheSynchronized";
}

#[async_trait]
impl Object for Contacts {
    const NAME: &'static str = "org.kde.kdeconnect.device.contacts";
    const MEMBERS: &'static [Member] = &[
        Method("synchronizeRemoteWithLocal", "", ""),
        Signal(Self::SYNCHRONIZED, "as"),
    ];

    async fn call(&self, _: &str, _: Asked) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        done(handlers::sync_contacts(state, device).await)
    }
}

pub(super) struct Ping(pub(super) Of);

#[async_trait]
impl Object for Ping {
    const NAME: &'static str = "org.kde.kdeconnect.device.ping";
    const MEMBERS: &'static [Member] = &[Method("sendPing", "", ""), Method("sendPing", "s", "")];

    async fn call(&self, _: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let (state, Path(device_id)) = self.0.at();
        let message = Some(asked.text(0));
        let ping = SendPingRequest { device_id, message };
        done(handlers::send_ping(state, ApiJson(ping)).await)
    }
}

pub(super) struct FindMyPhone(pub(super) Of);

#[async_trait]
impl Object for FindMyPhone {
    const NAME: &'static str = "org.kde.kdeconnect.device.findmyphone";
    const MEMBERS: &'static [Member] = &[Method("ring", "", "")];

    async fn call(&self, _: &str, _: Asked) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        done(handlers::find_my_phone(state, device).await)
    }
}

/// It says `shareReceived` of a link with [`super::plugin_news`].
pub(super) struct Share(pub(super) Of);

/// The files that came from the device: for [`Object::changed`].
const RECEIVED: &str = "received";

impl Share {
    pub(super) const CAME: &'static str = "shareReceived";

    /// Files go on their own, one after the other. What becomes of them is
    /// shown as it is for all files.
    async fn files(&self, paths: Vec<PathBuf>, open: bool) -> fdo::Result<()> {
        // Each is opened again when it is its turn: a process has only so
        // many files open.
        let mut bytes = 0;
        for path in &paths {
            let file = FileToSend::at(path, open).await;
            let (file, _) = file.map_err(|e| {
                fdo::Error::Failed(format!("{} cannot be sent: {e}", path.display()))
            })?;
            bytes += file.size;
        }
        let batch = BatchOf {
            name: format!("{:016x}", rand::random::<u64>()),
            files: u32::try_from(paths.len()).unwrap_or(u32::MAX),
            bytes,
        };
        let of = self.0.clone();
        tokio::spawn(async move {
            let is_batch = paths.len() > 1;
            for path in paths {
                let (mut file, content) = match FileToSend::at(&path, open).await {
                    Ok(file) => file,
                    Err(error) => {
                        tracing::warn!(
                            device_id = %of.id,
                            path = %path.display(),
                            %error,
                            event = "dbus_file_not_sent",
                            "A file that was to be sent is gone"
                        );
                        continue;
                    }
                };
                file.batch = is_batch.then(|| batch.clone());
                let sender = of.state.plugins.share.sender();
                let connections = &of.state.connection_manager;
                // It is said in a popup, and in the log.
                let _ = sender.send(connections, &of.id, file, content).await;
            }
        });
        Ok(())
    }

    async fn urls(&self, urls: Vec<String>, open: bool) -> fdo::Result<Option<Value>> {
        let mut paths = Vec::new();
        for url in urls {
            if let Some(path) = file_url::path(url.as_bytes()) {
                paths.push(path);
                continue;
            }
            let (state, device) = self.0.at();
            let link = ApiJson(ShareUrlRequest { url });
            done(handlers::send_url_to_device(state, device, link).await)?;
        }
        if !paths.is_empty() {
            self.files(paths, open).await?;
        }
        Ok(None)
    }
}

#[async_trait]
impl Object for Share {
    const NAME: &'static str = "org.kde.kdeconnect.device.share";
    const MEMBERS: &'static [Member] = &[
        Method("shareUrl", "s", ""),
        Method("shareUrls", "as", ""),
        Method("shareText", "s", ""),
        Method("openFile", "s", ""),
        Signal(Self::CAME, "s"),
    ];

    async fn properties(&self) -> Properties {
        let received = self.0.state.plugins.share.received_files().await;
        let ours = received.iter().filter(|file| file.device_id == self.0.id);
        vec![(RECEIVED, texts(ours.map(|file| file_url::of(&file.path))))]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        match method {
            "shareUrls" => {
                let urls = asked.value(0).and_then(super::object::copy);
                let urls = urls.and_then(|urls| Vec::<String>::try_from(urls).ok());
                self.urls(urls.unwrap_or_default(), false).await
            }
            "shareText" => {
                let (state, device) = self.0.at();
                let text = ApiJson(ShareTextRequest {
                    text: asked.text(0),
                });
                done(handlers::send_text_to_device(state, device, text).await)
            }
            method => self.urls(vec![asked.text(0)], method == "openFile").await,
        }
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let files = |of| {
            let files = one(of, RECEIVED).and_then(super::object::copy);
            let files = files.and_then(|files| Vec::<String>::try_from(files).ok());
            files.unwrap_or_default()
        };
        // One of the same name may come after the first was moved away.
        let mut before = files(before);
        let mut came = files(now);
        came.retain(|file| match before.iter().position(|was| was == file) {
            Some(at) => {
                before.swap_remove(at);
                false
            }
            None => true,
        });
        came.into_iter()
            .map(|file| (Self::CAME, vec![Value::from(file)]))
            .collect()
    }
}

pub(super) struct Sftp(pub(super) Of);

/// Whether the device's files are there: for [`Object::changed`].
const MOUNTED: &str = "mounted";

impl Sftp {
    async fn browse(&self, open: bool) -> fdo::Result<handlers::BrowseResponse> {
        let (state, device) = self.0.at();
        let wanted = BrowseRequest { open, folder: None };
        answered(handlers::browse_files(state, device, OptionalApiJson(wanted)).await)
    }
}

#[async_trait]
impl Object for Sftp {
    const NAME: &'static str = "org.kde.kdeconnect.device.sftp";
    const MEMBERS: &'static [Member] = &[
        Method("mount", "", ""),
        Method("unmount", "", ""),
        Method("mountAndWait", "", "b"),
        Method("isMounted", "", "b"),
        Method("getMountError", "", "s"),
        Method("startBrowsing", "", "b"),
        Method("mountPoint", "", "s"),
        Method("getDirectories", "", "a{sv}"),
        Signal("mounted", ""),
        Signal("unmounted", ""),
    ];

    async fn properties(&self) -> Properties {
        let status = self.0.state.plugins.sftp.get_mount_status(&self.0.id);
        let mounted = status.state == MountState::Mounted;
        vec![(MOUNTED, Value::from(mounted))]
    }

    async fn call(&self, method: &str, _: Asked) -> fdo::Result<Option<Value>> {
        let (State(state), Path(device)) = self.0.at();
        let sftp = &state.plugins.sftp;
        let status = || sftp.get_mount_status(&self.0.id);
        Ok(Some(match method {
            "mount" => {
                let again = Self(self.0.clone());
                tokio::spawn(async move { again.browse(false).await });
                return Ok(None);
            }
            "unmount" => {
                let state = State(state.clone());
                return done(handlers::unmount_sftp(state, Path(device)).await);
            }
            "mountAndWait" => Value::from(self.browse(false).await.is_ok()),
            "startBrowsing" => Value::from(self.browse(true).await.is_ok()),
            "isMounted" => Value::from(status().state == MountState::Mounted),
            "getMountError" => Value::from(match status().state {
                MountState::Failed(why) => why,
                _ => String::new(),
            }),
            "mountPoint" => Value::from(sftp.mount_point(&self.0.id).display().to_string()),
            "getDirectories" => {
                let folders = sftp.folders(&self.0.id).map(|(_, folders)| folders);
                let folders = folders.unwrap_or_default().into_iter();
                let named = |folder: crate::plugins::sftp::Folder| {
                    (
                        folder.path.display().to_string(),
                        Value::from(crate::l10n::text(&folder.name).to_string()),
                    )
                };
                Value::from(folders.map(named).collect::<HashMap<_, _>>())
            }
            _ => return Err(fdo::Error::UnknownMethod(method.into())),
        }))
    }

    fn changed(_: &Properties, now: &Properties) -> Vec<Said> {
        let mounted = one(now, MOUNTED) == Some(&Value::from(true));
        let signal = if mounted { "mounted" } else { "unmounted" };
        vec![(signal, Vec::new())]
    }
}
