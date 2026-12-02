//! Share identical GenAI tool catalogs inside one captured trace.
use super::{RecordedSpan, Spans};
use serde_json::{value::RawValue, Value};
use std::{borrow::Cow, collections::BTreeMap};

/// An export would expand too many repeated tool definitions during normalization.
pub const CATALOG_EXPANSION_LIMIT: &str =
    "shared tool catalogs exceed the per-export expansion limit";

pub(super) const FIELD: &str = "gen_ai.tool.definitions";

// Bound the extra work a compact snapshot can induce across one export.
#[derive(Default)]
pub(super) struct Expansion {
    bytes: usize,
    definitions: usize,
}

fn key(value: &Value) -> (bool, Cow<'_, str>) {
    match value {
        Value::String(s) => (true, Cow::Borrowed(s)),
        other => (false, Cow::Owned(other.to_string())),
    }
}

fn entries(value: &Value) -> usize {
    match value {
        Value::Array(a) => a.len(),
        Value::String(s) => serde_json::from_str::<Vec<&RawValue>>(s).map_or(0, |v| v.len()),
        _ => 0,
    }
}

pub(super) fn compact(spans: &mut Spans, expansion: &mut Expansion) -> Result<(), String> {
    // Insertion order keeps an existing owner stable when an older span arrives late.
    let mut ordered: Vec<_> = spans.iter().collect();
    ordered.sort_unstable_by_key(|(_, (position, _))| *position);
    let mut owners = BTreeMap::new();
    let mut links = Vec::new();
    for (id, (_, span)) in ordered {
        if let Some(value) = span.attrs.get(FIELD) {
            let (string, bytes) = key(value);
            // Tiny catalogs take little space and need no reference.
            if bytes.len() < 1024 {
                continue;
            }
            let owner = owners.entry((string, bytes)).or_insert(id);
            if *owner != id {
                links.push((id.clone(), (*owner).clone()));
            }
        }
    }
    drop(owners);
    for (id, owner) in links {
        let (_, span) = spans.get_mut(&id).expect("indexed span");
        span.attrs
            .as_object_mut()
            .expect("recorded attributes")
            .remove(FIELD);
        span.catalog_source = Some(owner);
    }
    let mut sizes = BTreeMap::new();
    for (_, span) in spans.values() {
        let Some(owner) = &span.catalog_source else {
            continue;
        };
        let (bytes, count) = *sizes
            .entry(owner)
            .or_insert_with(|| {
                spans
                    .get(owner)
                    .and_then(|(_, s)| s.attrs.get(FIELD))
                    .map(|v| (key(v).1.len(), entries(v)))
            })
            .as_ref()
            .ok_or("missing stored tool catalog")?;
        expansion.bytes += bytes;
        expansion.definitions += count;
        if expansion.bytes > 16 * 1024 * 1024 || expansion.definitions > 16_384 {
            return Err(CATALOG_EXPANSION_LIMIT.into());
        }
    }
    Ok(())
}

pub(super) fn value<'a>(span: &'a RecordedSpan, spans: &'a Spans) -> Option<&'a Value> {
    span.attrs
        .get(FIELD)
        .or_else(|| spans.get(span.catalog_source.as_ref()?)?.1.attrs.get(FIELD))
}

pub(super) fn attributes<'a>(
    span: &'a RecordedSpan,
    spans: &'a Spans,
) -> Result<Cow<'a, Value>, String> {
    if span.catalog_source.is_none() {
        return Ok(Cow::Borrowed(&span.attrs));
    }
    let mut attrs = span.attrs.clone();
    attrs[FIELD] = value(span, spans)
        .ok_or("missing stored tool catalog")?
        .clone();
    Ok(Cow::Owned(attrs))
}

pub(super) fn match_retry(
    span: &mut RecordedSpan,
    prior: &RecordedSpan,
    spans: &Spans,
) -> Result<(), String> {
    let Some(owner) = &prior.catalog_source else {
        return Ok(());
    };
    let current = span.attrs.get(FIELD);
    if current.is_none() || current.map(key) != value(prior, spans).map(key) {
        return Err("tool catalog differs".into());
    }
    span.attrs
        .as_object_mut()
        .expect("recorded attributes")
        .remove(FIELD);
    span.catalog_source = Some(owner.clone());
    Ok(())
}
