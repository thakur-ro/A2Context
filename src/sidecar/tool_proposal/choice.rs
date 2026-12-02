//! Compare a completed chat response with its own explicit function-selection requirement.
use super::{occurrence, Call, Decision, Observation, Run};
use crate::sidecar::tool_handoffs::timestamp;
use a2context::{CompletedChoice, RecordedRequest};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) fn empty_completion(run: &Run, call: &Call) -> Option<Observation> {
    let finish = call.completed_choice.as_ref()?;
    if finish.reason != "stop" || !call.decisions.is_empty() {
        return None;
    }
    let capture = call.recorded_request.as_ref()?;
    let request: Value = serde_json::from_str(&capture.body).ok()?;
    let messages = text_chat_messages(&request)?;
    let mut detail = json!({"request_evidence":capture.evidence,"finish":finish,"sources":[]});
    if let Some(continuation) = empty_turn_continuation(run, call, messages) {
        detail["continuation"] = continuation;
    }
    Some(occurrence(
        "empty_completion",
        json!([
            "empty-chat-completion",
            run.source,
            run.organization_id,
            call.model
        ]),
        call,
        detail,
    ))
}

fn text_chat_messages(request: &Value) -> Option<&[Value]> {
    if request.get("n").is_some_and(|n| n != 1)
        || request
            .get("modalities")
            .is_some_and(|m| m != &json!(["text"]))
    {
        return None;
    }
    request["messages"].as_array().map(Vec::as_slice)
}

fn empty_assistant_turn(message: &Value) -> bool {
    if message["role"] != "assistant" || message.as_object().is_none_or(|obj| obj.len() != 2) {
        return false;
    }
    let blank = |content: &Value| content.as_str().is_some_and(|s| s.trim().is_empty());
    let content = &message["content"];
    blank(content)
        || content
            .as_array()
            .filter(|parts| !parts.is_empty())
            .is_some_and(|parts| {
                parts.iter().all(|part| {
                    part.as_object().is_some_and(|obj| obj.len() == 2)
                        && part["type"] == "text"
                        && blank(&part["text"])
                })
            })
}

fn empty_turn_continuation(run: &Run, origin: &Call, messages: &[Value]) -> Option<Value> {
    if run.calls.len() > 64 || messages.is_empty() {
        return None;
    }
    let start = timestamp(origin.started_at.as_deref())?;
    let end = timestamp(origin.ended_at.as_deref()).filter(|end| *end >= start)?;
    let parent = run
        .spans
        .iter()
        .find(|span| span.id == origin.id)?
        .parent_span_id
        .as_deref()?;
    let scope = run.conversation_scope(&origin.id);
    let siblings: BTreeSet<_> = run
        .spans
        .iter()
        .filter(|span| span.parent_span_id.as_deref() == Some(parent))
        .map(|span| span.id.as_str())
        .collect();
    let mut later = Vec::new();
    for candidate in run.calls.iter().filter(|call| {
        call.id != origin.id
            && siblings.contains(call.id.as_str())
            && run.conversation_scope(&call.id) == scope
    }) {
        let began = timestamp(candidate.started_at.as_deref())?;
        if began >= end && began > start {
            later.push((began, candidate));
        } else if began >= start || timestamp(candidate.ended_at.as_deref())? > start {
            return None;
        }
    }
    later.sort_unstable_by_key(|&(began, _)| began);
    let (began, next) = later.first()?;
    if later.get(1).is_some_and(|(second, _)| began == second) {
        return None;
    }
    let capture = next.recorded_request.as_ref()?;
    if capture.body.contains("__REDACTED__") {
        return None;
    }
    let request: Value = serde_json::from_str(&capture.body).ok()?;
    let continued = text_chat_messages(&request)?.strip_prefix(messages)?;
    let [assistant, user] = continued else {
        return None;
    };
    if !empty_assistant_turn(assistant) || user["role"] != "user" || user["content"].is_null() {
        return None;
    }
    let finish = next.completed_choice.as_ref();
    let decision = |kind: &str, completed: &CompletedChoice| {
        next.decisions.iter().find(|d| {
            d.kind == kind
                && d.evidence.span_id == completed.evidence.span_id
                && d.evidence.field == completed.evidence.field
                && d.evidence.message_index == completed.evidence.message_index
        })
    };
    let (outcome, output) = match finish {
        Some(f) if f.reason == "stop" && next.decisions.is_empty() => ("empty", None),
        Some(f) if f.reason == "stop" => decision("model_output", f)
            .map_or(("unverified", None), |d| ("text", Some(&d.evidence))),
        Some(f) if f.reason == "tool_calls" => decision("tool_call", f)
            .map_or(("unverified", None), |d| {
                ("tool_proposal", Some(&d.evidence))
            }),
        _ => ("unverified", None),
    };
    Some(json!({
        "call":next.id, "request_evidence":capture.evidence, "request_pointer":format!("/messages/{}",messages.len()),
        "finish":finish,"outcome":outcome,"output_evidence":output
    }))
}

pub(super) fn mismatch(run: &Run, call: &Call) -> Option<Observation> {
    let finish = call.completed_choice.as_ref()?;
    let capture = call.recorded_request.as_ref()?;
    let request: Value = serde_json::from_str(&capture.body).ok()?;
    let messages = request["messages"].as_array()?;
    if request.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let mut functions = BTreeSet::new();
    for tool in request["tools"].as_array()? {
        let name = tool.pointer("/function/name")?.as_str()?;
        if tool["type"] != "function" || name.is_empty() || !functions.insert(name) {
            return None;
        }
    }
    if functions.is_empty() {
        return None;
    }
    let mode = &request["tool_choice"];
    let predicted: Vec<_> = call
        .decisions
        .iter()
        .filter(|d| d.kind == "tool_call")
        .collect();
    if request["parallel_tool_calls"] == false {
        if let Some(observation) =
            parallel_mismatch(run, call, capture, finish, &functions, &predicted)
        {
            return Some(observation);
        }
    }
    let witness = match mode.as_str() {
        Some("required") if finish.reason == "stop" && predicted.is_empty() => {
            call.decisions.iter().find(|d| d.kind == "model_output")?
        }
        Some("none") if finish.reason == "tool_calls" => *predicted.first()?,
        None if mode["type"] == "function" => {
            let wanted = mode.pointer("/function/name")?.as_str()?;
            if !functions.contains(wanted) {
                return None;
            }
            if predicted.is_empty() && finish.reason == "stop" {
                call.decisions.iter().find(|d| d.kind == "model_output")?
            } else {
                *predicted.iter().find(|d| d.label != wanted)?
            }
        }
        _ => return None,
    };
    let mut detail = json!({"choice":mode,"request_evidence":capture.evidence,"finish":finish,
        "decision":witness.id,"output_evidence":witness.evidence,"tool":(witness.kind=="tool_call").then_some(&witness.label),
        "sources":[]});
    if witness.kind == "model_output" {
        if let Some(receipt) =
            super::super::tool_handoffs::last_recorded_receipt(run, call, messages)
        {
            detail["prior_tool_receipt"] = receipt;
        }
    }
    Some(occurrence(
        "tool_choice",
        json!([
            "chat-tool-choice-v1",
            run.source,
            run.organization_id,
            call.model,
            mode,
            witness.kind,
            if witness.kind == "tool_call" {
                Some(&witness.label)
            } else {
                None
            }
        ]),
        call,
        detail,
    ))
}

fn parallel_mismatch(
    run: &Run,
    call: &Call,
    capture: &RecordedRequest,
    finish: &CompletedChoice,
    functions: &BTreeSet<&str>,
    proposals: &[&Decision],
) -> Option<Observation> {
    #[derive(Deserialize)]
    struct Setting {
        parallel_tool_calls: bool,
    }
    if proposals.len() < 2
        || finish.reason != "tool_calls"
        || finish.evidence.message_index.is_none()
        || serde_json::from_str::<Setting>(&capture.body)
            .ok()?
            .parallel_tool_calls
    {
        return None;
    }
    let mut ids = BTreeSet::new();
    let mut parts = BTreeSet::new();
    for proposal in proposals {
        let id = proposal
            .tool_call_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        let source = &proposal.evidence;
        if !functions.contains(proposal.label.as_str())
            || !ids.insert(id)
            || !parts.insert(source.part_index?)
            || source.field != finish.evidence.field
            || source.message_index != finish.evidence.message_index
            || source.span_id != finish.evidence.span_id
        {
            return None;
        }
    }
    let witness = proposals[0];
    Some(occurrence(
        "tool_choice",
        json!([
            "chat-parallel-tool-choice-v1",
            run.source,
            run.organization_id,
            call.model
        ]),
        call,
        json!({"choice":false,"request_pointer":"/parallel_tool_calls","request_evidence":capture.evidence,
            "finish":finish,"decision":witness.id,"output_evidence":witness.evidence,
            "proposal_count":proposals.len(),"proposals":proposals.iter().take(8).map(|proposal|
                json!({"tool":proposal.label,"invocation":proposal.tool_call_id,"evidence":proposal.evidence})
            ).collect::<Vec<_>>(),"sources":[]}),
    ))
}
