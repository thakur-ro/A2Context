//! Locate a retriever's query and returned passages in the decoded text of one captured request.

mod html_entities;
mod json_lines;
mod quoted;

use super::{instant, text};
use crate::{Call, ContextItem, Evidence, Run};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use std::collections::BTreeMap;

const MAX_REQUEST_BYTES: usize = 512 * 1024;
const MAX_SOURCES: usize = 64;

#[derive(Serialize)]
pub struct RequestEvidence<'a> {
    pub request_evidence: Option<&'a Evidence>,
    pub sources: Vec<SourceMatch<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delivered_documents: Vec<DeliveredDocument<'a>>,
    pub source_limit_reached: bool,
    pub unordered_retrievals: usize,
}

#[derive(Serialize)]
pub struct SourceMatch<'a> {
    pub retrieval_call: &'a str,
    pub item: &'a str,
    pub origin: &'a Evidence,
    pub location: Location,
}

#[derive(Serialize)]
pub struct DeliveredDocument<'a> {
    pub document_identity: &'a str,
    pub retrieval_call: &'a str,
    pub retrieval_item: &'a str,
    pub retrieval_evidence: &'a Evidence,
    pub received_item: &'a str,
    pub received_evidence: &'a Evidence,
    pub request_location: Location,
    pub text_matches: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<DeliveredChange<'a>>,
}

#[derive(Serialize)]
pub struct DeliveredChange<'a> {
    pub retrieved: TextRange<'a>,
    pub request: TextRange<'a>,
}

#[derive(Serialize)]
pub struct TextRange<'a> {
    pub bytes: [usize; 2],
    pub excerpt: &'a str,
    pub truncated: bool,
}

fn text_range(text: &str, start: usize, end: usize, offset: usize) -> TextRange<'_> {
    let selected = &text[start..end];
    let limit = selected
        .char_indices()
        .nth(180)
        .map_or(selected.len(), |(i, _)| i);
    TextRange {
        bytes: [offset + start, offset + end],
        excerpt: &selected[..limit],
        truncated: limit != selected.len(),
    }
}

fn delivered_change<'a>(
    original: &'a str,
    received: &'a str,
    request_offset: usize,
) -> Option<DeliveredChange<'a>> {
    if original == received
        || original.contains("__REDACTED__")
        || received.contains("__REDACTED__")
    {
        return None;
    }
    let shared = |(left, right): &(char, char)| left == right;
    let prefix: usize = original
        .chars()
        .zip(received.chars())
        .take_while(shared)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    let suffix: usize = original[prefix..]
        .chars()
        .rev()
        .zip(received[prefix..].chars().rev())
        .take_while(shared)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    Some(DeliveredChange {
        retrieved: text_range(original, prefix, original.len() - suffix, 0),
        request: text_range(received, prefix, received.len() - suffix, request_offset),
    })
}

#[derive(Serialize, PartialEq, Debug)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Location {
    Unique { pointer: String, bytes: [usize; 2] },
    QuotedListMatch { pointer: String, bytes: [usize; 2] },
    JsonContentMatch { pointer: String, bytes: [usize; 2] },
    HtmlEntityMatch { pointer: String, bytes: [usize; 2] },
    Multiple,
    NoLiteralMatch,
    SourceUnavailable,
    RequestUnavailable,
    RequestTooLarge,
    NoSupportedFields,
}

#[derive(Serialize)]
pub struct ReceivedUserMessage<'a> {
    pub call: &'a str,
    pub item: &'a str,
    pub request_evidence: &'a Evidence,
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub fn received_user_messages(call: &Call) -> Vec<ReceivedUserMessage<'_>> {
    received_messages(call, &["user"])
}

pub fn received_instruction_messages(call: &Call) -> Vec<ReceivedUserMessage<'_>> {
    received_messages(call, &["system", "developer"])
}

fn message_position(evidence: &Evidence) -> Option<(usize, Option<usize>)> {
    if let Some(index) = evidence.message_index {
        return Some((index, evidence.part_index));
    }
    let (index, field) = evidence
        .field
        .strip_prefix("llm.input_messages.")?
        .split_once('.')?;
    let index = index.parse().ok()?;
    let part = match field {
        "message.content" => None,
        _ => Some(
            field
                .strip_prefix("message.contents.")?
                .strip_suffix(".message_content.text")?
                .parse()
                .ok()?,
        ),
    };
    Some((index, part))
}

fn received_messages<'a>(call: &'a Call, roles: &[&str]) -> Vec<ReceivedUserMessage<'a>> {
    #[derive(Deserialize)]
    struct Request<'a> {
        #[serde(borrow)]
        messages: Option<Vec<&'a RawValue>>,
        #[serde(borrow)]
        input: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Message<'a> {
        #[serde(rename = "type")]
        kind: Option<String>,
        role: String,
        #[serde(borrow)]
        content: &'a RawValue,
    }
    #[derive(Deserialize)]
    struct TextPart {
        #[serde(rename = "type")]
        kind: String,
        text: String,
    }
    impl TextPart {
        fn supported(&self) -> bool {
            matches!(self.kind.as_str(), "text" | "input_text")
        }
    }
    let Some(request) = call.recorded_request.as_ref().filter(|request| {
        request.body.len() <= MAX_REQUEST_BYTES
            && request.evidence.field == "a2context.request.body"
            && request.evidence.span_id.is_some()
            && request.evidence.span_id == call.span_id
    }) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Request<'_>>(&request.body) else {
        return Vec::new();
    };
    let (field, items, shorthand) = match (parsed.messages, parsed.input) {
        (Some(messages), None) => ("messages", messages, None),
        (None, Some(input)) => match serde_json::from_str::<Vec<&RawValue>>(input.get()) {
            Ok(items) => ("input", items, None),
            Err(_) => {
                let Ok(text) = serde_json::from_str::<String>(input.get()) else {
                    return Vec::new();
                };
                ("input", Vec::new(), Some(text))
            }
        },
        _ => return Vec::new(),
    };
    call.context
        .iter()
        .filter(|item| {
            item.role
                .as_deref()
                .is_some_and(|role| roles.contains(&role))
                && matches!(item.kind.as_str(), "text" | "message")
                && item.evidence.span_id == call.span_id
        })
        .filter_map(|item| {
            let text = text(item)?;
            let (index, part_index) = message_position(&item.evidence)?;
            let (pointer, size, decoded) = if let Some(input) = shorthand.as_deref() {
                if item.role.as_deref() != Some("user")
                    || index != 0
                    || part_index.is_some_and(|part| part != 0)
                    || input != text
                {
                    return None;
                }
                ("/input".to_owned(), text.len(), None)
            } else {
                let message: Message<'_> = serde_json::from_str(items.get(index)?.get()).ok()?;
                if item.role.as_deref() != Some(message.role.as_str())
                    || (field == "input"
                        && message
                            .kind
                            .as_deref()
                            .is_some_and(|kind| kind != "message"))
                {
                    return None;
                }
                let prefix = format!("/{field}/{index}/content");
                match serde_json::from_str::<String>(message.content.get()) {
                    Ok(content) if content == text => (prefix, text.len(), None),
                    Ok(_) => return None,
                    Err(_) => {
                        let parts: Vec<&RawValue> =
                            serde_json::from_str(message.content.get()).ok()?;
                        let index = part_index?;
                        let part: TextPart = serde_json::from_str(parts.get(index)?.get()).ok()?;
                        let matches = part.text == text
                            || serde_json::from_str::<TextPart>(text).is_ok_and(|captured| {
                                captured.supported() && captured.text == part.text
                            });
                        if !part.supported() || !matches {
                            return None;
                        }
                        (
                            format!("{prefix}/{index}/text"),
                            part.text.len(),
                            Some(part.text),
                        )
                    }
                }
            };
            Some(ReceivedUserMessage {
                call: &call.id,
                item: &item.id,
                request_evidence: &request.evidence,
                location: Location::Unique {
                    pointer,
                    bytes: [0, size],
                },
                text: decoded,
            })
        })
        .collect()
}

fn fields(body: &Value) -> Vec<(String, &str)> {
    let mut fields = Vec::new();
    if let Some(text) = body["input"].as_str() {
        fields.push(("/input".to_owned(), text));
    }
    for name in ["messages", "input"] {
        if let Some(messages) = body[name].as_array() {
            for (i, message) in messages.iter().enumerate() {
                let prefix = format!("/{name}/{i}/content");
                match &message["content"] {
                    Value::String(text) => fields.push((prefix, text)),
                    Value::Array(parts) => {
                        for (j, part) in parts.iter().enumerate() {
                            let path = match part["type"].as_str() {
                                Some("input_text" | "text") => "/text",
                                Some("document") => "/document/content",
                                _ => continue,
                            };
                            if let Some(text) = part.pointer(path).and_then(Value::as_str) {
                                fields.push((format!("{prefix}/{j}{path}"), text));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    fields
}

fn locate(
    item: &ContextItem,
    fields: &[(String, &str)],
    quoted: &[quoted::QuotedText],
    json_strings: &[json_lines::ContentString],
    html: &[html_entities::EscapedText],
) -> Location {
    let Some(needle) = text(item) else {
        return Location::SourceUnavailable;
    };
    if fields.is_empty() {
        return Location::NoSupportedFields;
    }
    let mut found = None;
    for (pointer, value) in fields {
        if let Some(start) = value.find(needle) {
            // A second occurrence may overlap the first one.
            if found.is_some() || value.rfind(needle) != Some(start) {
                return Location::Multiple;
            }
            found = Some(Location::Unique {
                pointer: pointer.clone(),
                bytes: [start, start + needle.len()],
            });
        }
    }
    for item in quoted {
        if let Some(start) = item.decoded.find(needle) {
            if item.decoded.rfind(needle) != Some(start) {
                return Location::Multiple;
            }
            if let Some(bytes) = item.encoded_range(start, needle.len()) {
                if found.is_some() {
                    return Location::Multiple;
                }
                found = Some(Location::QuotedListMatch {
                    pointer: fields[item.field].0.clone(),
                    bytes,
                });
            }
        }
    }
    for item in json_strings.iter().filter(|item| item.decoded == needle) {
        if found.is_some() {
            return Location::Multiple;
        }
        found = Some(Location::JsonContentMatch {
            pointer: fields[item.field].0.clone(),
            bytes: item.bytes,
        });
    }
    for item in html {
        if let Some(start) = item.decoded.find(needle) {
            if item.decoded.rfind(needle) != Some(start) {
                return Location::Multiple;
            }
            if let Some(bytes) = item.encoded_range(start, needle.len()) {
                if found.is_some() {
                    return Location::Multiple;
                }
                found = Some(Location::HtmlEntityMatch {
                    pointer: fields[item.field].0.clone(),
                    bytes,
                });
            }
        }
    }
    found.unwrap_or(Location::NoLiteralMatch)
}

pub fn request_evidence<'a>(run: &'a Run, call: &'a Call) -> RequestEvidence<'a> {
    let capture = call.recorded_request.as_ref();
    let mut report = RequestEvidence {
        request_evidence: capture.map(|r| &r.evidence),
        sources: Vec::new(),
        delivered_documents: Vec::new(),
        source_limit_reached: false,
        unordered_retrievals: 0,
    };
    let start = instant(call.started_at.as_deref());
    let decoded = std::cell::OnceCell::new();
    let text_fields = std::cell::OnceCell::new();
    let quoted_fields = std::cell::OnceCell::new();
    let json_strings = std::cell::OnceCell::new();
    let html_fields = std::cell::OnceCell::new();
    let locate_item = |item: &ContextItem| match capture {
        None => Location::RequestUnavailable,
        Some(r) if r.body.len() > MAX_REQUEST_BYTES => Location::RequestTooLarge,
        Some(r) => match decoded.get_or_init(|| r.parse().ok()) {
            Some(body) => {
                let fields = text_fields.get_or_init(|| fields(body));
                locate(
                    item,
                    fields,
                    quoted_fields.get_or_init(|| quoted::fields(fields)),
                    json_strings.get_or_init(|| json_lines::fields(fields)),
                    html_fields.get_or_init(|| html_entities::fields(fields)),
                )
            }
            None => Location::RequestUnavailable,
        },
    };
    let scope = run.conversation_scope(&call.id);
    let mut documents = BTreeMap::new();
    for source in &run.calls {
        let Some(retrieval) = &source.retrieval else {
            continue;
        };
        if source.id == call.id
            || source.trace_id != call.trace_id
            || run.conversation_scope(&source.id) != scope
        {
            continue;
        }
        let times = instant(source.started_at.as_deref())
            .zip(instant(source.ended_at.as_deref()))
            .zip(start);
        let Some(((begin, end), start)) =
            times.filter(|((begin, end), _)| begin <= end && source.trace_id.is_some())
        else {
            report.unordered_retrievals += 1;
            continue;
        };
        if begin > start || end > start {
            continue;
        }
        for item in source
            .context
            .iter()
            .filter(|v| v.kind == "retrieval_query")
            .chain(&retrieval.documents)
        {
            if report.sources.len() == MAX_SOURCES {
                report.source_limit_reached = true;
                return report;
            }
            report.sources.push(SourceMatch {
                retrieval_call: &source.id,
                item: &item.id,
                origin: &item.evidence,
                location: locate_item(item),
            });
        }
        for item in &retrieval.documents {
            if let Some(identity) = &item.document_identity {
                documents
                    .entry(identity.id.as_str())
                    .and_modify(|candidate| *candidate = None)
                    .or_insert(Some((source.id.as_str(), item)));
            }
        }
    }
    if report.unordered_retrievals > 0 || documents.is_empty() {
        return report;
    }
    let mut received = BTreeMap::new();
    for item in &call.context {
        if let Some(identity) = &item.document_identity {
            if documents.contains_key(identity.id.as_str()) {
                received
                    .entry(identity.id.as_str())
                    .and_modify(|candidate| *candidate = None)
                    .or_insert(Some(item));
            }
        }
    }
    for (identity, input) in received {
        let (Some(input), Some(Some((retrieval_call, source)))) = (input, documents.get(identity))
        else {
            continue;
        };
        let Some((original_text, received_text)) = text(source).zip(text(input)) else {
            continue;
        };
        let request_location = locate_item(input);
        let Location::Unique { bytes, .. } = &request_location else {
            continue;
        };
        let change = delivered_change(original_text, received_text, bytes[0]);
        report.delivered_documents.push(DeliveredDocument {
            document_identity: identity,
            retrieval_call,
            retrieval_item: &source.id,
            retrieval_evidence: &source.evidence,
            received_item: &input.id,
            received_evidence: &input.evidence,
            request_location,
            text_matches: original_text == received_text,
            change,
        });
    }
    report
}
