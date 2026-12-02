//! Verify tool-result text when a renderer writes invocation history into chat messages.

use super::{execution_results, timestamp};
use a2context::{Availability, Call, Evidence, Run};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub(in crate::sidecar) struct RenderedResult<'a> {
    call: &'a str,
    invocation: &'a str,
    tool: &'a str,
    pub(super) execution: &'a str,
    execution_evidence: &'a Evidence,
    proposal_evidence: &'a Evidence,
    request_evidence: &'a Evidence,
    history: TextLocation,
    received: TextLocation,
    #[serde(skip_serializing_if = "Option::is_none")]
    received_context: Option<&'a str>,
}

#[derive(Serialize)]
struct TextLocation {
    pointer: String,
    bytes: [usize; 2],
}

fn text_fields(index: usize, content: &Value) -> Vec<(String, &str)> {
    let path = format!("/messages/{index}/content");
    if let Some(text) = content.as_str() {
        return vec![(path, text)];
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, part)| {
            if !matches!(part["type"].as_str(), Some("text" | "input_text")) {
                return None;
            }
            Some((format!("{path}/{i}/text"), part["text"].as_str()?))
        })
        .collect()
}

fn quoted<'a>(text: &'a str, value: &'a str) -> impl Iterator<Item = [usize; 2]> + 'a {
    text.match_indices(value).filter_map(move |(start, found)| {
        let end = start + found.len();
        let quote = text.as_bytes().get(start.checked_sub(1)?)?;
        (matches!(quote, b'\'' | b'"') && text.as_bytes().get(end) == Some(quote))
            .then_some([start, end])
    })
}

fn matching_context<'a>(
    request: &'a Call,
    message: usize,
    pointer: &str,
    text: &str,
) -> Option<&'a str> {
    let part = match pointer.split('/').nth(4) {
        Some(index) => index.parse().ok()?,
        None => 0,
    };
    let mut matches = request.context.iter().filter(|item| {
        item.availability == Availability::Included
            && matches!(item.role.as_deref(), Some("user" | "developer"))
            && matches!(item.kind.as_str(), "text" | "input_text")
            && item.evidence.field == "gen_ai.input.messages"
            && item.evidence.span_id == request.span_id
            && item.evidence.message_index == Some(message)
            && item.evidence.part_index == Some(part)
            && item.text.as_deref().is_some_and(|captured| {
                captured == text
                    || serde_json::from_str::<Value>(captured)
                        .is_ok_and(|part| part.get("text").and_then(Value::as_str) == Some(text))
            })
    });
    let item = matches.next()?;
    matches.next().is_none().then_some(item.id.as_str())
}

pub(in crate::sidecar) fn rendered_by<'a>(
    run: &'a Run,
    request: &'a Call,
) -> Vec<RenderedResult<'a>> {
    let Some(recorded) = request
        .recorded_request
        .as_ref()
        .filter(|r| r.body.len() <= 512 * 1024)
    else {
        return Vec::new();
    };
    let (Ok(body), Some(request_start)) = (
        serde_json::from_str::<Value>(&recorded.body),
        timestamp(request.started_at.as_deref()),
    ) else {
        return Vec::new();
    };
    let Some(messages) = body["messages"]
        .as_array()
        .filter(|v| v.len() <= 64 && body.get("input").is_none())
    else {
        return Vec::new();
    };
    let executions = execution_results(run, request);
    if executions.len() > 64 {
        return Vec::new();
    }
    let scope = run.conversation_scope(&request.id);
    let mut proposals = BTreeMap::new();
    for call in run
        .calls
        .iter()
        .filter(|c| run.conversation_scope(&c.id) == scope)
    {
        for choice in call.decisions.iter().filter(|d| d.kind == "tool_call") {
            if let Some(id) = choice.tool_call_id.as_deref() {
                proposals
                    .entry(id)
                    .and_modify(|v| *v = None)
                    .or_insert(Some((call, choice)));
            }
        }
    }
    let formal: BTreeSet<_> = messages
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["tool_call_id"].as_str())
        .collect();
    let text: Vec<_> = messages
        .iter()
        .enumerate()
        .map(|(i, m)| text_fields(i, &m["content"]))
        .collect();
    executions
        .into_iter()
        .filter_map(|(id, candidate)| {
            if id.is_empty() || formal.contains(id) {
                return None;
            }
            let (execution, result, tool) = candidate?;
            let (model, proposal) = proposals.get(id).copied().flatten()?;
            let (start, end) = (
                timestamp(execution.started_at.as_deref())?,
                timestamp(execution.ended_at.as_deref())?,
            );
            if proposal.label != tool
                || timestamp(model.ended_at.as_deref())? > start
                || start > end
                || end > request_start
            {
                return None;
            }
            let payload = result.outcome.as_ref()?.as_str()?.trim();
            if payload.len() < 16 {
                return None;
            }
            let mut history = None;
            for (i, _) in messages
                .iter()
                .enumerate()
                .filter(|(_, m)| m["role"] == "assistant")
            {
                for (pointer, content) in &text[i] {
                    if quoted(content, tool).next().is_some() {
                        for bytes in quoted(content, id) {
                            if history.is_some() {
                                return None;
                            }
                            history = Some((
                                i,
                                TextLocation {
                                    pointer: pointer.clone(),
                                    bytes,
                                },
                            ));
                        }
                    }
                }
            }
            let (at, history) = history?;
            if !matches!(
                messages.get(at + 1)?.get("role")?.as_str(),
                Some("user" | "developer")
            ) {
                return None;
            }
            let mut received = None;
            for (pointer, content) in &text[at + 1] {
                if let Some(start) = content.find(payload) {
                    if received.is_some() || content.rfind(payload) != Some(start) {
                        return None;
                    }
                    received = Some((
                        TextLocation {
                            pointer: pointer.clone(),
                            bytes: [start, start + payload.len()],
                        },
                        matching_context(request, at + 1, pointer, content),
                    ));
                }
            }
            let (received, received_context) = received?;
            Some(RenderedResult {
                call: &request.id,
                invocation: id,
                tool,
                execution: &execution.id,
                execution_evidence: &result.evidence,
                proposal_evidence: &proposal.evidence,
                request_evidence: &recorded.evidence,
                history,
                received,
                received_context,
            })
        })
        .collect()
}
