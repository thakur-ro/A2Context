//! Compare a user-mentioned label with an explicit numeric mapping on the proposed tool.
use super::{arguments, supported, token, Catalog};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::LazyLock;

static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([0-9]{1,18})[ \t]+for[ \t]+([a-z][a-z '-]*?)[ \t]*$")
        .expect("numeric label mapping")
});

struct Entry<'a> {
    code: i64,
    label: &'a str,
    source: Range<usize>,
}

fn entries<'a>(field: &'a Value, description: &'a str) -> Option<Vec<Entry<'a>>> {
    if field["type"] != "integer" || description.len() > 4096 {
        return None;
    }
    let mut entries = Vec::new();
    let mut codes = BTreeSet::new();
    let mut labels = BTreeSet::new();
    let mut offset = 0;
    for clause in description.split_inclusive([',', '.', ';', ')']) {
        let text = clause.trim_end_matches([',', '.', ';', ')']);
        let start = offset;
        offset += clause.len();
        let Some(pair) = PAIR.captures(text) else {
            continue;
        };
        let whole = pair.get(0)?;
        let name = pair.get(2)?;
        // A sign or decimal point can change the meaning of the apparent integer.
        let bytes = description.as_bytes();
        let begin = start + whole.start();
        if begin > 0 && matches!(bytes[begin - 1], b'-' | b'+' | b'.') {
            return None;
        }
        let code = pair[1].parse().ok()?;
        if field["enum"]
            .as_array()
            .is_some_and(|values| !values.iter().any(|v| v.as_i64() == Some(code)))
        {
            return None;
        }
        let label = name.as_str();
        if label.split_whitespace().count() > 6
            || !codes.insert(code)
            || !labels.insert(label.to_ascii_lowercase())
        {
            return None;
        }
        entries.push(Entry {
            code,
            label,
            source: begin..start + name.end(),
        });
    }
    (entries.len() >= 2).then_some(entries)
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn mention<'a>(message: &str, entries: &'a [Entry<'a>]) -> Option<(&'a Entry<'a>, Range<usize>)> {
    let mut found = None;
    for entry in entries {
        let label = entry.label.to_ascii_lowercase();
        for (start, _) in message.match_indices(&label) {
            let end = start + label.len();
            if message[..start].chars().next_back().is_some_and(word)
                || message[end..].chars().next().is_some_and(word)
            {
                continue;
            }
            if found.is_some()
                || message[..start].split_whitespace().rev().take(4).any(|w| {
                    matches!(
                        w.trim_matches(|c: char| !word(c)),
                        "not" | "except" | "avoid" | "excluding" | "outside" | "without"
                    )
                })
            {
                return None;
            }
            found = Some((entry, start..end));
        }
    }
    found
}

/// A range in a string inside the assembled request. Byte offsets refer to the decoded UTF-8 text.
#[derive(Debug, Serialize)]
pub struct MappingWitness {
    pub pointer: String,
    pub bytes: [usize; 2],
    pub text: String,
}

/// The proposed code and the code explicitly paired with the user-mentioned label.
#[derive(Debug, Serialize)]
pub struct MappingDisagreement {
    pub field: String,
    pub label: String,
    pub documented: i64,
    pub proposed: i64,
    pub argument_pointer: String,
    pub source: MappingWitness,
    pub mention: MappingWitness,
}

/// An assessment covers integer arguments with a single unambiguous mentioned label.
#[derive(Debug, Default, Serialize)]
pub struct MappingCheck {
    pub assessed_fields: usize,
    pub disagreements: Vec<MappingDisagreement>,
}

/// Check a proposal before dispatch. This inspects explicit declarations in a single-user-message
/// request. It does not execute the tool. Zero assessed fields means the check had no coverage.
///
/// ```
/// use a2context::tool_contract::check_numeric_mappings;
/// use serde_json::json;
///
/// let request = json!({
///     "messages": [{"role": "user", "content": "Find routes in North West"}],
///     "tools": [{"type": "function", "name": "find_routes", "parameters": {
///         "properties": {"zone": {"type": "integer", "description": "1 for North West, 2 for South."}}
///     }}]
/// });
/// let result = check_numeric_mappings(&request, "find_routes", &json!({"zone": 2}));
/// assert_eq!(result.assessed_fields, 1);
/// assert_eq!(result.disagreements[0].documented, 1);
/// ```
pub fn check_numeric_mappings(body: &Value, tool: &str, proposal: &Value) -> MappingCheck {
    Catalog::from_request(body).check_numeric_mappings(body, tool, proposal)
}

impl Catalog<'_> {
    /// Inspect a proposal against this catalog from the same request.
    pub fn check_numeric_mappings(
        &self,
        body: &Value,
        tool: &str,
        proposal: &Value,
    ) -> MappingCheck {
        let mut result = MappingCheck::default();
        if !body["previous_response_id"].is_null() || !body["conversation"].is_null() {
            return result;
        }
        let Some([message]) = body["messages"].as_array().map(Vec::as_slice) else {
            return result;
        };
        let Some(text) = message["content"]
            .as_str()
            .filter(|_| message["role"] == "user")
        else {
            return result;
        };
        let Some((schema, root)) = self.schema(tool) else {
            return result;
        };
        let Some(args) = arguments(proposal) else {
            return result;
        };
        let Some(fields) = args.as_object().filter(|fields| fields.len() <= 32) else {
            return result;
        };
        if !supported(schema) {
            return result;
        }
        if text.len() > 256 * 1024
            || text.contains("__REDACTED__")
            || !fields.values().any(|arg| arg.as_i64().is_some())
        {
            return result;
        }
        let message = text.to_ascii_lowercase();
        for (key, arg) in fields {
            let Some(proposed) = arg.as_i64() else {
                continue;
            };
            let field = &schema["properties"][key];
            if !supported(field) {
                continue;
            }
            let Some(description) = field["description"].as_str() else {
                continue;
            };
            let Some(mapping) = entries(field, description) else {
                continue;
            };
            let Some((entry, location)) = mention(&message, &mapping) else {
                continue;
            };
            result.assessed_fields += 1;
            if proposed == entry.code {
                continue;
            }
            let token = token(key);
            result.disagreements.push(MappingDisagreement {
                field: key.clone(),
                label: entry.label.into(),
                documented: entry.code,
                proposed,
                argument_pointer: format!("/{token}"),
                source: MappingWitness {
                    pointer: format!("{root}/properties/{token}/description"),
                    bytes: [entry.source.start, entry.source.end],
                    text: description[entry.source.clone()].into(),
                },
                mention: MappingWitness {
                    pointer: "/messages/0/content".into(),
                    bytes: [location.start, location.end],
                    text: text[location].into(),
                },
            });
        }
        result
    }
}
