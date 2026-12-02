//! Locate numeric answers in structured retrieval records without inferring their cause.
use super::{integer, Document};
use crate::replay::record_fields::Fields;
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
struct Witness<'a> {
    document: &'a str,
    field: String,
    bytes: [usize; 2],
    value: u64,
}

pub(super) fn matched(
    text: &str,
    documents: &[Document<'_>],
    original: u64,
    reversed: u64,
) -> Option<Value> {
    let mut matches = [Vec::new(), Vec::new()];
    for doc in documents {
        let row = text.get(doc.bytes[0]..doc.bytes[1])?;
        let start = row.find('{')?;
        let Fields(fields) = serde_json::from_str(&row[start..]).ok()?;
        for (field, raw) in fields {
            let literal = raw.get();
            let value = literal.parse::<u64>().ok().or_else(|| {
                let quoted = serde_json::from_str::<String>(literal).ok()?;
                integer(&quoted)
            });
            let Some(n) = value else {
                continue;
            };
            let slot = if n == original {
                0
            } else if n == reversed {
                1
            } else {
                continue;
            };
            let lo = (literal.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
            let hi = lo.checked_add(literal.len())?;
            if text.get(lo..hi) != Some(literal) {
                return None;
            }
            matches[slot].push(Witness {
                document: doc.id,
                field,
                bytes: [lo, hi],
                value: n,
            });
        }
    }
    let ([a], [b]) = (matches[0].as_slice(), matches[1].as_slice()) else {
        return None;
    };
    (a.field == b.field && a.document != b.document)
        .then(|| serde_json::json!({"original":a,"reversed":b}))
}
