use serde::de::{self, DeserializeOwned, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// Security invariant: with the `raw_value` feature, serde_json reads an object whose first key is
/// this token as raw JSON text (`{"<token>":"{\"admin\":true}"}` becomes `{"admin":true}`, and a
/// non-string value makes the document unreadable). JSON from outside that holds it is refused, so
/// the backend never stores a document it would later read as another.
pub const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

/// Parses JSON that came from outside the backend, refusing any object key serde_json reserves.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    check(bytes)?;
    serde_json::from_slice(bytes)
}

/// Parses JSON that came from outside the backend, refusing any object key serde_json reserves.
pub fn from_str<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    serde_json::from_str::<Scan>(text)?;
    serde_json::from_str(text)
}

/// Refuses JSON from outside that holds an object key serde_json reserves, for callers that parse it
/// into borrowed types themselves.
pub fn check(bytes: &[u8]) -> serde_json::Result<()> {
    serde_json::from_slice::<Scan>(bytes).map(drop)
}

pub(crate) fn refuse_key<E: de::Error>(key: &str) -> Result<(), E> {
    if key == RAW_VALUE_KEY {
        return Err(E::custom("reserved object key"));
    }
    Ok(())
}

struct Scan;

impl<'de> de::Deserialize<'de> for Scan {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ScanVisitor)
    }
}

struct ScanVisitor;

impl<'de> Visitor<'de> for ScanVisitor {
    type Value = Scan;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<Scan, E> {
        Ok(Scan)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Scan, E> {
        Ok(Scan)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Scan, E> {
        Ok(Scan)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Scan, E> {
        Ok(Scan)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Scan, E> {
        Ok(Scan)
    }

    fn visit_str<E>(self, _: &str) -> Result<Scan, E> {
        Ok(Scan)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Scan, A::Error> {
        while seq.next_element::<Scan>()?.is_some() {}
        Ok(Scan)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Scan, A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            refuse_key(&key)?;
            map.next_value::<Scan>()?;
        }
        Ok(Scan)
    }
}
