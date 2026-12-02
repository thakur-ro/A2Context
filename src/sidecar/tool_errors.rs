//! Link a tool's explicit error status to a later captured model request, when available.
mod contract;
mod history;

use super::findings::{digest, occurrence, Observation};
use a2context::{
    otlp::{StoredTrace, WorkflowText},
    tool_arguments::{handoffs, ArgumentStatus},
    Call, Run,
};
use serde_json::{json, Value};
use std::{borrow::Cow, collections::BTreeMap};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

fn time(value: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value?, &Rfc3339).ok()
}

fn tool(call: &Call) -> Option<&str> {
    call.decisions
        .iter()
        .find(|d| d.kind == "tool_execution")
        .map(|d| d.label.as_str())
}

struct Receipt<'a> {
    id: &'a str,
    name: &'a str,
    payload: &'a Value,
    pointer: String,
}

fn responses_receipt(body: &Value) -> Option<Receipt<'_>> {
    if !body["previous_response_id"].is_null() || !body["conversation"].is_null() {
        return None;
    }
    let (output, history) = body["input"].as_array()?.split_last()?;
    if output["type"] != "function_call_output" {
        return None;
    }
    let id = output["call_id"].as_str().filter(|s| !s.is_empty())?;
    if history.iter().any(|item| {
        item["type"] == "item_reference"
            || (item["type"] == "function_call_output" && item["call_id"] == id)
    }) {
        return None;
    }
    let mut matching = history
        .iter()
        .filter(|item| item["type"] == "function_call" && item["call_id"] == id);
    let invocation = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    Some(Receipt {
        id,
        name: invocation["name"].as_str()?,
        payload: output.get("output").filter(|v| !v.is_null())?,
        pointer: format!("/input/{}/output", history.len()),
    })
}

fn chat_receipt<'a, 'b>(
    body: &'b Value,
    executions: &BTreeMap<&str, Option<&'a Call>>,
    proposals: &BTreeMap<String, Option<history::Proposal<'a>>>,
) -> Option<(Receipt<'b>, &'a Call, Option<Value>)> {
    if body.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let messages = body["messages"].as_array()?;
    let (last, history) = messages.split_last()?;
    let id = last["tool_call_id"].as_str()?;
    if id.is_empty()
        || last["role"] != "tool"
        || history
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == id)
    {
        return None;
    }
    let mut matching = history
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .filter(|f| f["id"] == id);
    let invocation = matching.next()?;
    if matching.next().is_some() || invocation["type"] != "function" {
        return None;
    }
    let (execution, link) = match executions.get(id) {
        Some(call) => ((*call)?, None),
        None => {
            let (call, witness) = history::resolve(history, invocation, proposals, executions)?;
            (call, Some(witness))
        }
    };
    Some((
        Receipt {
            id,
            name: invocation["function"]["name"].as_str()?,
            payload: last.get("content").filter(|v| !v.is_null())?,
            pointer: format!("/messages/{}/content", history.len()),
        },
        execution,
        link,
    ))
}

fn delivery<'a>(
    run: &Run,
    request: &Call,
    executions: &BTreeMap<&str, Option<&'a Call>>,
    proposals: &BTreeMap<String, Option<history::Proposal<'a>>>,
    recorded: Option<&StoredTrace>,
) -> Option<(&'a str, OffsetDateTime, Value)> {
    let captured = request.recorded_request.as_ref()?;
    let body: Value = serde_json::from_str(&captured.body).ok()?;
    let (receipt, execution, link) = match (body.get("messages"), body.get("input")) {
        (Some(_), None) => chat_receipt(&body, executions, proposals)?,
        (None, Some(_)) => {
            let receipt = responses_receipt(&body)?;
            let execution = executions.get(receipt.id).copied().flatten()?;
            if run.conversation_scope(&execution.id) != run.conversation_scope(&request.id) {
                return None;
            }
            (receipt, execution, None)
        }
        _ => return None,
    };
    let [result] = execution.tool_results.as_slice() else {
        return None;
    };
    let started = time(request.started_at.as_deref())?;
    if time(execution.ended_at.as_deref())? > started || receipt.name != tool(execution)? {
        return None;
    }
    let exception = match result.outcome.as_ref() {
        Some(payload) if payload == receipt.payload => None,
        None if link.is_none() && result.evidence.field == "gen_ai.tool.call.id" => {
            Some(recorded?.matching_tool_exception(
                execution.span_id.as_deref()?,
                captured,
                &receipt.pointer,
            )?)
        }
        _ => return None,
    };
    let decision = request
        .decisions
        .iter()
        .find(|d| d.kind == "tool_call")
        .or_else(|| {
            request
                .decisions
                .iter()
                .find(|d| d.kind == "model_output" && d.outcome.is_string())
        })?;
    if request.decisions.iter().any(|d| {
        matches!(d.kind.as_str(), "tool_call" | "model_output")
            && d.evidence.message_index != decision.evidence.message_index
    }) {
        return None;
    }
    let mut detail = json!({
            "response": if decision.kind == "tool_call" {"tool_proposal"} else {"text_reply"},
            "call":request.id,"decision":decision.id,"output_evidence":decision.evidence,
            "request_evidence":captured.evidence,"pointer":receipt.pointer,
            "invocation":receipt.id, "history_match":link
    });
    if let Some((event_index, kind)) = exception {
        detail["exception"] =
            json!({"span":execution.span_id,"event_index":event_index,"type":kind});
    }
    Some((&execution.id, started, detail))
}

/// Keep one exact child witness for each tool and error type.
fn returned_errors(run: &Run) -> BTreeMap<&str, BTreeMap<&str, Value>> {
    let mut errors = BTreeMap::<_, BTreeMap<_, _>>::new();
    if !run
        .spans
        .iter()
        .any(|span| span.nested_error_type.is_some() || span.returned_exception.is_some())
    {
        return errors;
    }
    let tools: BTreeMap<_, _> = run
        .calls
        .iter()
        .filter(|c| tool(c).is_some())
        .map(|c| (c.id.as_str(), c))
        .collect();
    for span in &run.spans {
        let Some(parent) = span.parent_span_id.as_deref() else {
            continue;
        };
        let Some(call) = tools.get(parent) else {
            continue;
        };
        let [result] = call.tool_results.as_slice() else {
            continue;
        };
        let Some(text) = result.outcome.as_ref().and_then(Value::as_str) else {
            continue;
        };
        if let Some(event) = &span.returned_exception {
            let [start, end] = event.bytes;
            if let Some(message) = text.get(start..end).filter(|s| !s.is_empty()) {
                let message = if event.result_pointer.is_some() {
                    let Ok(decoded) = serde_json::from_str::<String>(&format!("\"{message}\""))
                    else {
                        continue;
                    };
                    Cow::Owned(decoded)
                } else {
                    Cow::Borrowed(message)
                };
                errors.entry(parent).or_default().entry(&event.kind).or_insert_with(||json!({
                    "span":span.id,"type":event.kind,"bytes":event.bytes,"match":"exception_message",
                    "message":message,"result_evidence":result.evidence,"result_pointer":event.result_pointer}));
            }
            continue;
        }
        let Some(kind) = span.nested_error_type.as_deref() else {
            continue;
        };
        let identifier = |c: char| c.is_alphanumeric() || c == '_';
        let Some((at, _)) = text.match_indices(kind).find(|(at, _)| {
            !text[..*at].ends_with(identifier) && !text[*at + kind.len()..].starts_with(identifier)
        }) else {
            continue;
        };
        errors.entry(parent).or_default().entry(kind).or_insert_with(|| json!({
            "span":span.id,"type":kind,"bytes":[at,at+kind.len()],"result_evidence":result.evidence
        }));
    }
    errors
}

fn recovery(
    run: &Run,
    following: Option<&Value>,
    application_reply: &WorkflowText,
    delivered: impl FnOnce(&str) -> Option<Value>,
) -> Option<Value> {
    let following = following?;
    if following["response"] != "tool_proposal" {
        return None;
    }
    let proposal = run.calls.iter().find(|call| following["call"] == call.id)?;
    let mut handoffs = handoffs(run, proposal).into_iter();
    let handoff = handoffs.next()?;
    if handoffs.next().is_some() || handoff.status != ArgumentStatus::Matched {
        return None;
    }
    let execution = run
        .calls
        .iter()
        .find(|call| Some(call.id.as_str()) == handoff.execution_call)?;
    let status = execution
        .tool_ok
        .as_ref()
        .filter(|_| execution.tool_error.is_none())?;
    let [result] = execution.tool_results.as_slice() else {
        return None;
    };
    let delivery = delivered(&execution.id)?;
    if delivery["response"] != "text_reply" || !delivery["history_match"].is_null() {
        return None;
    }
    let reply = run.calls.iter().find(|call| delivery["call"] == call.id)?;
    let [output] = reply.decisions.as_slice() else {
        return None;
    };
    let end = time(reply.ended_at.as_deref())?;
    if reply.inference_error.is_some()
        || reply.completed_choice.as_ref()?.reason != "stop"
        || output.outcome.as_str()? != application_reply.text
        || run.calls.iter().any(|call| {
            call.id != reply.id && time(call.ended_at.as_deref()).is_none_or(|other| other >= end)
        })
    {
        return None;
    }
    Some(
        json!({"execution":{"call":execution.id,"status_evidence":status,
                              "result_evidence":result.evidence,"arguments":handoff.execution},
                "delivery":delivery,"application_reply":application_reply.evidence}),
    )
}

pub(super) fn findings(
    run: &Run,
    recorded: Option<&StoredTrace>,
    whole_trace: bool,
) -> Vec<Observation> {
    let nested = returned_errors(run);
    if nested.is_empty() && !run.calls.iter().any(|call| call.tool_error.is_some()) {
        return Vec::new();
    }
    // An invocation ID reused by any execution in the trace cannot identify a handoff.
    let mut executions = BTreeMap::new();
    for call in &run.calls {
        for result in &call.tool_results {
            if matches!(
                result.evidence.field.as_str(),
                "gen_ai.tool.call.id" | "gen_ai.tool.call.result" | "tool.id" | "output.value"
            ) && !result.tool_call_id.is_empty()
            {
                executions
                    .entry(result.tool_call_id.as_str())
                    .and_modify(|v| *v = None)
                    .or_insert(Some(call));
            }
        }
    }
    let mut contracts = contract::failures(run, &executions);
    let mut followups = BTreeMap::new();
    if executions
        .values()
        .flatten()
        .any(|c| c.tool_error.is_some() || nested.contains_key(c.id.as_str()))
    {
        let proposals = history::index(run);
        for request in &run.calls {
            if let Some((execution, started, detail)) =
                delivery(run, request, &executions, &proposals, recorded)
            {
                let key = (started, &request.id);
                if followups.get(execution).is_none_or(|(seen, _)| key < *seen) {
                    followups.insert(execution, (key, detail));
                }
            }
        }
    }
    let application_reply = if whole_trace
        && run.calls.len() <= 64
        && followups
            .values()
            .any(|(_, detail)| detail["response"] == "tool_proposal")
    {
        recorded
            .and_then(|capture| capture.workflow_boundary(run))
            .and_then(|boundary| boundary.response.filter(|_| boundary.error.is_none()))
    } else {
        None
    };
    let propagated: BTreeMap<_, _> = run
        .spans
        .iter()
        .filter_map(|span| Some((span.id.as_str(), span.propagated_exception.as_ref()?)))
        .collect();
    let mut input_changes = BTreeMap::new();
    if run.calls.len() <= 64
        && executions
            .values()
            .flatten()
            .any(|c| c.tool_error.is_some())
    {
        for request in &run.calls {
            let [proposal] = request.decisions.as_slice() else {
                continue;
            };
            if proposal.kind != "tool_call" {
                continue;
            }
            let Some(execution) = proposal
                .tool_call_id
                .as_deref()
                .and_then(|id| executions.get(id).copied().flatten())
                .filter(|c| c.tool_error.is_some())
            else {
                continue;
            };
            let executed_arguments = a2context::tool_arguments::handoffs(run, request)
                .into_iter()
                .find(|handoff| {
                    handoff.execution_call == Some(execution.id.as_str())
                        && handoff.status == a2context::tool_arguments::ArgumentStatus::Matched
                })
                .and_then(|handoff| handoff.execution);
            if let Some(arguments) = executed_arguments {
                if let Some(mut change) =
                    super::tool_handoffs::changed_result(run, request, proposal)
                {
                    change["executed_arguments"] = json!(arguments);
                    input_changes.insert(execution.id.as_str(), change);
                }
            }
        }
    }
    run.calls
        .iter()
        .filter_map(|call| {
            let status = call.tool_error.as_ref();
            let name = tool(call).filter(|name| *name != "Tool execution");
            if status.is_none() && !nested.contains_key(call.id.as_str()) {
                return None;
            }
            let response = followups.get(call.id.as_str()).map(|(_, detail)| detail);
            let outcome = response
                .as_ref()
                .and_then(|r| r["response"].as_str())
                .unwrap_or("unobserved");
            if status.is_none() {
                let errors = nested.get(call.id.as_str())?;
                let following = response?;
                let witness = if errors.values().any(|e| e["match"] == "exception_message") {
                    "returned-exception-message-v1"
                } else {
                    "returned-child-error-v1"
                };
                return Some(occurrence("tool_error", json!([witness,run.source,run.organization_id,
                    name,errors.keys().collect::<Vec<_>>(),following["response"]]),call,
                    json!({"tool":name,"child_errors":errors.values().collect::<Vec<_>>(),"following":following,"sources":[]})));
            }
            if let Some(path) = propagated.get(call.id.as_str()) {
                return Some(occurrence("tool_error", json!(["propagated-exception-v1", run.source,
                    run.organization_id, name, path.kind, path.stage_name, path.finish_reason.as_deref() == Some("length")]), call,
                    json!({"tool":name,"status_evidence":status,"following":response,"propagation":path,"sources":[]})));
            }
            if let Some(change) = input_changes.remove(call.id.as_str()) {
                return Some(occurrence("tool_error", json!(["changed-tool-result-v1", run.source,
                    run.organization_id, name, change["receipt"]["tool"], change["field"]["field"],
                    change["field"]["argument"]]), call,
                    json!({"tool":name,"status_evidence":status,"following":response,"result_change":change,
                        "sources":[]})));
            }
            if let Some((schema_key, kind, comparison)) = contracts.remove(call.id.as_str()) {
                let key = if kind == "undeclared_arguments" {
                    json!(["tool-error-undeclared-v1",run.source,run.organization_id,name,schema_key])
                } else {
                    json!(["tool-error-contract-v1",run.source,run.organization_id,name,outcome,schema_key])
                };
                let mut detail = json!({"tool":name,"status_evidence":status,"following":response,"sources":[]});
                detail[kind] = comparison;
                return Some(occurrence("tool_error", key, call, detail));
            }
            let mut detail = json!({"tool":name,"status_evidence":status,"following":response,"sources":[]});
            if let Some(completed) = application_reply.as_ref().and_then(|reply| {
                recovery(run, response, reply, |id| followups.get(id).map(|(_, detail)| detail.clone()))
            }) {
                detail["recovery"] = completed;
            }
            if let Some((name, reported)) = name.zip(call.tool_error_type.as_ref()) {
                detail["reported_error"] = json!(reported);
                return Some(occurrence("tool_error",json!(["reported-tool-error-v1",run.source,
                    run.organization_id,name,reported.name]),call,detail));
            }
            let previous_group =
                digest(json!(["tool-error-v1",run.source,run.organization_id,name,outcome]).to_string());
            detail["previous_group"] = previous_group.into();
            if let [result] = call.tool_results.as_slice() {
                if result.outcome.is_some() && !result.tool_call_id.is_empty() {
                    detail["returned_result"] =
                        json!({"invocation":result.tool_call_id,"evidence":result.evidence});
                }
            }
            Some(occurrence(
                "tool_error",
                json!(["tool-error-v2",run.source,run.organization_id,name]),
                call,
                detail,
            ))
        })
        .collect()
}
