//! The tray icon's menu
//!
//! Single Responsibility: what is in it for the devices there are.

use std::collections::HashMap;

use zbus::wire::{OwnedVariant, Structure, Variant};

use crate::device::types::DeviceId;
use crate::protocol::pairing::Asked;

/// What choosing something in the menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services) enum Action {
    OpenPage,
    StopRinging,
    Browse(DeviceId),
    SendFiles(DeviceId),
    SendClipboard(DeviceId),
    Messages(DeviceId),
    /// Its mouse and keyboard, from here.
    Control(DeviceId),
    Ring(DeviceId),
    Run(DeviceId, String),
    EditCommands(DeviceId),
    Accept(DeviceId, Asked),
    Reject(DeviceId, Asked),
    Quit,
}

/// A device as the menu shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::services) struct Entry {
    pub(in crate::services) id: DeviceId,
    pub(in crate::services) name: String,
    /// It wants to pair. Nothing else is offered then.
    pub(in crate::services) asked: Option<Asked>,
    pub(in crate::services) about: Vec<String>,
    pub(in crate::services) browse: bool,
    pub(in crate::services) share: bool,
    pub(in crate::services) clipboard: bool,
    pub(in crate::services) messages: bool,
    pub(in crate::services) control: bool,
    pub(in crate::services) ring: bool,
    /// Key and name.
    pub(in crate::services) commands: Vec<(String, String)>,
    pub(in crate::services) edit_commands: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Item {
    Line,
    Text(String),
    Does(String, &'static str, Action),
    Menu(String, Vec<Item>),
}

pub(super) fn items(devices: &[Entry], ringing: bool) -> Vec<Item> {
    let does = |label: &str, icon, action| Item::Does(label.to_string(), icon, action);
    let mut items = Vec::new();
    if ringing {
        items.push(does(
            tr!("Stop ringing"),
            "audio-volume-muted",
            Action::StopRinging,
        ));
        items.push(Item::Line);
    }
    let (asking, there): (Vec<_>, Vec<_>) = devices.iter().partition(|d| d.asked.is_some());
    for device in asking {
        if let Some(asked) = &device.asked {
            items.push(request(device, asked));
        }
    }
    match there.as_slice() {
        [] => items.push(Item::Text(tr!("No device is connected").to_string())),
        // One is not worth a menu of its own.
        [device] => {
            items.push(Item::Text(device.name.clone()));
            items.extend(for_device(device));
        }
        several => items.extend(
            several
                .iter()
                .map(|device| Item::Menu(device.name.clone(), for_device(device))),
        ),
    }
    items.push(Item::Line);
    items.push(does(
        tr!("Open Rust Connect"),
        "rust-connect",
        Action::OpenPage,
    ));
    items.push(does(tr!("Quit"), "application-exit", Action::Quit));
    items
}

fn request(device: &Entry, asked: &Asked) -> Item {
    let key = match &asked.key {
        Some(key) => tr!("Accept only if it shows the same key: {key}", key),
        None => tr!("The device gave no key to compare.").to_string(),
    };
    let (id, asked) = (device.id.clone(), asked.clone());
    let accept = Action::Accept(id.clone(), asked.clone());
    Item::Menu(
        tr!("{name} wants to pair", name = device.name),
        vec![
            Item::Text(key),
            Item::Does(tr!("Accept").to_string(), "dialog-ok", accept),
            Item::Does(
                tr!("Reject").to_string(),
                "dialog-cancel",
                Action::Reject(id, asked),
            ),
        ],
    )
}

fn for_device(device: &Entry) -> Vec<Item> {
    let mut items: Vec<Item> = device.about.iter().cloned().map(Item::Text).collect();
    let id = || device.id.clone();
    let mut offer = |offered: bool, label: &str, icon, action| {
        if offered {
            items.push(Item::Does(label.to_string(), icon, action));
        }
    };
    let folder = "document-open-folder";
    offer(
        device.browse,
        tr!("Browse its files"),
        folder,
        Action::Browse(id()),
    );
    offer(
        device.share,
        tr!("Send files…"),
        "document-send",
        Action::SendFiles(id()),
    );
    let clipboard = Action::SendClipboard(id());
    offer(
        device.clipboard,
        tr!("Send the clipboard"),
        "edit-paste",
        clipboard,
    );
    offer(
        device.messages,
        tr!("Messages"),
        "mail-message-new",
        Action::Messages(id()),
    );
    let control = Action::Control(id());
    offer(device.control, tr!("Control it"), "input-mouse", control);
    offer(
        device.ring,
        tr!("Ring it"),
        "audio-volume-high",
        Action::Ring(id()),
    );
    let runs = device.commands.iter().map(|(key, name)| {
        let action = Action::Run(device.id.clone(), key.clone());
        Item::Does(name.clone(), "system-run", action)
    });
    let mut commands: Vec<Item> = runs.collect();
    if device.edit_commands {
        let edit = Action::EditCommands(device.id.clone());
        commands.push(Item::Does(
            tr!("Change them on it").to_string(),
            "document-edit",
            edit,
        ));
    }
    if !commands.is_empty() {
        items.push(Item::Menu(tr!("Run a command").to_string(), commands));
    }
    items
}

/// A number per item, as the desktop knows them. An action keeps its own for
/// good: a click meant for the menu as it was must not do something else.
#[derive(Default)]
pub(super) struct Numbers {
    actions: Vec<Action>,
}

/// Numbers from here on are of items that do nothing: so many for each kind.
/// Plasma keeps what it was first told a number is, and a menu that was a
/// line before would never open.
const IDLE: i32 = 1_000_000;

impl Numbers {
    fn of(&mut self, action: &Action) -> i32 {
        let known = self.actions.iter().position(|known| known == action);
        let at = known.unwrap_or_else(|| {
            self.actions.push(action.clone());
            self.actions.len() - 1
        });
        i32::try_from(at + 1).unwrap_or(IDLE)
    }

    pub(super) fn action(&self, number: i32) -> Option<&Action> {
        let at = usize::try_from(number).ok()?.checked_sub(1)?;
        self.actions.get(at)
    }
}

/// The numbers given so far to what does nothing.
struct Idle {
    line: i32,
    text: i32,
    menu: i32,
}

impl Default for Idle {
    fn default() -> Self {
        Self {
            line: IDLE,
            text: 2 * IDLE,
            menu: 3 * IDLE,
        }
    }
}

fn next(of_this_kind: &mut i32) -> i32 {
    *of_this_kind += 1;
    *of_this_kind
}

type Properties = HashMap<String, OwnedVariant>;

/// An item with what the desktop is told of it, the first being the menu
/// itself.
#[derive(Debug, Clone, Default)]
pub(super) struct Node {
    pub(super) number: i32,
    pub(super) properties: Properties,
    pub(super) children: Vec<Node>,
}

impl Node {
    pub(super) fn root(items: &[Item], numbers: &mut Numbers) -> Self {
        let mut idle = Idle::default();
        Self {
            number: 0,
            properties: properties([("children-display", "submenu".into())]),
            children: Self::all(items, numbers, &mut idle),
        }
    }

    fn all(items: &[Item], numbers: &mut Numbers, idle: &mut Idle) -> Vec<Self> {
        let mut nodes = Vec::with_capacity(items.len());
        for item in items {
            nodes.push(match item {
                Item::Line => Self {
                    number: next(&mut idle.line),
                    properties: properties([("type", "separator".into())]),
                    children: Vec::new(),
                },
                Item::Text(text) => Self {
                    number: next(&mut idle.text),
                    properties: properties([
                        ("label", label(text).into()),
                        ("enabled", false.into()),
                    ]),
                    children: Vec::new(),
                },
                Item::Does(text, icon, action) => Self {
                    number: numbers.of(action),
                    properties: properties([
                        ("label", label(text).into()),
                        ("icon-name", (*icon).into()),
                    ]),
                    children: Vec::new(),
                },
                Item::Menu(text, items) => Self {
                    number: next(&mut idle.menu),
                    properties: properties([
                        ("label", label(text).into()),
                        ("children-display", "submenu".into()),
                    ]),
                    children: Self::all(items, numbers, idle),
                },
            });
        }
        nodes
    }

    pub(super) fn find(&self, number: i32) -> Option<&Self> {
        if self.number == number {
            return Some(self);
        }
        self.children.iter().find_map(|child| child.find(number))
    }

    /// This one and all below it.
    pub(super) fn family(&self) -> Vec<&Self> {
        let below = self.children.iter().flat_map(Self::family);
        std::iter::once(self).chain(below).collect()
    }

    /// Those asked for, or all where none is named.
    pub(super) fn properties(&self, names: &[String]) -> Properties {
        let wanted = |name: &String| names.is_empty() || names.contains(name);
        let all = self.properties.iter().filter(|(name, _)| wanted(name));
        all.map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// `(ia{sv}av)`, the children as deep as asked for; -1 is all.
    pub(super) fn layout(
        &self,
        depth: i32,
        names: &[String],
    ) -> (i32, Properties, Vec<OwnedVariant>) {
        let children = self.children.iter().filter(|_| depth != 0).map(|child| {
            let layout = child.layout(depth.saturating_sub(1).max(-1), names);
            Variant::from(Structure::from(layout)).try_into()
        });
        let children = children.filter_map(zbus::wire::Result::ok).collect();
        (self.number, self.properties(names), children)
    }
}

fn properties<const N: usize>(all: [(&str, Variant<'_>); N]) -> Properties {
    let all = all.into_iter();
    all.filter_map(|(name, value)| Some((name.to_string(), value.try_into().ok()?)))
        .collect()
}

/// An underscore would mark the next letter as a shortcut. Names come from
/// the devices.
fn label(text: &str) -> String {
    const LONGEST: usize = 80;
    let shown = text.chars().filter(|c| !c.is_control()).take(LONGEST);
    shown.collect::<String>().replace('_', "__")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone() -> Entry {
        Entry {
            id: "phone".to_string(),
            name: "My_phone".to_string(),
            about: vec!["Battery: 80%".to_string()],
            browse: true,
            ring: true,
            commands: vec![("k".to_string(), "Lights\noff".to_string())],
            ..Entry::default()
        }
    }

    fn labels(items: &[Item]) -> Vec<String> {
        let label = |item: &Item| match item {
            Item::Line => "-".to_string(),
            Item::Text(text) => format!("({text})"),
            Item::Does(text, ..) => text.clone(),
            Item::Menu(text, items) => format!("{text} {:?}", labels(items)),
        };
        items.iter().map(label).collect()
    }

    #[test]
    fn it_offers_what_each_device_can_do() {
        let end = ["-", "Open Rust Connect", "Quit"];
        let of = |devices: &[Entry], ringing| labels(&items(devices, ringing));
        assert_eq!(
            of(&[], false),
            [&["(No device is connected)"], &end[..]].concat()
        );
        let one = [
            "(My_phone)",
            "(Battery: 80%)",
            "Browse its files",
            "Ring it",
            "Run a command [\"Lights\\noff\"]",
        ];
        assert_eq!(of(&[phone()], false), [&one[..], &end].concat());
        let with_sound = [&["Stop ringing", "-"], &one[..], &end].concat();
        assert_eq!(of(&[phone()], true), with_sound);
        let tablet = Entry {
            id: "tablet".to_string(),
            name: "Tablet".to_string(),
            share: true,
            clipboard: true,
            messages: true,
            control: true,
            edit_commands: true,
            ..Entry::default()
        };
        let two = of(&[phone(), tablet], false);
        assert!(
            two[0].starts_with("My_phone [\"(Battery: 80%)\", "),
            "{two:?}"
        );
        let all = "Tablet [\"Send files…\", \"Send the clipboard\", \"Messages\", \"Control it\", \"Run a command [\\\"Change them on it\\\"]\"]";
        assert_eq!(two[1], all);
    }

    #[test]
    fn a_number_stays_with_what_it_does() {
        let mut numbers = Numbers::default();
        let before = Node::root(&items(&[phone()], false), &mut numbers);
        let quit = before.children.last().map(|node| node.number);
        let quit = quit.expect("the last");
        let after = Node::root(&items(&[], true), &mut numbers);
        assert_eq!(after.children.last().map(|node| node.number), Some(quit));
        assert_eq!(numbers.action(quit), Some(&Action::Quit));
        let ring = Action::Ring("phone".to_string());
        assert_eq!(numbers.actions.iter().filter(|a| **a == ring).count(), 1);
        for none in [0, -1, 999, IDLE + 1] {
            assert_eq!(numbers.action(none), None);
        }
        // Each number is of one item only.
        let mut all = Vec::new();
        let mut left = vec![&before];
        while let Some(node) = left.pop() {
            all.push(node.number);
            left.extend(&node.children);
        }
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    /// Plasma 6.8 makes a number a line, a menu or neither the first time it
    /// hears of it, and never looks again.
    #[test]
    fn a_number_stays_the_same_kind_of_item() {
        let quiet = Entry {
            name: "Tablet".to_string(),
            ..Entry::default()
        };
        let mut numbers = Numbers::default();
        let mut kinds = HashMap::new();
        for (devices, ringing) in [
            (vec![], false),
            (vec![phone()], false),
            (vec![phone(), quiet.clone()], true),
            (vec![quiet, phone()], false),
            (vec![phone()], true),
        ] {
            let menu = Node::root(&items(&devices, ringing), &mut numbers);
            for node in menu.family() {
                let is = |name: &str| node.properties.contains_key(name);
                let kind = (is("type"), is("children-display"), is("enabled"));
                let before = *kinds.entry(node.number).or_insert(kind);
                assert_eq!(before, kind, "number {}", node.number);
            }
        }
    }

    #[test]
    fn a_name_is_shown_as_it_is() {
        assert_eq!(label("My_phone\n"), "My__phone");
        assert_eq!(label(&"x".repeat(200)).len(), 80);
    }

    #[test]
    fn the_layout_goes_as_deep_as_asked_for() {
        let node = Node::root(&items(&[phone()], false), &mut Numbers::default());
        assert!(node.layout(0, &[]).2.is_empty());
        let depth = |depth| format!("{:?}", node.layout(depth, &[]));
        assert!(!depth(1).contains("Lights"));
        assert!(depth(2).contains("Lightsoff") && depth(-1).contains("Lightsoff"));
        assert_eq!(node.layout(-1, &["label".to_string()]).1.len(), 0);
    }
}
