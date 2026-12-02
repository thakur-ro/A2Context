//! Locate complete escaped content strings in line-delimited JSON prompt text.

use serde::Deserialize;
use serde_json::value::RawValue;

pub(super) struct ContentString {
    pub field: usize,
    pub decoded: String,
    pub bytes: [usize; 2],
}

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(borrow)]
    content: &'a RawValue,
}

pub(super) fn fields(fields: &[(String, &str)]) -> Vec<ContentString> {
    let mut items = Vec::new();
    for (field, (_, text)) in fields.iter().enumerate() {
        for line in text.lines() {
            if !line.trim_start().starts_with('{') || !line.contains('\\') {
                continue;
            }
            let Ok(record) = serde_json::from_str::<Record<'_>>(line) else {
                continue;
            };
            let raw = record.content.get();
            if !raw.starts_with('"') || !raw.contains('\\') {
                continue;
            }
            if let Ok(decoded) = serde_json::from_str::<String>(raw) {
                // RawValue borrows the literal from the received message, including its quotes.
                let start = raw.as_ptr() as usize - text.as_ptr() as usize;
                items.push(ContentString {
                    field,
                    decoded,
                    bytes: [start, start + raw.len()],
                });
            }
        }
    }
    items
}
