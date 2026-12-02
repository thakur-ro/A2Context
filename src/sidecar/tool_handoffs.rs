use a2context::{Call, Evidence, Run, ToolResult};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

mod rendered;
pub(super) use rendered::rendered_by;

#[derive(Serialize)]
pub(super) struct InputResult<'a> {
    context: &'a str,
    invocation: &'a str,
    execution: Option<&'a str>,
    tool: Option<&'a str>,
    exact_payload_match: Option<bool>,
}

type ExecutionResults<'a> = BTreeMap<&'a str, Option<(&'a Call, &'a ToolResult, &'a str)>>;

fn execution_results<'a>(run: &'a Run, request: &Call) -> ExecutionResults<'a> {
    let mut executions: BTreeMap<&str, Option<(&Call, &ToolResult, &str)>> = BTreeMap::new();
    for call in run.calls.iter().filter(|call| {
        call.id != request.id
            && run.conversation_scope(&call.id) == run.conversation_scope(&request.id)
    }) {
        for result in &call.tool_results {
            let mut decisions = call.decisions.iter().filter(|decision| {
                decision.kind == "tool_execution"
                    && decision.evidence.span_id == result.evidence.span_id
            });
            if let Some(decision) = decisions.next().filter(|_| decisions.next().is_none()) {
                executions
                    .entry(&result.tool_call_id)
                    .and_modify(|previous| *previous = None)
                    .or_insert(Some((call, result, &decision.label)));
            }
        }
    }

    executions
}

pub(super) fn received_by<'a>(run: &'a Run, request: &'a Call) -> Vec<InputResult<'a>> {
    let started = timestamp(request.started_at.as_deref());
    let executions = execution_results(run, request);
    request
        .tool_results
        .iter()
        .filter_map(|result| {
            let context = request
                .context
                .iter()
                .find(|item| item.evidence == result.evidence)?;
            let execution = executions
                .get(result.tool_call_id.as_str())
                .copied()
                .flatten()
                .filter(|(call, _, _)| {
                    timestamp(call.ended_at.as_deref())
                        .zip(started)
                        .is_some_and(|(end, start)| end <= start)
                });
            Some(InputResult {
                context: &context.id,
                invocation: &result.tool_call_id,
                execution: execution.map(|(call, _, _)| call.id.as_str()),
                tool: execution.map(|(_, _, tool)| tool),
                exact_payload_match: execution.and_then(|(_, source, _)| {
                    let returned = source.outcome.as_ref().filter(|value| !value.is_null())?;
                    let received = result.outcome.as_ref().filter(|value| !value.is_null())?;
                    Some(returned == received)
                }),
            })
        })
        .collect()
}

#[derive(Serialize)]
pub(super) struct NativeResult<'a> {
    call: &'a str,
    execution: &'a str,
    invocation: &'a str,
    tool: &'a str,
    execution_evidence: &'a Evidence,
    request_evidence: &'a Evidence,
    received: NativeLocation,
}

#[derive(Serialize)]
struct NativeLocation {
    pointer: String,
}

pub(super) fn native_by<'a>(run: &'a Run, request: &'a Call) -> Vec<NativeResult<'a>> {
    native_receipts(run, request, |receipt, _, before, received| {
        (before == received).then_some(receipt)
    })
}

pub(super) fn changed_result(
    run: &Run,
    request: &Call,
    proposal: &a2context::Decision,
) -> Option<Value> {
    let original_request = &request.recorded_request.as_ref()?.body;
    let mut matches = native_receipts(run, request, |receipt, execution, before, received| {
        if before == received || execution.tool_error.is_some() {
            return None;
        }
        let change = a2context::tool_arguments::matching_changed_result_field(
            before,
            original_request,
            &receipt.received.pointer,
            &proposal.outcome,
        )?;
        Some(json!({"receipt":receipt,"field":change,"proposal":proposal.evidence}))
    })
    .into_iter();
    let result = matches.next()?;
    matches.next().is_none().then_some(result)
}

fn native_receipts<'a, T>(
    run: &'a Run,
    request: &'a Call,
    mut compare: impl FnMut(NativeResult<'a>, &'a Call, &Value, &Value) -> Option<T>,
) -> Vec<T> {
    let Some(captured) = request
        .recorded_request
        .as_ref()
        .filter(|v| v.body.len() <= 512 * 1024)
    else {
        return Vec::new();
    };
    let (Ok(body), Some(start)) = (
        serde_json::from_str::<Value>(&captured.body),
        timestamp(request.started_at.as_deref()),
    ) else {
        return Vec::new();
    };
    let (items, array, transport, role, id, value) = match (body.get("messages"), body.get("input"))
    {
        (Some(Value::Array(items)), None) => {
            (items, "messages", "role", "tool", "tool_call_id", "content")
        }
        (None, Some(Value::Array(items))) => (
            items,
            "input",
            "type",
            "function_call_output",
            "call_id",
            "output",
        ),
        _ => return Vec::new(),
    };
    if items.len() > 64 {
        return Vec::new();
    }
    let mut inputs = BTreeMap::new();
    for (index, item) in items
        .iter()
        .enumerate()
        .filter(|(_, item)| item[transport] == role)
    {
        if let Some(invocation) = item[id].as_str().filter(|s| !s.is_empty()) {
            inputs
                .entry(invocation)
                .and_modify(|v| *v = None)
                .or_insert(Some((index, item)));
        }
    }
    execution_results(run, request)
        .into_iter()
        .filter_map(|(id, execution)| {
            let (call, result, tool) = execution?;
            let (index, item) = inputs.get(id)?.as_ref()?;
            let input = item.get(value)?;
            let returned = result.outcome.as_ref()?;
            let (begin, end) = (
                timestamp(call.started_at.as_deref())?,
                timestamp(call.ended_at.as_deref())?,
            );
            if begin > end
                || end > start
                || returned.is_null()
                || returned.as_str() == Some("__REDACTED__")
            {
                return None;
            }
            compare(
                NativeResult {
                    call: &request.id,
                    execution: &call.id,
                    invocation: id,
                    tool,
                    execution_evidence: &result.evidence,
                    request_evidence: &captured.evidence,
                    received: NativeLocation {
                        pointer: format!("/{array}/{index}/{value}"),
                    },
                },
                call,
                returned,
                input,
            )
        })
        .collect()
}

pub(super) fn witnessed_executions<'a>(run: &'a Run, request: &'a Call) -> BTreeSet<&'a str> {
    native_by(run, request)
        .into_iter()
        .map(|receipt| receipt.execution)
        .chain(
            rendered_by(run, request)
                .into_iter()
                .map(|receipt| receipt.execution),
        )
        .collect()
}

pub(super) fn last_recorded_receipt(
    run: &Run,
    request: &Call,
    messages: &[Value],
) -> Option<Value> {
    let started = timestamp(request.started_at.as_deref())?;
    let executions = execution_results(run, request);
    messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| {
            if message["role"] != "tool" {
                return None;
            }
            let invocation = message["tool_call_id"].as_str()?;
            let (call, result, tool) = executions.get(invocation).copied().flatten()?;
            let content = message.get("content").filter(|value| !value.is_null())?;
            if call.tool_error.is_some()
                || timestamp(call.ended_at.as_deref())? > started
                || result.outcome.as_ref() != Some(content)
                || messages
                    .iter()
                    .filter(|other| other["role"] == "tool" && other["tool_call_id"] == invocation)
                    .count()
                    != 1
            {
                return None;
            }
            Some(json!({
                "tool":tool,"execution":call.id,"execution_evidence":result.evidence,
                "request_pointer":format!("/messages/{index}/content")
            }))
        })
}

pub(super) fn reference_tools(run: &Run, lookup: &str) -> Vec<Value> {
    run.calls
        .iter()
        .rev()
        .filter(|call| call.decisions.iter().any(|decision| decision.kind == "tool_call"))
        .take(4)
        .filter_map(|call| {
            let capture = call.recorded_request.as_ref().filter(|r| r.body.len() <= 512 * 1024)?;
            let request: Value = serde_json::from_str(&capture.body).ok()?;
            let mut tools = request["tools"].as_array()?.iter().enumerate().filter(|(_, tool)| {
                tool["type"] == "function" && tool["function"]["name"] == lookup
            });
            let (index, tool) = tools.next()?;
            if tools.next().is_some() {
                return None;
            }
            let (message_index, message) = request["messages"].as_array()?.iter().enumerate().rev()
                .find(|(_, message)| message["role"] == "user")?;
            let task = message["content"].as_str().filter(|text| !text.is_empty() && text.len() <= 2400)?;
            let description: String = tool["function"]["description"].as_str().unwrap_or_default()
                .chars().take(400).collect();
            Some(json!({"call":call.id,"description":description,"task":task,"evidence":capture.evidence,
                "task_pointer":format!("/messages/{message_index}/content"),"tool_pointer":format!("/tools/{index}/function")}))
        })
        .collect()
}

pub(super) fn timestamp(value: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value?, &Rfc3339).ok()
}
