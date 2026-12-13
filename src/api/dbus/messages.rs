//! Messages on a device
//!
//! Single Responsibility: kdeconnect-kde's `sms` plugin and the
//! conversations it keeps, which are an interface of the device itself.

use std::path::{Path as FilePath, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use tokio::sync::broadcast::error::RecvError;
use zbus::fdo;
use zbus::wire::{Structure, Variant};

use super::object::{copy, number, one, Asked, Member, Object, Properties, Said, Value};
use super::{done, failed, Of};
use crate::api::extractors::ApiJson;
use crate::api::handlers;
use crate::api::types::SendSmsRequest;
use crate::plugins::events::PluginEvent;
use crate::plugins::sms::attachments::part_id;
use crate::plugins::sms::sending::{SmsFile, MAX_FILES_BYTES};
use crate::plugins::sms::SmsMessage;
use crate::utils::file_url;
use Member::{Method, Signal};

/// For a phone that does not answer at all.
const ANSWERS_WITHIN: Duration = Duration::from_secs(30);

/// With fewer than these left, older ones are asked for before somebody
/// wants them (requestconversationworker.h).
const FEW_LEFT: usize = 25;

/// A message as KDE's programs read it (conversationmessage.h): event, text,
/// addresses, date, type, read, thread, id, SIM and what came with it.
fn message(message: &SmsMessage) -> Value {
    let addresses = message.addresses.iter();
    let addresses: Vec<(String,)> = addresses
        .filter_map(|address| Some((address.address.clone()?,)))
        .collect();
    let parts = message.attachments.iter().flatten();
    let parts: Vec<(i64, String, String, String)> = parts
        .map(|part| {
            let text = |what: &str| part[what].as_str().unwrap_or_default().to_string();
            (
                part_id(part).unwrap_or(-1),
                text("mime_type"),
                text("encoded_thumbnail"),
                text("unique_identifier"),
            )
        })
        .collect();
    Value::from(Structure::from((
        message.event.unwrap_or(0),
        message.body.clone().unwrap_or_default(),
        addresses,
        message.date.unwrap_or(0),
        message.message_type.unwrap_or(0),
        message.read.unwrap_or(0),
        message.thread_id.unwrap_or(0),
        // As Qt has it, whatever the phone counts to.
        message.uid.unwrap_or(0) as i32,
        i64::from(message.subscription_id.unwrap_or(-1)),
        parts,
    )))
}

/// The thread, and what names the message in it.
fn named(message: &Value) -> Option<(i64, [Option<i64>; 2])> {
    let Variant::Structure(message) = message else {
        return None;
    };
    let at = |at: usize| message.fields().get(at).and_then(number);
    Some((at(6)?, [at(3), at(7)]))
}

/// As `v`, whatever is in it.
fn boxed(value: Value) -> Value {
    Variant::Variant(Box::new(value))
}

/// The text of an address, with or without the structure KDE's programs put
/// it in.
fn address(value: &Value) -> Option<String> {
    match value {
        Variant::Variant(inner) => address(inner),
        Variant::Structure(one) => one.fields().first().and_then(address),
        Variant::Str(text) => Some(text.to_string()),
        _ => None,
    }
}

/// All texts in the list that `asked` has at `at`.
fn all(asked: &Asked, at: usize) -> Vec<String> {
    match asked.value(at) {
        Some(Variant::Array(all)) => all.iter().filter_map(address).collect(),
        _ => Vec::new(),
    }
}

/// The file at a path or `file://` URL, to go with a message.
async fn file(of: &str) -> std::io::Result<SmsFile> {
    let path = file_url::path(of.as_bytes()).unwrap_or_else(|| PathBuf::from(of));
    let metadata = tokio::fs::metadata(&path).await?;
    let too_large = metadata.len() > MAX_FILES_BYTES as u64;
    if too_large || !metadata.is_file() {
        return Err(std::io::Error::other("it is too large, or no file"));
    }
    let content = tokio::fs::read(&path).await?;
    let name = path.file_name().unwrap_or_default();
    let kind = mime_guess::from_path(FilePath::new(name)).first_or_octet_stream();
    Ok(SmsFile {
        file_name: name.to_string_lossy().into_owned(),
        mime_type: kind.to_string(),
        base64_encoded_file: base64::engine::general_purpose::STANDARD.encode(content),
    })
}

/// What both interfaces do.
#[derive(Clone)]
struct Messages(Of);

impl Messages {
    async fn send(
        &self,
        to: Result<i64, Vec<String>>,
        text: String,
        files: Vec<String>,
        sim: Option<i64>,
    ) -> fdo::Result<Option<Value>> {
        let mut attachments = Vec::new();
        for of in files {
            let read = file(&of).await;
            attachments
                .push(read.map_err(|e| fdo::Error::Failed(format!("{of} cannot be sent: {e}")))?);
        }
        let sim = sim.and_then(|sim| i32::try_from(sim).ok());
        let message = ApiJson(SendSmsRequest {
            phone_number: None,
            thread_id: to.as_ref().ok().copied(),
            addresses: to.err(),
            message_body: text,
            attachments,
            sub_id: sim.filter(|sim| *sim >= 0),
        });
        let (state, device) = self.0.at();
        done(handlers::send_sms(state, device, message).await)
    }

    fn known(&self, thread: i64) -> Vec<SmsMessage> {
        self.0.state.plugins.sms.get_thread(&self.0.id, thread)
    }

    async fn ask_for(&self, thread: i64, until: Option<i64>) -> fdo::Result<Option<Value>> {
        let sms = &self.0.state.plugins.sms;
        let packet = sms.request_thread(&self.0.id, thread, until);
        self.0.sends("sms", &packet).await
    }

    /// Messages of `thread` from before those that are known, or its newest.
    /// They are there once this is over, if the phone has any.
    async fn fetch(&self, thread: i64) {
        let mut news = self.0.state.plugin_events.subscribe();
        let oldest = self.known(thread).first().and_then(|message| message.date);
        if self.ask_for(thread, oldest).await.is_err() {
            return;
        }
        let answered = async {
            loop {
                match news.recv().await {
                    // One that had none waits for its own: another may
                    // have changed.
                    Ok(PluginEvent::SmsThreadsUpdate { device_id })
                        if device_id == *self.0.id
                            && (oldest.is_some() || !self.known(thread).is_empty()) =>
                    {
                        return
                    }
                    Err(RecvError::Closed) => return,
                    _ => {}
                }
            }
        };
        let _ = tokio::time::timeout(ANSWERS_WITHIN, answered).await;
    }

    /// Say the messages of `thread` from the `start`th newest to the `end`th,
    /// the newest first.
    async fn tell(&self, thread: i64, start: usize, end: usize) {
        let tell = |from: usize| {
            let known = self.known(thread);
            let wanted = known.iter().rev().skip(from).take(end - from);
            let mut at = from;
            for one in wanted {
                let says = vec![boxed(message(one))];
                self.0.shared.say(
                    &self.0.id,
                    Conversations::NAME,
                    ("conversationUpdated", says),
                );
                at += 1;
            }
            (at, known.len())
        };
        let (at, mut known) = tell(start);
        if at < end {
            self.fetch(thread).await;
            (_, known) = tell(at);
        } else if known.saturating_sub(at) < FEW_LEFT {
            let oldest = self.known(thread).first().and_then(|message| message.date);
            let _ = self.ask_for(thread, oldest).await;
        }
        self.0.shared.say(
            &self.0.id,
            Conversations::NAME,
            ("conversationLoaded", loaded(thread, known as u64)),
        );
    }

    /// Fetch what came with a message, and say where it is.
    fn fetch_file(&self, part: i64, name: String) {
        let this = self.clone();
        tokio::spawn(async move {
            let sms = &this.0.state.plugins.sms;
            match sms.attachment(&this.0.id, part).await {
                Ok(file) => {
                    let says = [file.path.display().to_string(), name];
                    let says = says.map(Value::from).into();
                    let said = ("attachmentReceived", says);
                    this.0.shared.say(&this.0.id, Conversations::NAME, said);
                }
                Err(error) => tracing::info!(
                    device_id = %this.0.id,
                    %error,
                    event = "dbus_attachment_not_fetched",
                    "A file of a message did not come"
                ),
            }
        });
    }

    async fn ask_for_all(&self) -> fdo::Result<Option<Value>> {
        let (state, device) = self.0.at();
        done(handlers::request_sms_threads(state, device).await)
    }
}

fn loaded(thread: i64, messages: u64) -> Vec<Value> {
    vec![Value::from(thread), Value::from(messages)]
}

pub(super) struct Sms(Messages);

impl Sms {
    pub(super) fn new(of: Of) -> Self {
        Self(Messages(of))
    }
}

#[async_trait]
impl Object for Sms {
    const NAME: &'static str = "org.kde.kdeconnect.device.sms";
    const MEMBERS: &'static [Member] = &[
        Method("sendSms", "avsavx", ""),
        Method("sendSms", "avsav", ""),
        Method("requestAllConversations", "", ""),
        Method("requestConversation", "xxx", ""),
        Method("requestConversation", "xx", ""),
        Method("requestConversation", "x", ""),
        Method("requestAttachment", "xs", ""),
        Method("getAttachment", "xs", ""),
        Method("launchApp", "", ""),
    ];

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let messages = &self.0;
        match method {
            "sendSms" => {
                let (to, files) = (all(&asked, 0), all(&asked, 2));
                let sim = asked.number(3);
                messages.send(Err(to), asked.text(1), files, sim).await
            }
            "requestAllConversations" => messages.ask_for_all().await,
            "requestConversation" => {
                let until = asked.number(1).filter(|until| *until >= 0);
                let thread = asked.number(0).unwrap_or_default();
                messages.ask_for(thread, until).await
            }
            "launchApp" => {
                let Of { state, id, .. } = &messages.0;
                let place = format!("messages={id}");
                let opened = crate::services::tray::open_page(state, &place).await;
                opened.map(|()| None).map_err(failed)
            }
            _ => {
                messages.fetch_file(asked.number(0).unwrap_or_default(), asked.text(1));
                Ok(None)
            }
        }
    }
}

pub(super) struct Conversations(Messages);

impl Conversations {
    pub(super) fn new(of: Of) -> Self {
        Self(Messages(of))
    }
}

/// The newest message of each conversation, and how many each has: for
/// [`Object::changed`].
const NEWEST: &str = "newest";
const COUNTS: &str = "counts";

#[async_trait]
impl Object for Conversations {
    const NAME: &'static str = "org.kde.kdeconnect.device.conversations";
    const MEMBERS: &'static [Member] = &[
        Method("activeConversations", "", "av"),
        Method("requestConversation", "xii", ""),
        Method("replyToConversation", "xsav", ""),
        Method("sendWithoutConversation", "avsav", ""),
        Method("requestAllConversationThreads", "", ""),
        Method("requestAttachmentFile", "xs", ""),
        Signal("conversationCreated", "v"),
        Signal("conversationRemoved", "x"),
        Signal("conversationUpdated", "v"),
        Signal("conversationLoaded", "xt"),
        Signal("attachmentReceived", "ss"),
    ];

    async fn properties(&self) -> Properties {
        let Of { state, id, .. } = &self.0 .0;
        let newest = state.plugins.sms.newest(id);
        let counts: Vec<u64> = newest.iter().map(|(_, count)| *count as u64).collect();
        let newest: Vec<Value> = newest.iter().map(|(newest, _)| message(newest)).collect();
        vec![(NEWEST, Value::from(newest)), (COUNTS, Value::from(counts))]
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let messages = &self.0;
        let thread = asked.number(0).unwrap_or_default();
        match method {
            "activeConversations" => {
                let now = self.properties().await;
                Ok(one(&now, NEWEST).and_then(copy))
            }
            "requestConversation" => {
                let at = |at| asked.number(at).and_then(|n| usize::try_from(n).ok());
                let (Some(start), Some(end)) = (at(1), at(2)) else {
                    return Err(fdo::Error::InvalidArgs("From 0 on".into()));
                };
                if end < start {
                    return Err(fdo::Error::InvalidArgs("It ends before it starts".into()));
                }
                let messages = messages.clone();
                tokio::spawn(async move { messages.tell(thread, start, end).await });
                Ok(None)
            }
            "replyToConversation" => {
                let (text, files) = (asked.text(1), all(&asked, 2));
                if !messages.known(thread).is_empty() {
                    return messages.send(Ok(thread), text, files, None).await;
                }
                let messages = messages.clone();
                tokio::spawn(async move {
                    messages.fetch(thread).await;
                    if let Err(error) = messages.send(Ok(thread), text, files, None).await {
                        tracing::warn!(
                            device_id = %messages.0.id,
                            %error,
                            event = "dbus_reply_not_sent",
                            "A reply to a conversation that was not here was not sent"
                        );
                    }
                });
                Ok(None)
            }
            "sendWithoutConversation" => {
                let (to, files) = (all(&asked, 0), all(&asked, 2));
                messages.send(Err(to), asked.text(1), files, None).await
            }
            "requestAllConversationThreads" => messages.ask_for_all().await,
            _ => {
                messages.fetch_file(thread, asked.text(1));
                Ok(None)
            }
        }
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let conversations = |of: &Properties| -> Vec<(i64, [Option<i64>; 2], i64, Value)> {
            let (Some(Variant::Array(newest)), Some(Variant::Array(counts))) =
                (one(of, NEWEST), one(of, COUNTS))
            else {
                return Vec::new();
            };
            let counts = counts.iter().filter_map(number);
            let all = newest.iter().zip(counts).filter_map(|(newest, count)| {
                let newest = match newest {
                    Variant::Variant(inner) => copy(inner)?,
                    other => copy(other)?,
                };
                let (thread, name) = named(&newest)?;
                Some((thread, name, count, newest))
            });
            all.collect()
        };
        let (before, now) = (conversations(before), conversations(now));
        let mut said = Vec::new();
        for (thread, ..) in &before {
            if !now.iter().any(|(known, ..)| known == thread) {
                said.push(("conversationRemoved", vec![Value::from(*thread)]));
            }
        }
        for (thread, name, count, newest) in now {
            let was = before.iter().find(|(known, ..)| *known == thread);
            match was {
                None => said.push(("conversationCreated", vec![boxed(newest)])),
                Some((_, known, ..)) if *known != name => {
                    said.push(("conversationUpdated", vec![boxed(newest)]));
                }
                Some(_) => {}
            }
            if was.is_none_or(|(_, _, known, _)| *known != count) {
                let count = u64::try_from(count).unwrap_or_default();
                said.push(("conversationLoaded", loaded(thread, count)));
            }
        }
        said
    }
}
