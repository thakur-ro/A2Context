//! Match a prior proposal when an exporter and a later request use different invocation IDs.
use super::{time, Call, Run, Value};
use serde_json::json;
use std::collections::BTreeMap;

pub(super) struct Proposal<'a> {
    pub call: &'a Call,
    pub id: &'a str,
    pub decision: &'a str,
}

type Index<'a> = BTreeMap<String, Option<Proposal<'a>>>;

fn key(messages: &[Value], name: &str, arguments: &Value) -> Option<String> {
    // Preserve the exact arguments, including a provider's serialized JSON string.
    let bytes = serde_json::to_vec(&(messages, name, arguments)).ok()?;
    Some(super::super::findings::digest(bytes))
}

pub(super) fn index(run: &Run) -> Index<'_> {
    let mut counts = BTreeMap::new();
    for decision in run
        .calls
        .iter()
        .flat_map(|c| &c.decisions)
        .filter(|d| d.kind == "tool_call")
    {
        if let Some(id) = decision.tool_call_id.as_deref() {
            *counts.entry(id).or_insert(0usize) += 1;
        }
    }
    let mut proposals = BTreeMap::new();
    for call in &run.calls {
        let [decision] = call.decisions.as_slice() else {
            continue;
        };
        let Some(id) = decision.tool_call_id.as_deref() else {
            continue;
        };
        if decision.kind != "tool_call" || id.is_empty() {
            continue;
        }
        let Some(body) = call
            .recorded_request
            .as_ref()
            .and_then(|r| serde_json::from_str::<Value>(&r.body).ok())
        else {
            continue;
        };
        let Some(messages) = body["messages"].as_array() else {
            continue;
        };
        if body.get("n").is_some_and(|n| n != 1) {
            continue;
        }
        if let Some(key) = key(messages, &decision.label, &decision.outcome) {
            proposals
                .entry(key)
                .and_modify(|p| *p = None)
                .or_insert_with(|| {
                    (counts.get(id) == Some(&1)).then_some(Proposal {
                        call,
                        id,
                        decision: &decision.id,
                    })
                });
        }
    }
    proposals
}

pub(super) fn resolve<'a>(
    history: &[Value],
    invocation: &Value,
    proposals: &Index<'a>,
    executions: &BTreeMap<&str, Option<&'a Call>>,
) -> Option<(&'a Call, Value)> {
    let (assistant, prefix) = history.split_last()?;
    let [only] = assistant["tool_calls"].as_array()?.as_slice() else {
        return None;
    };
    if only != invocation
        || assistant["role"] != "assistant"
        || !(assistant["content"].is_null() || assistant["content"] == "")
    {
        return None;
    }
    let function = &invocation["function"];
    let key = key(
        prefix,
        function["name"].as_str()?,
        function.get("arguments")?,
    )?;
    let origin = proposals.get(&key)?.as_ref()?;
    let tool = executions.get(origin.id).copied().flatten()?;
    if time(origin.call.ended_at.as_deref())? > time(tool.started_at.as_deref())? {
        return None;
    }
    Some((
        tool,
        json!({"proposal_call":origin.call.id,"proposal_decision":origin.decision,"execution_invocation":origin.id}),
    ))
}
