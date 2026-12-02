//! Read JSON object members without silently collapsing duplicate keys.
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub(super) struct Fields<'a>(pub(super) Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Fields<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a record with unique field names")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut seen = BTreeSet::new();
                let mut fields = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
                    if !seen.insert(key.clone()) {
                        return Err(de::Error::custom("ambiguous field name"));
                    }
                    fields.push((key, value));
                }
                Ok(Fields(fields))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

pub(super) fn at<'a>(text: &'a str, pointer: &str) -> Option<&'a RawValue> {
    if !crate::replay::valid_pointer(pointer) {
        return None;
    }
    let mut raw: &RawValue = serde_json::from_str(text).ok()?;
    for segment in pointer[1..].split('/') {
        raw = if raw.get().starts_with('[') {
            let index: usize = segment.parse().ok()?;
            if index.to_string() != segment {
                return None;
            }
            *serde_json::from_str::<Vec<&RawValue>>(raw.get())
                .ok()?
                .get(index)?
        } else {
            let key = segment.replace("~1", "/").replace("~0", "~");
            let Fields(fields) = serde_json::from_str(raw.get()).ok()?;
            fields.into_iter().find(|(name, _)| *name == key)?.1
        };
    }
    Some(raw)
}

pub(super) fn string_scope(text: &str) -> Option<BTreeMap<String, String>> {
    let Fields(fields) = serde_json::from_str(text).ok()?;
    if !(1..=16).contains(&fields.len()) {
        return None;
    }
    fields
        .into_iter()
        .map(|(key, raw)| {
            let value: String = serde_json::from_str(raw.get()).ok()?;
            (!key.trim().is_empty() && !value.trim().is_empty()).then_some((key, value))
        })
        .collect()
}
