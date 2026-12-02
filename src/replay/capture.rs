//! Inventory the recorded input and locate exact matches in captured requests.

use crate::{
    document_handoffs::request::{received_user_messages, Location},
    Availability, Call, ContextItem, Evidence, Run, TextRange,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Serialize)]
pub struct CallCapture<'a> {
    pub run_id: &'a str,
    pub call_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_evidence: Option<&'a Evidence>,
    pub items: Vec<ItemCapture<'a>>,
}

#[derive(Debug, Serialize)]
pub struct ItemCapture<'a> {
    pub context_id: &'a str,
    pub capture: CaptureAvailability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matching_fields: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureAvailability {
    Available,
    Redacted,
    ReferenceOnly,
    Unavailable,
}

#[derive(Debug, Serialize)]
pub struct ContextFieldMatch<'a> {
    pub context_id: &'a str,
    pub fields: Vec<RequestField>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RequestField {
    pub pointer: String,
    pub kind: RequestFieldKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_range: Option<TextRange>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestFieldKind {
    Text,
    Array,
    Object,
}

pub(crate) fn capture_profiles<'a>(
    runs: impl Iterator<Item = &'a Run>,
) -> Result<Vec<CallCapture<'a>>, String> {
    let mut profiles = Vec::new();
    for run in runs {
        for call in &run.calls {
            if !has_input_profile(call) {
                continue;
            }
            let mut items: Vec<_> = call
                .context
                .iter()
                .map(|item| ItemCapture {
                    context_id: &item.id,
                    capture: capture_availability(item),
                    matching_fields: None,
                })
                .collect();
            if let Some(request) = &call.recorded_request {
                let request = request.parse()?;
                for (item, fields) in items.iter_mut().zip(match_fields(call, &request)?) {
                    if item.capture == CaptureAvailability::Available {
                        item.matching_fields = Some(fields.len());
                    }
                }
            }
            profiles.push(CallCapture {
                run_id: &run.id,
                call_id: &call.id,
                request_evidence: call
                    .recorded_request
                    .as_ref()
                    .map(|request| &request.evidence),
                items,
            });
        }
    }
    Ok(profiles)
}

pub(crate) fn has_input_profile(call: &Call) -> bool {
    call.recorded_request.is_some()
        || (call.retrieval.is_none()
            && (call.model.is_some()
                || !call.context.is_empty()
                || call
                    .decisions
                    .iter()
                    .any(|decision| decision.kind != "tool_execution")))
}

pub(crate) fn capture_availability(item: &ContextItem) -> CaptureAvailability {
    if item.availability == Availability::Included && item.text.is_some() {
        CaptureAvailability::Available
    } else if item.availability == Availability::Redacted {
        CaptureAvailability::Redacted
    } else if item.content_reference.is_some() || item.evidence.field == "gen_ai.input.messages_ref"
    {
        CaptureAvailability::ReferenceOnly
    } else {
        CaptureAvailability::Unavailable
    }
}

pub(crate) fn captured_container(text: &str) -> Option<Value> {
    serde_json::from_str(text)
        .ok()
        .filter(|value: &Value| value.is_object() || value.is_array())
}

pub fn request_field_matches<'a>(
    call: &'a Call,
    request: &Value,
) -> Result<Vec<ContextFieldMatch<'a>>, String> {
    Ok(call
        .context
        .iter()
        .zip(match_fields(call, request)?)
        .filter(|(_, fields)| !fields.is_empty())
        .map(|(item, fields)| ContextFieldMatch {
            context_id: &item.id,
            fields,
        })
        .collect())
}

/// OTLP captures a tool reply inside a part envelope. A chat request carries its payload alone.
pub(super) fn tool_message_field<'a>(
    call: &'a Call,
    item: &ContextItem,
    request: &Value,
) -> Option<(String, &'a str)> {
    if item.kind != "tool_call_response"
        || item.role.as_deref() != Some("tool")
        || item.availability != Availability::Included
        || item.request_fragment.is_some()
        || item.evidence.field != "gen_ai.input.messages"
        || item.evidence.part_index != Some(0)
    {
        return None;
    }
    let index = item.evidence.message_index?;
    let mut results = call
        .tool_results
        .iter()
        .filter(|r| r.evidence == item.evidence);
    let result = results.next()?;
    let payload = result.outcome.as_ref()?.as_str()?;
    let envelope: Value = serde_json::from_str(item.text.as_deref()?).ok()?;
    let messages = request.get("messages")?.as_array()?;
    let message = messages.get(index)?;
    if results.next().is_some()
        || result.tool_call_id.is_empty()
        || envelope["type"] != "tool_call_response"
        || envelope["id"] != result.tool_call_id
        || envelope["response"] != payload
        || message["role"] != "tool"
        || message["tool_call_id"] != result.tool_call_id
        || message["content"] != payload
        || messages
            .iter()
            .filter(|m| m["role"] == "tool" && m["tool_call_id"] == result.tool_call_id)
            .count()
            != 1
    {
        return None;
    }
    Some((format!("/messages/{index}/content"), payload))
}

pub(super) fn user_part_fields<'call, 'request>(
    call: &'call Call,
    request: &'request Value,
) -> HashMap<&'call str, (String, &'request str)> {
    received_user_messages(call)
        .into_iter()
        .filter_map(|message| {
            let text = message.text?;
            let Location::Unique { pointer, .. } = message.location else {
                return None;
            };
            let payload = request.pointer(&pointer)?.as_str()?;
            (payload == text).then_some((message.item, (pointer, payload)))
        })
        .collect()
}

pub(super) struct ReceivedToolMessage<'a, 'r> {
    pub received: &'a crate::ToolResult,
    pub item: &'a ContextItem,
    pub pointer: String,
    pub payload: &'a str,
    pub tool: &'r str,
    pub question: &'r str,
}

/// Link the final tool input to its declared invocation in the recorded request.
pub(super) fn received_tool_message<'a, 'r>(
    call: &'a Call,
    request: &'r Value,
) -> Option<ReceivedToolMessage<'a, 'r>> {
    let [received] = call.tool_results.as_slice() else {
        return None;
    };
    linked_tool_message(call, request, received)
}

/// Select the result at the final message index even when earlier tool turns remain in history.
pub(super) fn last_received_tool_message<'a, 'r>(
    call: &'a Call,
    request: &'r Value,
) -> Option<ReceivedToolMessage<'a, 'r>> {
    let messages = request["messages"].as_array()?;
    let (last, history) = messages.split_last()?;
    if last["role"] != "tool" {
        return None;
    }
    let mut matches = call.tool_results.iter().filter(|r| {
        r.evidence.field == "gen_ai.input.messages"
            && r.evidence.message_index == Some(history.len())
    });
    let received = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    linked_tool_message(call, request, received)
}

fn linked_tool_message<'a, 'r>(
    call: &'a Call,
    request: &'r Value,
    received: &'a crate::ToolResult,
) -> Option<ReceivedToolMessage<'a, 'r>> {
    let item = call
        .context
        .iter()
        .find(|i| i.evidence == received.evidence)?;
    let (pointer, payload) = tool_message_field(call, item, request)?;
    let messages = request["messages"].as_array()?;
    let [history @ .., last] = messages.as_slice() else {
        return None;
    };
    if last["role"] != "tool"
        || last["tool_call_id"] != received.tool_call_id
        || request.get("n").is_some_and(|n| n != 1)
    {
        return None;
    }
    let mut proposals = history
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .filter(|p| p["id"] == received.tool_call_id);
    let proposal = proposals.next()?;
    if proposals.next().is_some() || proposal["type"] != "function" {
        return None;
    }
    let tool = proposal["function"]["name"].as_str()?;
    let question = history.iter().rev().find(|m| m["role"] == "user")?["content"].as_str()?;
    Some(ReceivedToolMessage {
        received,
        item,
        pointer,
        payload,
        tool,
        question,
    })
}

fn match_fields(call: &Call, request: &Value) -> Result<Vec<Vec<RequestField>>, String> {
    let root = request
        .as_object()
        .ok_or("Choose a JSON object containing the inference request.")?;
    let user_parts = user_part_fields(call, request);
    let candidates: Vec<_> = call
        .context
        .iter()
        .map(|item| {
            if item.request_fragment.is_some() {
                return None;
            }
            let text = item
                .text
                .as_deref()
                .filter(|_| item.availability == Availability::Included)?;
            Some((text, captured_container(text)))
        })
        .collect();
    let mut text_paths: HashMap<_, Vec<_>> = candidates
        .iter()
        .flatten()
        .map(|(text, _)| (*text, Vec::new()))
        .collect();
    let mut container_paths: HashMap<_, Vec<_>> = candidates
        .iter()
        .flatten()
        .filter_map(|(_, container)| Some((container.as_ref()?, Vec::new())))
        .collect();

    // Edits target children of the request. The root object is not a replay candidate.
    let mut pending: Vec<_> = if text_paths.is_empty() {
        Vec::new()
    } else {
        root.iter()
            .rev()
            .map(|(key, value)| (child_path("", key), value))
            .collect()
    };
    while let Some((pointer, value)) = pending.pop() {
        let kind = match value {
            Value::String(text) => {
                if let Some(paths) = text_paths.get_mut(text.as_str()) {
                    paths.push(RequestField {
                        pointer,
                        kind: RequestFieldKind::Text,
                        text_range: None,
                    });
                }
                continue;
            }
            Value::Object(object) => {
                pending.extend(
                    object
                        .iter()
                        .rev()
                        .map(|(key, value)| (child_path(&pointer, key), value)),
                );
                RequestFieldKind::Object
            }
            Value::Array(array) => {
                pending.extend(
                    array
                        .iter()
                        .enumerate()
                        .rev()
                        .map(|(index, value)| (format!("{pointer}/{index}"), value)),
                );
                RequestFieldKind::Array
            }
            _ => continue,
        };
        if !container_paths.is_empty() {
            if let Some(paths) = container_paths.get_mut(value) {
                paths.push(RequestField {
                    pointer,
                    kind,
                    text_range: None,
                });
            }
        }
    }
    Ok(call
        .context
        .iter()
        .zip(&candidates)
        .map(|(item, candidate)| {
            if let Some(fragment) = &item.request_fragment {
                if fragment.validate().is_err() {
                    return Vec::new();
                }
                let captured = item
                    .text
                    .as_deref()
                    .filter(|_| item.availability == Availability::Included);
                let selected = fragment.text(request);
                return if selected.is_some() && selected == captured {
                    vec![RequestField {
                        pointer: fragment.pointer.clone(),
                        kind: RequestFieldKind::Text,
                        text_range: Some(fragment.text_range),
                    }]
                } else {
                    Vec::new()
                };
            }
            let Some((text, container)) = candidate else {
                return Vec::new();
            };
            let mut fields = text_paths[text].clone();
            if let Some((pointer, _)) = user_parts.get(item.id.as_str()) {
                if !fields.iter().any(|field| &field.pointer == pointer) {
                    fields.push(RequestField {
                        pointer: pointer.clone(),
                        kind: RequestFieldKind::Text,
                        text_range: None,
                    });
                }
            }
            if call.recorded_request.is_some() {
                if let Some((pointer, _)) = tool_message_field(call, item, request) {
                    fields.push(RequestField {
                        pointer,
                        kind: RequestFieldKind::Text,
                        text_range: None,
                    });
                }
            }
            if let Some(container) = container {
                fields.extend(container_paths[container].iter().cloned());
            }
            fields
        })
        .collect())
}

fn child_path(parent: &str, key: &str) -> String {
    format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
}
