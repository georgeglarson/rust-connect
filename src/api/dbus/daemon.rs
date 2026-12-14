//! This computer, at `/modules/kdeconnect`
//!
//! Single Responsibility: kdeconnect-kde's `Daemon` (core/daemon.h).

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::State;
use zbus::fdo;

use super::device::{known_as, listed, number, reachable};
use super::object::{differing, one, Asked, Member, Object, Properties, Said, Value};
use super::{answered, done, texts};
use crate::api::extractors::ApiJson;
use crate::api::handlers;
use crate::app::AppState;
use crate::plugins::desktop_popup::{Popup, Stays};
use crate::services::finding::{self, Computer, ComputerChange};
use Member::{Method, Property, Setting, Signal};

pub(super) struct Daemon(pub(super) Arc<AppState>);

/// The devices and whether each is reachable: for [`Object::changed`].
const DEVICES: &str = "devices";
const ANNOUNCED: &str = "announcedName";
const WAYS: &str = "linkProviders";

/// What kdeconnect-kde calls the ways to connect, and their ids there.
const BLUETOOTH: (&str, &str) = ("Bluetooth (beta)", "bluetooth");
const LAN: (&str, &str) = ("LAN", "lan");

#[async_trait]
impl Object for Daemon {
    const NAME: &'static str = "org.kde.kdeconnect.daemon";
    const MEMBERS: &'static [Member] = &[
        Property("pairingRequests", "as"),
        Setting("customDevices", "as"),
        Method("selfId", "", "s"),
        Method("forceOnNetworkChange", "", ""),
        Method("announcedName", "", "s"),
        Method("setAnnouncedName", "s", ""),
        Method("devices", "bb", "as"),
        Method("devices", "b", "as"),
        Method("devices", "", "as"),
        Method("deviceNames", "bb", "a{ss}"),
        Method("deviceNames", "b", "a{ss}"),
        Method("deviceNames", "", "a{ss}"),
        Method("deviceIdByName", "s", "s"),
        Method("linkProviders", "", "as"),
        Method("setLinkProviderState", "sb", ""),
        Method("sendSimpleNotification", "ssss", ""),
        Signal("deviceAdded", "s"),
        Signal("deviceRemoved", "s"),
        Signal("deviceVisibilityChanged", "sb"),
        Signal("deviceListChanged", ""),
        Signal("announcedNameChanged", "s"),
        Signal("pairingRequestsChanged", ""),
        Signal("linkProvidersChanged", "as"),
        Signal("customDevicesChanged", "as"),
    ];

    async fn properties(&self) -> Properties {
        let state = &self.0;
        let mut asking = state.pairing_handler.incoming_requests().await;
        asking.sort();
        let mut reached = Vec::new();
        for device in listed(state).await {
            let there = if reachable(&device) { "+" } else { "-" };
            let pairing = number(state.pairing_handler.pair_state(&device.id).await);
            reached.push(format!("{there}{pairing}{}", known_as(&device.id)));
        }
        let us = finding::computer(state).map(|us| (ways(&us), us.name, us.addresses));
        let (ways, name, addresses) =
            us.unwrap_or_else(|_| (texts([""; 0]), String::new(), Vec::new()));
        vec![
            (
                "pairingRequests",
                texts(asking.iter().map(|id| known_as(id))),
            ),
            ("customDevices", texts(addresses)),
            (DEVICES, texts(reached)),
            (ANNOUNCED, Value::from(name)),
            (WAYS, ways),
        ]
    }

    async fn set(&self, _: &str, value: Value) -> fdo::Result<()> {
        let addresses = Some(Vec::<String>::try_from(value)?);
        self.change(ComputerChange {
            addresses,
            ..ComputerChange::default()
        })
        .await
        .map(drop)
    }

    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>> {
        let state = &self.0;
        let us = || finding::computer(state).map_err(|e| fdo::Error::Failed(e.to_string()));
        let devices = || async {
            let mut devices = listed(state).await;
            if asked.flag(0) {
                devices.retain(reachable);
            }
            if asked.flag(1) {
                let mut paired = Vec::new();
                for device in devices {
                    if state.pairing_handler.is_paired(&device.id).await {
                        paired.push(device);
                    }
                }
                return paired;
            }
            devices
        };
        Ok(Some(match method {
            "selfId" => Value::from(us()?.id),
            "announcedName" => Value::from(us()?.name),
            "setAnnouncedName" => {
                return self
                    .change(ComputerChange {
                        name: Some(asked.text(0)),
                        ..ComputerChange::default()
                    })
                    .await;
            }
            "forceOnNetworkChange" => return done(handlers::search(State(state.clone())).await),
            "devices" => texts(devices().await.into_iter().map(|d| known_as(&d.id))),
            "deviceNames" => {
                let names = devices().await.into_iter();
                let names: HashMap<_, _> = names.map(|d| (known_as(&d.id), d.name)).collect();
                Value::from(names)
            }
            "deviceIdByName" => {
                let name = asked.text(0);
                let mut devices = listed(state).await.into_iter();
                let device = devices.find(|device| device.name == name);
                Value::from(device.map(|d| known_as(&d.id)).unwrap_or_default())
            }
            WAYS => ways(&us()?),
            "setLinkProviderState" => {
                let (asked_for, on) = (asked.text(0), Some(asked.flag(1)));
                let is = |(name, id): (&str, &str)| {
                    asked_for.eq_ignore_ascii_case(name) || asked_for.eq_ignore_ascii_case(id)
                };
                let mut change = ComputerChange::default();
                if is(LAN) {
                    change.lan = on;
                } else if is(BLUETOOTH) {
                    change.bluetooth = on;
                } else {
                    let why = format!("There is no way to connect called {asked_for}");
                    return Err(fdo::Error::InvalidArgs(why));
                }
                return self.change(change).await;
            }
            "sendSimpleNotification" => {
                let popup = Popup {
                    summary: asked.text(1),
                    body: asked.text(2),
                    stays: Stays::AsUsual,
                    ..Popup::default()
                };
                state.popups.post("", popup).await;
                return Ok(None);
            }
            _ => return Err(fdo::Error::UnknownMethod(method.into())),
        }))
    }

    fn changed(before: &Properties, now: &Properties) -> Vec<Said> {
        let mut said = Vec::new();
        let then = reached(before);
        let now_there = reached(now);
        for (id, ..) in &then {
            if !now_there.iter().any(|(known, ..)| known == id) {
                said.push(("deviceRemoved", vec![Value::from(id.clone())]));
            }
        }
        for (id, there, pairing) in &now_there {
            let id = || Value::from(id.clone());
            match then
                .iter()
                .find(|(known, ..)| Value::from(known.clone()) == id())
            {
                None => said.push(("deviceAdded", vec![id()])),
                // Of its pairing too, as KDE Connect does.
                Some((_, was, paired)) if (was, paired) != (there, pairing) => {
                    said.push(("deviceVisibilityChanged", vec![id(), Value::from(*there)]))
                }
                Some(_) => {}
            }
        }
        if !said.is_empty() {
            said.push(("deviceListChanged", Vec::new()));
        }
        if one(before, "pairingRequests") != one(now, "pairingRequests") {
            said.push(("pairingRequestsChanged", Vec::new()));
        }
        let told = [
            (ANNOUNCED, "announcedNameChanged"),
            ("customDevices", "customDevicesChanged"),
            (WAYS, "linkProvidersChanged"),
        ];
        let told = differing(before, now, &told).into_iter();
        said.extend(told.map(|(signal, value)| (signal, vec![value])));
        said
    }
}

impl Daemon {
    async fn change(&self, change: ComputerChange) -> fdo::Result<Option<Value>> {
        let changed = handlers::change_computer(State(self.0.clone()), ApiJson(change)).await;
        answered(changed).map(|_| None)
    }
}

/// The ways devices connect, as kdeconnect-kde lists them: by name.
fn ways(us: &Computer) -> Value {
    texts(
        [(BLUETOOTH, us.bluetooth), (LAN, us.lan)].map(|((name, id), on)| {
            let state = if on { "enabled" } else { "disabled" };
            format!("{name}|{id}|{state}")
        }),
    )
}

/// The devices, whether each is reachable, and the state of its pairing.
fn reached(properties: &Properties) -> Vec<(String, bool, String)> {
    let devices = one(properties, DEVICES).and_then(super::object::copy);
    let devices = devices.and_then(|devices| Vec::<String>::try_from(devices).ok());
    let devices = devices.unwrap_or_default().into_iter();
    let split = devices.filter_map(|device| {
        let (there, of) = device.split_at_checked(1)?;
        let (pairing, id) = of.split_at_checked(1)?;
        Some((id.to_string(), there == "+", pairing.to_string()))
    });
    split.collect()
}
