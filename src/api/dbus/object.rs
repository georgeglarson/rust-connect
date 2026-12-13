//! An object on the bus, described by a table
//!
//! Single Responsibility: dispatch what is asked of an [`Object`].
//!
//! `#[zbus::interface]` writes this for a type, but not for methods that go
//! by one name with different arguments, as Qt has each of those that has a
//! default.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;

use async_trait::async_trait;
use zbus::fdo;
use zbus::message::{Flags, Header, Message};
use zbus::names::{InterfaceName, MemberName};
use zbus::object_server::{DispatchResult, Interface, SignalEmitter};
use zbus::wire::{OwnedVariant, Structure, Variant};
use zbus::{BoxDBusError, Connection, ObjectServer};

/// What an object has, with the D-Bus types of it.
pub(super) enum Member {
    /// With what it takes and what it gives. One that takes less is listed
    /// again.
    Method(&'static str, &'static str, &'static str),
    Property(&'static str, &'static str),
    /// One that can be set.
    Setting(&'static str, &'static str),
    Signal(&'static str, &'static str),
}

/// Anything that can be said over D-Bus.
pub(super) type Value = Variant<'static>;
pub(super) type Properties = Vec<(&'static str, Value)>;
/// A signal and what it says.
pub(super) type Said = (&'static str, Vec<Value>);

#[async_trait]
pub(super) trait Object: Send + Sync + 'static {
    const NAME: &'static str;
    const MEMBERS: &'static [Member];

    /// All the properties that [`Self::MEMBERS`] lists, as they are now. What
    /// is not listed is for [`Self::changed`] only.
    async fn properties(&self) -> Properties {
        Properties::new()
    }

    async fn set(&self, _property: &str, _value: Value) -> fdo::Result<()> {
        Err(fdo::Error::PropertyReadOnly("It cannot be set".into()))
    }

    /// `method` is listed, and `asked` is what the list says it takes.
    async fn call(&self, method: &str, asked: Asked) -> fdo::Result<Option<Value>>;

    /// What to say when `before` has become `now`. They differ.
    fn changed(_before: &Properties, _now: &Properties) -> Vec<Said> {
        Vec::new()
    }
}

/// What a method is called with. What was left out is what Qt takes for it:
/// nothing.
pub(super) struct Asked(Vec<Value>);

impl Asked {
    pub(super) fn text(&self, at: usize) -> String {
        match self.0.get(at) {
            Some(Variant::Str(text)) => text.to_string(),
            _ => String::new(),
        }
    }

    pub(super) fn flag(&self, at: usize) -> bool {
        matches!(self.0.get(at), Some(Variant::Bool(true)))
    }

    pub(super) fn number(&self, at: usize) -> Option<i64> {
        self.0.get(at).and_then(number)
    }

    pub(super) fn value(&self, at: usize) -> Option<&Value> {
        self.0.get(at)
    }
}

/// Whatever kind of number it is.
pub(super) fn number(value: &Variant<'_>) -> Option<i64> {
    match value {
        Variant::U8(n) => Some((*n).into()),
        Variant::I16(n) => Some((*n).into()),
        Variant::U16(n) => Some((*n).into()),
        Variant::I32(n) => Some((*n).into()),
        Variant::U32(n) => Some((*n).into()),
        Variant::I64(n) => Some(*n),
        Variant::U64(n) => i64::try_from(*n).ok(),
        Variant::F64(n) => Some(*n as i64),
        Variant::Variant(inner) => number(inner),
        _ => None,
    }
}

/// The value of `name`, which is among `properties`.
pub(super) fn one<'a>(properties: &'a Properties, name: &str) -> Option<&'a Value> {
    let mut properties = properties.iter();
    properties.find(|(known, _)| *known == name).map(|(_, v)| v)
}

/// Those of `names` that differ, each with the signal that says so and the
/// new value.
pub(super) fn differing(
    before: &Properties,
    now: &Properties,
    names: &[(&str, &'static str)],
) -> Vec<(&'static str, Value)> {
    let differs = |(property, signal): &(&str, &'static str)| {
        let new = one(now, property)?;
        (one(before, property) != Some(new)).then(|| Some((*signal, copy(new)?)))?
    };
    names.iter().filter_map(differs).collect()
}

/// `None` only for a file descriptor that cannot be duplicated.
pub(super) fn copy(value: &Variant<'_>) -> Option<Value> {
    Some(value.try_to_owned().ok()?.into())
}

/// `values` as the body of a message, or `None` for an empty one.
fn body(values: Vec<Value>) -> Option<Structure<'static>> {
    let start = Structure::builder();
    let all = values.into_iter().fold(start, |all, v| all.append_field(v));
    all.build().ok()
}

pub(super) async fn say(
    bus: &Connection,
    path: &str,
    interface: &'static str,
    (signal, values): Said,
) -> zbus::Result<()> {
    let all = None::<zbus::names::BusName<'_>>;
    match body(values) {
        Some(body) => bus.emit_signal(all, path, interface, signal, &body).await,
        None => bus.emit_signal(all, path, interface, signal, &()).await,
    }
}

/// An [`Object`] of whatever kind.
#[async_trait]
pub(super) trait AnyObject: Send + Sync {
    fn interface(&self) -> &'static str;
    async fn serve(&self, bus: &Connection, path: &str) -> zbus::Result<()>;
    async fn now(&self) -> Properties;
    /// Of the properties that it lists.
    #[cfg(test)]
    fn types(&self) -> HashMap<&'static str, &'static str>;
    fn says(&self, before: &Properties, now: &Properties) -> Vec<Said>;
}

#[async_trait]
impl<T: Object> AnyObject for Arc<T> {
    fn interface(&self) -> &'static str {
        T::NAME
    }

    async fn serve(&self, bus: &Connection, path: &str) -> zbus::Result<()> {
        let served = Served(Self::clone(self));
        bus.object_server().at(path, served).await.map(drop)
    }

    async fn now(&self) -> Properties {
        self.properties().await
    }

    #[cfg(test)]
    fn types(&self) -> HashMap<&'static str, &'static str> {
        super::tests::signatures(T::MEMBERS)
    }

    fn says(&self, before: &Properties, now: &Properties) -> Vec<Said> {
        T::changed(before, now)
    }
}

/// An [`Object`] as zbus serves it.
struct Served<T>(Arc<T>);

impl<T: Object> Served<T> {
    fn takes(method: &str) -> impl Iterator<Item = &'static str> + '_ {
        T::MEMBERS.iter().filter_map(move |member| match member {
            Member::Method(name, takes, _) if *name == method => Some(*takes),
            _ => None,
        })
    }

    fn has(property: &str) -> bool {
        T::MEMBERS.iter().any(|member| {
            matches!(member, Member::Property(name, _) | Member::Setting(name, _) if *name == property)
        })
    }

    async fn answer(&self, message: &Message, method: &str) -> fdo::Result<Option<Value>> {
        let body = message.body();
        // One value that is a structure looks as its fields do.
        let gets = body.signature().to_string();
        if !Self::takes(method).any(|takes| takes == gets || format!("({takes})") == gets) {
            let why = format!("{method} does not take {gets}");
            return Err(fdo::Error::InvalidArgs(why));
        }
        let asked = if gets.is_empty() {
            Vec::new()
        } else {
            let values: Structure<'_> = body.deserialize()?;
            values.fields().iter().filter_map(copy).collect()
        };
        self.0.call(method, Asked(asked)).await
    }
}

#[async_trait]
impl<T: Object> Interface for Served<T> {
    fn name() -> InterfaceName<'static> {
        InterfaceName::from_static_str_unchecked(T::NAME)
    }

    async fn get(
        &self,
        name: &str,
        _: &ObjectServer,
        _: &Connection,
        _: Option<&Header<'_>>,
        _: &SignalEmitter<'_>,
    ) -> Option<Result<OwnedVariant, BoxDBusError>> {
        if !Self::has(name) {
            return None;
        }
        let properties = self.0.properties().await;
        let value = one(&properties, name)?.try_to_owned();
        Some(value.map_err(|e| e.into()))
    }

    async fn get_all(
        &self,
        _: &ObjectServer,
        _: &Connection,
        _: Option<&Header<'_>>,
        _: &SignalEmitter<'_>,
    ) -> fdo::Result<HashMap<String, OwnedVariant>> {
        let all = self.0.properties().await.into_iter();
        let all = all.filter(|(name, _)| Self::has(name));
        let owned = all.map(|(name, value)| Ok((name.to_string(), value.try_into_owned()?)));
        owned.collect()
    }

    fn set<'call>(
        &'call self,
        name: &'call str,
        value: &'call Variant<'_>,
        _: &'call ObjectServer,
        _: &'call Connection,
        _: Option<&'call Header<'_>>,
        _: &'call SignalEmitter<'_>,
    ) -> DispatchResult<'call> {
        let known = T::MEMBERS.iter().find_map(|member| match member {
            Member::Property(known, _) if *known == name => Some(None),
            Member::Setting(known, takes) if *known == name => Some(Some(*takes)),
            _ => None,
        });
        let Some(takes) = known else {
            return DispatchResult::NotFound;
        };
        DispatchResult::Async(Box::pin(async move {
            let done = match (takes, copy(value)) {
                (Some(takes), Some(value)) if value.value_signature() == takes => {
                    self.0.set(name, value).await
                }
                (Some(takes), _) => Err(fdo::Error::InvalidArgs(format!("{name} is ({takes})"))),
                (None, _) => Err(fdo::Error::PropertyReadOnly(format!(
                    "{name} cannot be set"
                ))),
            };
            done.map_err(|error| Box::new(error) as BoxDBusError)
        }))
    }

    async fn set_mut(
        &mut self,
        _: &str,
        _: &Variant<'_>,
        _: &ObjectServer,
        _: &Connection,
        _: Option<&Header<'_>>,
        _: &SignalEmitter<'_>,
    ) -> Option<Result<(), BoxDBusError>> {
        None
    }

    fn call<'call>(
        &'call self,
        _: &'call ObjectServer,
        bus: &'call Connection,
        message: &'call Message,
        name: MemberName<'call>,
    ) -> DispatchResult<'call> {
        if Self::takes(&name).next().is_none() {
            return DispatchResult::NotFound;
        }
        DispatchResult::Async(Box::pin(async move {
            let answer = self.answer(message, &name).await;
            let to = message.header();
            if to.primary().flags().contains(Flags::NO_REPLY_EXPECTED) {
                return Ok(());
            }
            let told = match answer.map(|value| body(value.into_iter().collect())) {
                Ok(Some(value)) => bus.reply(&to, &value).await,
                Ok(None) => bus.reply(&to, &()).await,
                Err(error) => bus.reply_dbus_error(&to, error).await,
            };
            told.map_err(Into::into)
        }))
    }

    fn call_mut<'call>(
        &'call mut self,
        _: &'call ObjectServer,
        _: &'call Connection,
        _: &'call Message,
        _: MemberName<'call>,
    ) -> DispatchResult<'call> {
        DispatchResult::NotFound
    }

    fn introspect_to_writer(&self, to: &mut dyn Write, level: usize) {
        // Writing to a string does not fail.
        let _ = describe::<T>(to, level);
    }
}

fn describe<T: Object>(to: &mut dyn Write, level: usize) -> std::fmt::Result {
    let pad = " ".repeat(level);
    writeln!(to, r#"{pad}<interface name="{}">"#, T::NAME)?;
    let args = |to: &mut dyn Write, types: &str, rest: &str| {
        for one in each(types) {
            writeln!(to, r#"{pad}    <arg type="{one}"{rest}/>"#)?;
        }
        std::fmt::Result::Ok(())
    };
    for member in T::MEMBERS {
        match member {
            Member::Method(name, takes, gives) => {
                writeln!(to, r#"{pad}  <method name="{name}">"#)?;
                args(to, takes, r#" direction="in""#)?;
                args(to, gives, r#" direction="out""#)?;
                writeln!(to, "{pad}  </method>")?;
            }
            Member::Signal(name, says) => {
                writeln!(to, r#"{pad}  <signal name="{name}">"#)?;
                args(to, says, "")?;
                writeln!(to, "{pad}  </signal>")?;
            }
            Member::Property(name, is) => writeln!(
                to,
                r#"{pad}  <property name="{name}" type="{is}" access="read"/>"#
            )?,
            Member::Setting(name, is) => writeln!(
                to,
                r#"{pad}  <property name="{name}" type="{is}" access="readwrite"/>"#
            )?,
        }
    }
    writeln!(to, "{pad}</interface>")
}

/// `types` one by one: `sa{sv}i` is `s`, `a{sv}` and `i`.
pub(super) fn each(types: &str) -> Vec<String> {
    let mut all = vec![String::new()];
    let mut depth = 0;
    for letter in types.chars() {
        if let Some(last) = all.last_mut() {
            last.push(letter);
        }
        match letter {
            '(' | '{' => depth += 1,
            ')' | '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 && letter != 'a' {
            all.push(String::new());
        }
    }
    all.pop();
    all
}
