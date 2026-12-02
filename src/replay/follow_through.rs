//! Measure how one instruction affects a replay's next tool proposal.

use super::{capture, Case, Intervention, Location, MatchRule, Replay, Trial};
use crate::{Availability, Call, Run};
use serde_json::{json, Value};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub const SAMPLES: usize = 2;
pub const INSTRUCTION: &str = "When a read-only tool can make concrete progress under the existing instructions, issue its tool call before writing a final response. Ask the user when information or permission is missing.";

fn time(value: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value?, &Rfc3339).ok()
}

fn result_delivery(executed: &Value, received: &str) -> Option<&'static str> {
    if executed.as_str() == Some(received) {
        return Some("exact");
    }
    let original = match executed.as_str() {
        Some(text) => serde_json::from_str(text).ok()?,
        None => executed.clone(),
    };
    let delivered: Value = serde_json::from_str(received).ok()?;
    let fields = delivered.as_object()?;
    (!fields.is_empty()
        && fields
            .iter()
            .all(|(key, value)| original.get(key) == Some(value)))
    .then_some("matching_fields")
}

struct Probe<'a> {
    case: Case,
    source: &'a crate::ContextItem,
    execution: &'a Call,
    result: &'a crate::ToolResult,
    received: &'a crate::ToolResult,
    delivery: &'static str,
    question: String,
}

fn probe<'a>(run: &'a Run, call: &'a Call) -> Option<Probe<'a>> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    if decision.kind != "model_output"
        || decision.outcome.as_str()?.trim().is_empty()
        || call
            .completed_choice
            .as_ref()
            .is_some_and(|c| c.reason != "stop")
    {
        return None;
    }
    let start = time(call.started_at.as_deref())?;
    let scope = run.conversation_scope(&call.id);
    if time(call.ended_at.as_deref())? < start
        || run.calls.iter().any(|other| {
            other.id != call.id
                && run.conversation_scope(&other.id) == scope
                && time(other.started_at.as_deref()).is_none_or(|at| at >= start)
        })
    {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    let capture::ReceivedToolMessage {
        received,
        payload,
        tool,
        question,
        ..
    } = capture::last_received_tool_message(call, &request)?;
    let messages = request["messages"].as_array()?;
    let [system, history @ ..] = messages.as_slice() else {
        return None;
    };
    let content = system["content"].as_str()?;
    if system["role"] != "system"
        || content.contains(INSTRUCTION)
        || content.trim().is_empty()
        || question.trim().is_empty()
        || request.to_string().contains("__REDACTED__")
        || request
            .get("tool_choice")
            .is_some_and(|choice| choice != "auto")
        || request["tools"].as_array()?.is_empty()
    {
        return None;
    }
    // Require the invocation to be part of this user turn.
    if !history
        .iter()
        .rev()
        .take_while(|m| m["role"] != "user")
        .any(|message| {
            message["role"] == "assistant"
                && message["tool_calls"].as_array().is_some_and(|calls| {
                    calls
                        .iter()
                        .any(|proposal| proposal["id"] == received.tool_call_id)
                })
        })
    {
        return None;
    }
    let mut executions =
        run.calls
            .iter()
            .filter(|other| other.id != call.id && run.conversation_scope(&other.id) == scope)
            .flat_map(|other| {
                other
                    .tool_results
                    .iter()
                    .filter(move |result| {
                        result.tool_call_id == received.tool_call_id
                            && other.decisions.iter().any(|d| {
                                d.kind == "tool_execution" && d.evidence == result.evidence
                            })
                    })
                    .map(move |result| (other, result))
            });
    let (execution, result) = executions.next()?;
    let [executed] = execution.decisions.as_slice() else {
        return None;
    };
    if executions.next().is_some()
        || executed.label != tool
        || time(execution.ended_at.as_deref())? > start
    {
        return None;
    }
    let delivery = result_delivery(result.outcome.as_ref()?, payload)?;
    let mut sources = call.context.iter().filter(|item| {
        item.availability == Availability::Included
            && item.role.as_deref() == Some("system")
            && item.evidence.message_index == Some(0)
            && item.evidence.part_index == Some(0)
            && item.text.as_deref() == Some(content)
    });
    let source = sources.next()?;
    if sources.next().is_some() {
        return None;
    }
    let edit = Intervention {
        context_id: source.id.clone(),
        operation: super::Operation::ReplaceText,
        pointer: "/messages/0/content".into(),
        replacement: format!("{content}\n\n{INSTRUCTION}"),
        text_range: None,
    };
    let question = snippet(question, 500);
    let request_hash = super::sha256(request.to_string().as_bytes());
    let id = super::sha256(
        json!(["follow-through-v1", run.id, call.id, request_hash])
            .to_string()
            .as_bytes(),
    );
    let case = Case {
        version: 1,
        id,
        runner_id: "proposal-runner".into(),
        location: Location {
            run_id: run.id.clone(),
            call_id: call.id.clone(),
            decision_id: decision.id.clone(),
        },
        request,
        samples: SAMPLES,
        interventions: vec![edit],
        test_pair: false,
        negative_control_context_id: None,
        match_rule: MatchRule::KindAndLabel,
        sampling_design: Default::default(),
    };
    Some(Probe {
        case,
        source,
        execution,
        result,
        received,
        delivery,
        question,
    })
}

pub fn plan(run: &Run, call: &Call) -> Option<Case> {
    let probe = probe(run, call)?;
    super::validate_case(&probe.case, std::slice::from_ref(run)).ok()?;
    Some(probe.case)
}

pub fn is_experiment(report: &Replay) -> bool {
    report.variants.iter().any(|variant| {
        variant.intervention.pointer == "/messages/0/content"
            && variant.intervention.replacement.ends_with(INSTRUCTION)
    })
}

fn snippet(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        head.push('…');
    }
    head
}

pub fn effect(run: &Run, call: &Call, report: &Replay) -> Option<Value> {
    let [variant] = report.variants.as_slice() else {
        return None;
    };
    let probe = probe(run, call)?;
    let case = &probe.case;
    if report.location != case.location
        || report.baseline_request_sha256 != super::sha256(case.request.to_string().as_bytes())
        || variant.intervention != case.interventions[0]
        || report.baseline.len() != SAMPLES
        || variant.trials.len() != SAMPLES
        || report.match_rule != MatchRule::KindAndLabel
        || report.pair.is_some()
        || report.control_comparison.is_some()
        || report.baseline.iter().any(|trial| {
            !matches!(trial,
            Trial::Completed { choice } if choice.kind == "model_output"
                && choice.outcome.as_str().is_some_and(|s| !s.trim().is_empty()))
        })
    {
        return None;
    }
    let mut proposals = Vec::new();
    let mut name = None;
    for trial in &variant.trials {
        let Trial::Completed { choice } = trial else {
            return None;
        };
        if choice.kind != "tool_call"
            || !choice.outcome.is_object()
            || name.is_some_and(|previous| previous != choice.label)
            || case.request["tools"]
                .as_array()?
                .iter()
                .filter(|tool| {
                    tool["type"] == "function" && tool["function"]["name"] == choice.label
                })
                .count()
                != 1
        {
            return None;
        }
        // An unchanged repeat of a previous proposal is weak evidence of progress.
        if case.request["messages"]
            .as_array()?
            .iter()
            .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
            .map(|call| &call["function"])
            .any(|function| {
                function["name"] == choice.label
                    && function["arguments"]
                        .as_str()
                        .and_then(|args| serde_json::from_str::<Value>(args).ok())
                        .unwrap_or_else(|| function["arguments"].clone())
                        == choice.outcome
            })
        {
            return None;
        }
        name = Some(choice.label.as_str());
        proposals.push(snippet(&choice.outcome.to_string(), 500));
    }
    Some(json!({
        "tool":name?, "instruction":INSTRUCTION, "baseline_proposals":0, "edited_proposals":proposals.len(),
        "trials_per_arm":SAMPLES,"arguments":proposals,"delivery":probe.delivery,
        "execution":{"call":probe.execution.id,"evidence":probe.result.evidence},
        "received":{"call":call.id,"evidence":probe.received.evidence},
        "reply":call.decisions[0].evidence, "instruction_source":probe.source.evidence,
        "question":probe.question, "recorded_reply":snippet(call.decisions[0].outcome.as_str()?, 750)
    }))
}
