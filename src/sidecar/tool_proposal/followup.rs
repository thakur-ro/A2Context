//! Compare a missing field with a later proposal under the same reported tool schema.
use super::{arguments, digest, visit_proposals, Call, Decision, Observation, Run, Value};
use crate::sidecar::tool_handoffs::timestamp;
use a2context::tool_arguments::{handoffs, ArgumentStatus};
use serde_json::json;
use std::collections::BTreeMap;
use time::OffsetDateTime;

struct Example<'a> {
    start: OffsetDateTime,
    call: &'a Call,
    proposal: &'a Decision,
    definition: a2context::Evidence,
    schema_pointer: String,
}

pub(in crate::sidecar) fn attach(run: &Run, observations: &mut [Observation]) {
    attach_failures(run, observations);
    let mut wanted = BTreeMap::<(String, String), BTreeMap<String, Vec<Example>>>::new();
    for issue in observations
        .iter()
        .filter(|i| i.kind == "missing_tool_argument")
    {
        let d = &issue.detail;
        if let (Some(tool), Some(hash), Some(path)) = (
            d["tool"].as_str(),
            d["schema_sha256"].as_str(),
            d["check"]["argument_pointer"].as_str(),
        ) {
            wanted
                .entry((tool.into(), hash.into()))
                .or_default()
                .entry(path.into())
                .or_default();
        }
    }
    if wanted.is_empty() {
        return;
    }
    for call in &run.calls {
        let Some(start) = timestamp(call.started_at.as_deref()) else {
            continue;
        };
        visit_proposals(call, |proposal, catalog, definition, _| {
            let Some((schema, pointer)) = catalog.schema(&proposal.label) else {
                return;
            };
            let Some(paths) = wanted.get_mut(&(proposal.label.clone(), digest(schema.to_string())))
            else {
                return;
            };
            let Some(args) = arguments(&proposal.outcome) else {
                return;
            };
            for (path, examples) in paths {
                if args
                    .pointer(path)
                    .is_some_and(|v| !v.is_null() && v != "__REDACTED__")
                {
                    examples.push(Example {
                        start,
                        call,
                        proposal,
                        definition: definition.clone(),
                        schema_pointer: pointer.into(),
                    });
                }
            }
        });
    }
    for examples in wanted.values_mut().flat_map(|paths| paths.values_mut()) {
        examples.sort_by(|a, b| {
            (a.start, &a.call.id, &a.proposal.id).cmp(&(b.start, &b.call.id, &b.proposal.id))
        });
    }
    let by_id: BTreeMap<_, _> = run.calls.iter().map(|c| (c.id.as_str(), c)).collect();
    for issue in observations
        .iter_mut()
        .filter(|i| i.kind == "missing_tool_argument")
    {
        let Some(origin) = by_id.get(issue.call_id.as_str()) else {
            continue;
        };
        let (Some(start), Some(end)) = (
            timestamp(origin.started_at.as_deref()),
            timestamp(origin.ended_at.as_deref()),
        ) else {
            continue;
        };
        if start > end {
            continue;
        };
        let Some(trace) = origin.trace_id.as_deref() else {
            continue;
        };
        let d = &issue.detail;
        let (Some(tool), Some(hash), Some(path)) = (
            d["tool"].as_str(),
            d["schema_sha256"].as_str(),
            d["check"]["argument_pointer"].as_str(),
        ) else {
            continue;
        };
        let Some(examples) = wanted
            .get(&(tool.into(), hash.into()))
            .and_then(|paths| paths.get(path))
        else {
            continue;
        };
        let later = &examples[examples.partition_point(|e| e.start < end)..];
        let Some(e) = later.iter().find(|e| {
            e.start > start && e.call.id != origin.id && e.call.trace_id.as_deref() == Some(trace)
        }) else {
            continue;
        };
        issue.detail["later_proposal"] = json!({"call":e.call.id,"decision":e.proposal.id,
            "proposal_evidence":e.proposal.evidence,"definition_evidence":e.definition,"schema_pointer":e.schema_pointer,
            "execution":execution(run,e)});
        issue.action = crate::sidecar::recommendations::action(issue.kind, &issue.detail);
    }
}

fn attach_failures(run: &Run, observations: &mut [Observation]) {
    if run.calls.len() > 64
        || !observations
            .iter()
            .any(|row| matches!(row.kind, "missing_tool_argument" | "tool_argument_bound"))
    {
        return;
    }
    let errors: BTreeMap<_, _> = observations
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            o.kind == "tool_error"
                && o.detail["status_evidence"].is_object()
                && [
                    "propagation",
                    "contract_difference",
                    "undeclared_arguments",
                    "result_change",
                    "child_errors",
                ]
                .iter()
                .all(|key| o.detail.get(*key).is_none())
        })
        .map(|(i, o)| (o.call_id.as_str(), i))
        .collect();
    if errors.is_empty() {
        return;
    }
    let calls: BTreeMap<_, _> = run.calls.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut comparisons = BTreeMap::new();
    let mut links = Vec::new();
    for (index, issue) in observations.iter().enumerate() {
        if !matches!(issue.kind, "missing_tool_argument" | "tool_argument_bound") {
            continue;
        }
        let Some(&call) = calls.get(issue.call_id.as_str()) else {
            continue;
        };
        let Some(proposal) = call
            .decisions
            .iter()
            .find(|d| Some(d.id.as_str()) == issue.detail["decision"].as_str())
        else {
            continue;
        };
        let comparisons = comparisons
            .entry(call.id.as_str())
            .or_insert_with(|| handoffs(run, call));
        let Some((execution, error, executed)) = comparisons.iter().find_map(|row| {
            if row.status != ArgumentStatus::Matched
                || row.proposal != &proposal.evidence
                || row.invocation != proposal.tool_call_id.as_deref()
            {
                return None;
            }
            let execution = row.execution_call?;
            Some((execution, *errors.get(execution)?, row.execution?))
        }) else {
            continue;
        };
        let mut failure = observations[error].detail.clone();
        failure["call"] = json!(execution);
        failure["invocation"] = json!(proposal.tool_call_id);
        failure["executed_arguments"] = json!(executed);
        links.push((index, error, failure));
    }
    for (index, error, failure) in links {
        let issue = &mut observations[index];
        issue.detail["linked_failure"] = failure;
        issue.action = crate::sidecar::recommendations::action(issue.kind, &issue.detail);
        let flag = if issue.kind == "tool_argument_bound" {
            "covered_by_argument_bound"
        } else {
            "covered_by_missing_argument"
        };
        observations[error].detail[flag] = json!(true);
    }
}

fn execution(run: &Run, example: &Example<'_>) -> Option<Value> {
    let id = example
        .proposal
        .tool_call_id
        .as_deref()
        .filter(|id| !id.is_empty())?;
    let trace = example.call.trace_id.as_ref()?;
    let end = timestamp(example.call.ended_at.as_deref())?;
    let calls = run
        .calls
        .iter()
        .filter(|c| c.trace_id.as_ref() == Some(trace));
    // Reused invocation IDs cannot identify which proposal the dispatcher executed.
    if calls
        .clone()
        .flat_map(|c| &c.decisions)
        .filter(|d| d.kind == "tool_call" && d.tool_call_id.as_deref() == Some(id))
        .count()
        != 1
    {
        return None;
    }
    let mut matching = calls.flat_map(|c| {
        c.tool_results
            .iter()
            .filter(move |r| {
                r.tool_call_id == id
                    && matches!(
                        r.evidence.field.as_str(),
                        "gen_ai.tool.call.id"
                            | "gen_ai.tool.call.result"
                            | "tool.id"
                            | "output.value"
                    )
            })
            .map(move |r| (c, r))
    });
    let (c, result) = matching.next()?;
    let mut tools = c.decisions.iter().filter(|d| d.kind == "tool_execution");
    let start = timestamp(c.started_at.as_deref())?;
    if matching.next().is_some()
        || tools.next()?.label != example.proposal.label
        || tools.next().is_some()
        || start < end
        || start <= example.start
        || end < example.start
    {
        return None;
    }
    let (status, anchor) = match (&c.tool_error, &c.tool_ok) {
        (Some(e), None) => ("error", Some(e)),
        (None, Some(e)) => ("ok", Some(e)),
        _ => ("unreported", None),
    };
    Some(
        json!({"call":c.id,"status":status,"status_evidence":anchor,"invocation_evidence":result.evidence}),
    )
}
