//! Compare two linked tool results inside the request the model actually received.
use super::conversation::excerpt;
use super::findings::{digest, occurrence, Observation};
use a2context::{tool_contract::arguments, Call, Run};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MAX_REQUEST_BYTES: usize = 128 * 1024;
const MAX_MESSAGES: usize = 128;

struct Attempt<'a> {
    name: &'a str,
    args: Value,
    args_pointer: String,
    invoked_index: usize,
    result: &'a str,
    result_index: usize,
    invocation: &'a str,
}

impl Attempt<'_> {
    fn receipt(&self) -> Value {
        json!({
            "invocation": self.invocation,
            "arguments_pointer": self.args_pointer,
            "result_pointer": format!("/messages/{}/content", self.result_index)
        })
    }

    fn error_message(&self) -> Option<&str> {
        self.result.strip_prefix("Error:").or_else(|| {
            self.result
                .strip_prefix("Error executing tool ")?
                .strip_prefix(self.name)?
                .strip_prefix(':')
        })
    }

    fn explicit_error(&self) -> bool {
        self.result.len() <= 512 && self.error_message().is_some_and(|s| !s.trim().is_empty())
    }
}

// Require distinct invocation IDs, a single later result for each and an unambiguous
// history. An unresolved call could have already changed the state of this tool.
fn history(messages: &[Value]) -> Option<Vec<Attempt<'_>>> {
    let mut invoked = BTreeMap::new();
    let mut attempts = Vec::new();
    for (i, message) in messages.iter().enumerate() {
        match message["role"].as_str()? {
            "assistant" if !message["tool_calls"].is_null() => {
                for (j, tool) in message["tool_calls"].as_array()?.iter().enumerate() {
                    let id = tool["id"].as_str()?;
                    let function = &tool["function"];
                    let name = function["name"].as_str()?;
                    let args = arguments(&function["arguments"])?;
                    if id.is_empty()
                        || name.is_empty()
                        || tool["type"] != "function"
                        || !args.is_object()
                    {
                        return None;
                    }
                    let entry = (
                        i,
                        name,
                        args.into_owned(),
                        format!("/messages/{i}/tool_calls/{j}/function/arguments"),
                    );
                    if invoked.insert(id, Some(entry)).is_some() {
                        return None;
                    }
                }
            }
            "tool" => {
                let id = message["tool_call_id"].as_str()?;
                let (invoked_index, name, args, args_pointer) = invoked.get_mut(id)?.take()?;
                attempts.push(Attempt {
                    invoked_index,
                    name,
                    args,
                    args_pointer,
                    result: message["content"].as_str()?,
                    result_index: i,
                    invocation: id,
                });
            }
            "assistant" if !message["function_call"].is_null() => return None,
            "assistant" | "developer" | "system" | "user" => (),
            _ => return None,
        }
    }
    invoked.values().all(Option::is_none).then_some(attempts)
}

/// The proposal can still succeed. This witness describes only the earlier result.
pub(super) fn previous_error(body: &Value, tool: &str, proposed: &Value) -> Option<Value> {
    let messages = body["messages"].as_array()?;
    if messages.is_empty()
        || messages.len() > MAX_MESSAGES
        || !body["previous_response_id"].is_null()
        || !body["conversation"].is_null()
    {
        return None;
    }
    let encoded = body.to_string();
    let proposed = arguments(proposed)?;
    if !proposed.is_object()
        || proposed.to_string().contains("__REDACTED__")
        || encoded.len() > MAX_REQUEST_BYTES
        || encoded.contains("__REDACTED__")
    {
        return None;
    }
    let attempts = history(messages)?;
    let prior = attempts
        .iter()
        .rfind(|a| a.name == tool && a.args == *proposed);
    match prior {
        Some(prior) if prior.explicit_error() => {
            Some(json!({"status":"previous_error","result":prior.result,
            "earlier":prior.receipt(),"user_messages_since":messages[prior.result_index+1..].iter().filter(|m|m["role"]=="user").count()}))
        }
        Some(prior) if prior.error_message().is_some() => None,
        _ => Some(json!({"status":"no_matching_error_text"})),
    }
}

pub(super) fn finding(run: &Run, call: &Call) -> Option<Observation> {
    let request = call.recorded_request.as_ref()?;
    if request.body.len() > MAX_REQUEST_BYTES
        || !(request.body.contains("Error:") || request.body.contains("Error executing tool "))
        || request.body.contains("__REDACTED__")
    {
        return None;
    }
    let body: Value = serde_json::from_str(&request.body).ok()?;
    let messages = body["messages"].as_array()?;
    if !(4..=MAX_MESSAGES).contains(&messages.len()) || messages.last()?["role"] != "tool" {
        return None;
    }
    let attempts = history(messages)?;
    let (last, earlier) = attempts.split_last()?;
    if !last.explicit_error() {
        return None;
    }
    let previous = earlier
        .iter()
        .rfind(|a| a.name == last.name && a.args == last.args)?;
    if previous.result_index >= last.invoked_index
        || previous.result != last.result
        || last.args.to_string().len() > 2048
    {
        return None;
    }
    let between = &messages[previous.result_index + 1..last.result_index];
    let last_user = between.iter().rposition(|m| m["role"] == "user").map(|i| {
        let index = previous.result_index + 1 + i;
        json!({
            "pointer": format!("/messages/{index}/content"),
            "text": between[i]["content"].as_str().map(excerpt)
        })
    });
    let following = match call.decisions.as_slice() {
        [decision] if matches!(decision.kind.as_str(), "tool_call" | "model_output") => {
            Some(json!({
                "kind": decision.kind,
                "label": decision.label,
                "text": decision.outcome.as_str().map(excerpt),
                "evidence": decision.evidence
            }))
        }
        _ => None,
    };
    Some(occurrence(
        "repeated_tool_error",
        json!([
            "repeated-tool-error-v1",
            run.source,
            run.organization_id,
            call.model,
            last.name,
            digest(last.result)
        ]),
        call,
        json!({
            "tool": last.name,
            "arguments": last.args,
            "result": last.result,
            "earlier": previous.receipt(),
            "latest": last.receipt(),
            "user_messages_between": between.iter().filter(|m| m["role"] == "user").count(),
            "tool_results_between": between.iter().filter(|m| m["role"] == "tool").count(),
            "last_user": last_user,
            "following": following,
            "request_evidence": request.evidence,
            "sources": []
        }),
    ))
}

/// Recover the actual proposing request before offering any edit to its contents.
pub(super) fn recorded_plan(run: &Run, call_id: &str) -> Option<Value> {
    let received = run.calls.iter().find(|c| c.id == call_id)?;
    let issue = finding(run, received)?;
    let id = issue.detail["latest"]["invocation"].as_str()?;
    let mut proposals = run
        .calls
        .iter()
        .flat_map(|call| call.decisions.iter().map(move |d| (call, d)))
        .filter(|(_, d)| d.kind == "tool_call" && d.tool_call_id.as_deref() == Some(id));
    let (origin, decision) = proposals.next()?;
    if proposals.next().is_some()
        || origin.decisions.len() != 1
        || origin.id == received.id
        || decision.label != issue.detail["tool"].as_str()?
        || *arguments(&decision.outcome)? != issue.detail["arguments"]
    {
        return None;
    }
    let completed = super::tool_handoffs::timestamp(origin.ended_at.as_deref())?;
    if completed > super::tool_handoffs::timestamp(received.started_at.as_deref())? {
        return None;
    }
    let request = &origin.recorded_request.as_ref()?.body;
    if request.len() > MAX_REQUEST_BYTES {
        return None;
    }
    let original: Value = serde_json::from_str(request).ok()?;
    let later: Value = serde_json::from_str(&received.recorded_request.as_ref()?.body).ok()?;
    let messages = later["messages"].as_array()?;
    let index = messages.iter().position(|m| {
        m["role"] == "assistant"
            && m["tool_calls"]
                .as_array()
                .is_some_and(|calls| calls.iter().any(|tool| tool["id"] == id))
    })?;
    if original["messages"].as_array()?.as_slice() != &messages[..index] {
        return None;
    }
    let prior = previous_error(&original, &decision.label, &decision.outcome)?;
    super::tool_proposal::retry_source_plan(&original, &decision.label, &decision.outcome, &prior)
}
