//! The strict forms every Jam message is made of: each member present, none extra, none
//! twice, and the checks of what is inside made on reading and on writing alike.

use crate::nexus::wire::{self, BadMessage, Fields, Value};
use super::limits::WHOLE_MAX;
use serde::Serialize;
use serde_json::value::RawValue;

pub(super) fn exact(raw: &RawValue, members: usize) -> Result<Fields<'_>, BadMessage> {
    let fields = Fields::read(raw)?;
    if fields.0.len() != members {
        return Err(BadMessage::Form);
    }
    Ok(fields)
}

/// Every number is one a browser holds exactly.
pub(super) fn whole(numbers: &[u64]) -> Result<(), BadMessage> {
    sure(numbers.iter().all(|number| *number <= WHOLE_MAX))
}

/// A member's name on the wire: a word Rust keeps for itself (`r#do`) is said without its mark.
pub(super) fn member(field: &'static str) -> &'static str {
    match field.as_bytes() {
        [b'r', b'#', ..] => &field[2..],
        _ => field,
    }
}

pub(super) fn sure(holds: bool) -> Result<(), BadMessage> {
    if holds { Ok(()) } else { Err(BadMessage::Form) }
}

/// An object with exactly these members. Reading checks it and everything in it.
macro_rules! object {
    ($(#[$doc:meta])* $name:ident { $($(#[$attr:meta])* $field:ident: $kind:ty),* $(,)? } $(check($value:ident) $check:block)?) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
        pub struct $name { $($(#[$attr])* pub $field: $kind),* }

        impl $crate::nexus::wire::Value for $name {
            fn read(raw: &serde_json::value::RawValue) -> Result<Self, $crate::nexus::wire::BadMessage> {
                const MEMBERS: &[&str] = &[$(stringify!($field)),*];
                let _fields = $crate::nexus::jam::form::exact(raw, MEMBERS.len())?;
                let it = Self { $($field: _fields.get($crate::nexus::jam::form::member(stringify!($field)))?),* };
                it.check()?;
                Ok(it)
            }

            fn check(&self) -> Result<(), $crate::nexus::wire::BadMessage> {
                $($crate::nexus::wire::Value::check(&self.$field)?;)*
                $({ let $value = self; $check?; })?
                Ok(())
            }
        }
    };
}

/// One of a closed list of words.
macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$attr:meta])* $variant:ident => $text:literal),+ $(,)? } $(any other => $other:ident)?) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
        pub enum $name { $($(#[$attr])* #[serde(rename = $text)] $variant),+ }

        impl $name {
            pub fn word(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            pub fn of(word: &str) -> Option<Self> {
                Some(match word {
                    $($text => Self::$variant,)+
                    $(text if !text.is_empty() => Self::$other,)?
                    _ => return None,
                })
            }
        }

        impl $crate::nexus::wire::Value for $name {
            fn read(raw: &serde_json::value::RawValue) -> Result<Self, $crate::nexus::wire::BadMessage> {
                $crate::nexus::wire::read_text(raw, Self::of)
            }
        }
    };
}

/// One message of several: an object whose one member names which.
macro_rules! says {
    ($(#[$doc:meta])* $name:ident { $($(#[$attr:meta])* $variant:ident($kind:ty) => $word:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
        pub enum $name { $($(#[$attr])* #[serde(rename = $word)] $variant($kind)),+ }

        impl $crate::nexus::jam::form::Says for $name {
            fn said(fields: &$crate::nexus::wire::Fields<'_>) -> Result<Self, $crate::nexus::wire::BadMessage> {
                let (word, value) = fields.select(&[$($word),+])?;
                Ok(match word {
                    $($word => Self::$variant(<$kind as $crate::nexus::wire::Value>::read(value)?),)+
                    _ => return Err($crate::nexus::wire::BadMessage::Form),
                })
            }
        }

        impl $crate::nexus::wire::Value for $name {
            fn read(raw: &serde_json::value::RawValue) -> Result<Self, $crate::nexus::wire::BadMessage> {
                <Self as $crate::nexus::jam::form::Says>::said(&$crate::nexus::jam::form::exact(raw, 1)?)
            }

            fn check(&self) -> Result<(), $crate::nexus::wire::BadMessage> {
                match self { $(Self::$variant(it) => $crate::nexus::wire::Value::check(it)),+ }
            }
        }
    };
}

pub(super) trait Says: Sized {
    fn said(fields: &Fields<'_>) -> Result<Self, BadMessage>;
}

object!(
    /// A word with nothing more to say.
    Nothing {}
);

impl Default for Nothing {
    fn default() -> Self {
        Self {}
    }
}

/// A list of at most `MAX`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Upto<T, const MAX: usize>(Vec<T>);

impl<T, const MAX: usize> Upto<T, MAX> {
    pub fn new(list: Vec<T>) -> Option<Self> {
        (list.len() <= MAX).then_some(Self(list))
    }

    pub fn none() -> Self {
        Self(Vec::new())
    }

    pub fn each(&mut self) -> impl Iterator<Item = &mut T> {
        self.0.iter_mut()
    }
}

impl<T, const MAX: usize> std::ops::Deref for Upto<T, MAX> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<T: Value, const MAX: usize> Value for Upto<T, MAX> {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let entries: Vec<&RawValue> = wire::plain_json(raw.get())?;
        sure(entries.len() <= MAX)?;
        entries.into_iter().map(T::read).collect::<Result<_, _>>().map(Self)
    }

    fn check(&self) -> Result<(), BadMessage> {
        sure(self.0.len() <= MAX)?;
        self.0.iter().try_for_each(Value::check)
    }
}
