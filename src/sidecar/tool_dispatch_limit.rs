//! Connect explicit dispatch denials to the request and the recorded application outcome.

use super::findings::{occurrence, Observation};
use a2context::{otlp::StoredTrace, Call, Run};
use serde_json::{json, Value};
use std::{cmp::Reverse, collections::BTreeSet};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

fn time(text: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text?, &Rfc3339).ok()
}

fn final_inference<'a>(run: &'a Run, captured: &StoredTrace) -> Option<&'a Call> {
    let mut calls: Vec<_> = run
        .calls
        .iter()
        .filter(|call| captured.inference_span(&call.id))
        .map(|call| Some((time(call.ended_at.as_deref())?, call)))
        .collect::<Option<_>>()?;
    calls.sort_unstable_by_key(|(end, _)| Reverse(*end));
    let ((end, call), remaining) = calls.split_first()?;
    remaining
        .first()
        .is_none_or(|(other, _)| end != other)
        .then_some(*call)
}

pub(super) fn finding(run: &Run, captured: &StoredTrace) -> Option<Observation> {
    if run.calls.len() > 64 || !captured.has_tool_dispatch_limit() {
        return None;
    }
    let boundary = captured.workflow_boundary(run)?;
    let limit = boundary.tool_dispatch_limit?;
    let response = boundary.response?;
    let call = final_inference(run, captured)?;
    let completed = call.completed_choice.as_ref()?;
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let answer = decision.outcome.as_str()?.trim();
    let reply = response.text.trim_end();
    if completed.reason != "stop"
        || decision.kind != "model_output"
        || answer.is_empty()
        || !reply.ends_with(answer)
    {
        return None;
    }
    let request = call.recorded_request.as_ref()?;
    if request.body.len() > 512 * 1024 {
        return None;
    }
    let body: Value = serde_json::from_str(&request.body).ok()?;
    if body.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let messages = body["messages"].as_array()?;
    let batch_start = messages.iter().rposition(|item| item["role"] != "tool")? + 1;
    let tool_messages = &messages[batch_start..];
    let assistant = &messages[batch_start - 1];
    let proposals = assistant["tool_calls"].as_array()?;
    if assistant["role"] != "assistant"
        || tool_messages.is_empty()
        || tool_messages.len() != proposals.len()
        || tool_messages.len() > limit.denials.len()
    {
        return None;
    }
    let started = time(call.started_at.as_deref())?;
    let mut ids = BTreeSet::new();
    let mut tools = BTreeSet::new();
    let mut denials = Vec::new();
    for (offset, message) in tool_messages.iter().enumerate() {
        let invocation = message["tool_call_id"].as_str()?;
        if !ids.insert(invocation) || message["content"].as_str()?.is_empty() {
            return None;
        }
        let declaration = limit
            .denials
            .iter()
            .find(|item| item.invocation == invocation)?;
        let mut envelope = proposals
            .iter()
            .filter(|proposal| proposal["id"] == invocation);
        let proposal = envelope.next()?;
        if envelope.next().is_some()
            || proposal["type"] != "function"
            || proposal["function"]["name"] != declaration.tool
        {
            return None;
        }
        let mut evidence = run.calls.iter().flat_map(|step| {
            step.decisions.iter().filter_map(move |d| {
                (d.kind == "tool_call" && d.tool_call_id.as_deref() == Some(invocation))
                    .then_some((step, d))
            })
        });
        let (step, observed) = evidence.next()?;
        if evidence.next().is_some()
            || observed.label != declaration.tool
            || time(step.ended_at.as_deref())? > started
            || run.calls.iter().any(|other| {
                other.decisions.iter().any(|d| d.kind == "tool_execution")
                    && (other
                        .tool_results
                        .iter()
                        .any(|result| result.tool_call_id == invocation)
                        || time(other.started_at.as_deref()).is_none_or(|start| start >= started))
            })
        {
            return None;
        }
        tools.insert(&declaration.tool);
        denials.push(json!({
            "invocation":invocation, "tool":declaration.tool, "proposal_call":step.id,
            "proposal_evidence":observed.evidence,
            "request_pointer":format!("/messages/{}/content", batch_start+offset)
        }));
    }
    let key = json!([run.source, run.organization_id, call.model, tools]);
    Some(occurrence(
        "tool_dispatch_limit",
        key,
        call,
        json!({"sources":[],"denials":denials,"limit_evidence":limit.evidence,
               "request_evidence":request.evidence,"reply_evidence":response.evidence,
               "reply_bytes":[reply.len()-answer.len(),reply.len()],"completion":completed.evidence,
               "boundary":boundary.evidence}),
    ))
}
