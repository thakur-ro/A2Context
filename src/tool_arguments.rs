//! Compare captured proposals with the parameters recorded at tool execution.

use crate::{
    conflict_query::timestamp, record_fields::Fields, Call, Decision, Evidence, Run, ToolBinding,
};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use std::collections::BTreeSet;

/// The evidence available for one proposal-to-execution argument comparison.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgumentStatus {
    Matched,
    Changed,
    InvocationUnobserved,
    ExecutionUnobserved,
    AmbiguousLink,
    ArgumentsUnavailable,
}

/// Locations and changed top-level JSON pointers for a captured tool invocation.
#[derive(Debug, Serialize)]
pub struct ArgumentHandoff<'a> {
    pub invocation: Option<&'a str>,
    pub tool: &'a str,
    pub proposal: &'a Evidence,
    pub execution_call: Option<&'a str>,
    pub execution: Option<&'a Evidence>,
    pub status: ArgumentStatus,
    pub changed_fields: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<&'a ToolBinding>,
}

/// Read comparisons for the proposal call in its captured conversation scope.
pub fn handoffs<'a>(run: &'a Run, call: &'a Call) -> Vec<ArgumentHandoff<'a>> {
    call.decisions
        .iter()
        .filter(|d| d.kind == "tool_call")
        .map(|proposal| {
            let mut row = ArgumentHandoff {
                invocation: proposal.tool_call_id.as_deref(),
                tool: &proposal.label,
                proposal: &proposal.evidence,
                execution_call: None,
                execution: None,
                status: ArgumentStatus::InvocationUnobserved,
                changed_fields: Vec::new(),
                binding: None,
            };
            let Some(invocation) = row.invocation else {
                return row;
            };
            let execution = match linked_execution(run, call, proposal, invocation) {
                Ok(execution) => execution,
                Err(status) => {
                    row.status = status;
                    return row;
                }
            };
            row.execution_call = Some(&execution.id);
            row.status = ArgumentStatus::ArgumentsUnavailable;
            let Some(args) = &execution.executed_tool_arguments else {
                return row;
            };
            row.execution = Some(&args.evidence);
            if let (Some(before), Some(after)) = (object(&proposal.outcome), object(&args.value)) {
                let keys: BTreeSet<_> = before.keys().chain(after.keys()).collect();
                row.changed_fields = keys
                    .into_iter()
                    .filter(|key| before.get(*key) != after.get(*key))
                    .map(|key| format!("/{}", key.replace('~', "~0").replace('/', "~1")))
                    .collect();
                row.status = if row.changed_fields.is_empty() {
                    row.binding = execution.tool_binding.as_ref().filter(|receipt| {
                        execution.tool_error.is_none()
                            && receipt.evidence.span_id == execution.span_id
                            && receipt.evidence.field == "a2context.tool.binding"
                            && receipt.ignored.iter().all(|name| after.contains_key(name))
                            && after.keys().all(|name| {
                                receipt.received.contains(name) || receipt.ignored.contains(name)
                            })
                    });
                    ArgumentStatus::Matched
                } else {
                    ArgumentStatus::Changed
                };
            }
            row
        })
        .collect()
}

pub(crate) fn binding(raw: &str, evidence: Evidence) -> Option<ToolBinding> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Receipt {
        version: u8,
        received: Vec<String>,
        ignored: Vec<String>,
    }

    if raw.len() > 8192 {
        return None;
    }
    let Receipt {
        version,
        received,
        ignored,
    } = serde_json::from_str(raw).ok()?;
    let fields = received.iter().chain(&ignored);
    if version != 1
        || fields.clone().count() > 64
        || fields
            .clone()
            .any(|name| name.is_empty() || name.len() > 128 || name.chars().any(char::is_control))
        || fields.collect::<BTreeSet<_>>().len() != received.len() + ignored.len()
    {
        return None;
    }
    Some(ToolBinding {
        received,
        ignored,
        evidence,
    })
}

fn linked_execution<'a>(
    run: &'a Run,
    call: &'a Call,
    proposal: &Decision,
    invocation: &str,
) -> Result<&'a Call, ArgumentStatus> {
    let scope = run.conversation_scope(&call.id);
    let scoped = || {
        run.calls
            .iter()
            .filter(|other| run.conversation_scope(&other.id) == scope)
    };
    let proposals = scoped()
        .flat_map(|span| &span.decisions)
        .filter(|p| p.kind == "tool_call" && p.tool_call_id.as_deref() == Some(invocation));
    if proposals.take(2).count() != 1 {
        return Err(ArgumentStatus::AmbiguousLink);
    }
    let mut executions = scoped().flat_map(|span| {
        span.tool_results.iter().filter_map(move |result| {
            (result.tool_call_id == invocation
                && result.evidence.message_index.is_none()
                && result.evidence.span_id == span.span_id
                && span.decisions.iter().any(|d| d.kind == "tool_execution"))
            .then_some(span)
        })
    });
    let execution = executions
        .next()
        .ok_or(ArgumentStatus::ExecutionUnobserved)?;
    if executions.next().is_some() || !link_verified(call, proposal, execution) {
        return Err(ArgumentStatus::AmbiguousLink);
    }
    Ok(execution)
}

fn link_verified(call: &Call, proposal: &Decision, execution: &Call) -> bool {
    if call.id == execution.id
        || call.span_id.is_none()
        || execution.span_id.is_none()
        || proposal.evidence.span_id != call.span_id
    {
        return false;
    }
    let mut decisions = execution
        .decisions
        .iter()
        .filter(|d| d.kind == "tool_execution");
    let Some(operation) = decisions.next() else {
        return false;
    };
    if decisions.next().is_some()
        || operation.evidence.span_id != execution.span_id
        || operation.label != proposal.label
        || execution
            .executed_tool_arguments
            .as_ref()
            .is_some_and(|a| a.evidence.span_id != execution.span_id)
    {
        return false;
    }
    let proposed = call
        .ended_at
        .as_deref()
        .and_then(|value| timestamp(value).ok());
    let started = execution
        .started_at
        .as_deref()
        .and_then(|value| timestamp(value).ok());
    let ended = execution
        .ended_at
        .as_deref()
        .and_then(|value| timestamp(value).ok());
    matches!((proposed, started, ended), (Some(p), Some(s), Some(e)) if p <= s && s <= e)
}

fn object(value: &Value) -> Option<serde_json::Map<String, Value>> {
    let value = match value {
        Value::Object(map) => return Some(map.clone()),
        Value::String(text) if text.len() <= 65_536 => {
            let raw: &RawValue = serde_json::from_str(text).ok()?;
            unique(raw, 0)?;
            serde_json::from_str(text).ok()?
        }
        _ => return None,
    };
    Some(value)
}

/// Locate one replaced result field whose new value occurs once in the next arguments.
pub fn matching_changed_result_field(
    before: &Value,
    request: &str,
    received_pointer: &str,
    arguments: &Value,
) -> Option<Value> {
    let before = object(before)?;
    let captured = crate::record_fields::at(request, received_pointer)?;
    unique(captured, 0)?;
    let received = object(&serde_json::from_str(captured.get()).ok()?)?;
    let arguments = object(arguments)?;
    if before.len() != received.len() || before.keys().any(|key| !received.contains_key(key)) {
        return None;
    }
    let number = |value: &Value| {
        let raw = RawValue::from_string(value.as_number()?.to_string()).ok()?;
        crate::scoped_observation::Decimal::parse(&raw)?
    };
    let equal =
        |a: &Value, b: &Value| a == b || number(a).zip(number(b)).is_some_and(|(a, b)| a == b);
    let mut changes = before
        .iter()
        .filter(|(key, value)| !equal(value, &received[*key]));
    let (field, original) = changes.next()?;
    let replacement = &received[field];
    let bounded = |value: &Value| {
        number(value).is_some()
            || value.as_str().is_some_and(|text| {
                !text.trim().is_empty() && text.len() <= 256 && !text.contains("__REDACTED__")
            })
    };
    if changes.next().is_some() || !bounded(original) || !bounded(replacement) {
        return None;
    }
    let mut matches = arguments
        .iter()
        .filter(|(_, value)| equal(value, replacement));
    let (argument, _) = matches.next()?;
    let pointer = |key: &str| format!("/{}", key.replace('~', "~0").replace('/', "~1"));
    matches.next().is_none().then(|| serde_json::json!({
        "field":pointer(field),"original":original,"received":replacement,"argument":pointer(argument)
    }))
}

fn unique(raw: &RawValue, depth: usize) -> Option<()> {
    if depth >= 64 {
        return None;
    }
    match raw.get().trim_start().as_bytes().first()? {
        b'{' => {
            let Fields(fields) = serde_json::from_str(raw.get()).ok()?;
            fields
                .into_iter()
                .try_for_each(|(_, v)| unique(v, depth + 1))
        }
        b'[' => {
            let fields: Vec<&RawValue> = serde_json::from_str(raw.get()).ok()?;
            fields.into_iter().try_for_each(|v| unique(v, depth + 1))
        }
        _ => Some(()),
    }
}
