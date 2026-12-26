//! The numbers in a music server's answers. One that can't be right is not known, as if it had
//! been left out: an album is not lost, and the whole library neither, for one number of one song.
//! (Aurral 3.5.2 takes the digits a file name begins with for its track number, whatever they are.)
//!
//! Only how they are read: what the app writes is as it was.

use serde::de::{Deserializer, Error, Visitor};
use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

/// A whole number that fits the field, also written as text. Anything else is 0: too large,
/// negative, with a decimal point, other text, or null.
pub(super) fn whole<'de, D: Deserializer<'de>, N: TryFrom<i128> + FromStr + Default>(from: D) -> Result<N, D::Error> {
    known_whole(from).map(Option::unwrap_or_default)
}

/// The same where the field can say that it isn't known.
pub(super) fn known_whole<'de, D: Deserializer<'de>, N: TryFrom<i128> + FromStr>(from: D) -> Result<Option<N>, D::Error> {
    from.deserialize_any(Whole(PhantomData))
}

/// A number with or without a decimal point, also written as text.
pub(super) fn known_decimal<'de, D: Deserializer<'de>>(from: D) -> Result<Option<f32>, D::Error> {
    from.deserialize_any(Decimal)
}

struct Whole<N>(PhantomData<N>);

impl<'de, N: TryFrom<i128> + FromStr> Visitor<'de> for Whole<N> {
    type Value = Option<N>;

    fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("a number")
    }
    fn visit_u64<E: Error>(self, number: u64) -> Result<Self::Value, E> {
        Ok(N::try_from(i128::from(number)).ok())
    }
    fn visit_i64<E: Error>(self, number: i64) -> Result<Self::Value, E> {
        Ok(N::try_from(i128::from(number)).ok())
    }
    // (One too large for either of those comes as this, too.)
    fn visit_f64<E: Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
        Ok(text.trim().parse().ok())
    }
    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

struct Decimal;

impl<'de> Visitor<'de> for Decimal {
    type Value = Option<f32>;

    fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("a number")
    }
    fn visit_u64<E: Error>(self, number: u64) -> Result<Self::Value, E> {
        Ok(Some(number as f32))
    }
    fn visit_i64<E: Error>(self, number: i64) -> Result<Self::Value, E> {
        Ok(Some(number as f32))
    }
    fn visit_f64<E: Error>(self, number: f64) -> Result<Self::Value, E> {
        Ok(Some(number as f32).filter(|number| number.is_finite()))
    }
    fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
        Ok(text.trim().parse::<f32>().ok().filter(|number| number.is_finite()))
    }
    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}
