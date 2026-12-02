//! Compare a proposed tool with an offered alternative by exchanging their declarations.
use super::{
    Case, Intervention, Location, MatchRule, Operation, PreparedEdit, Replay, SamplingDesign, Trial,
};
use crate::{tool_contract::declaration, Availability, Call, ContextItem, Run};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const SAMPLES: usize = 3;

fn name(tool: &Value) -> Option<&str> {
    declaration(tool)?.0["name"]
        .as_str()
        .filter(|n| !n.is_empty())
}

fn source<'a>(call: &'a Call, tool: &Value) -> Option<&'a ContextItem> {
    let mut matches = call.context.iter().filter(|item| {
        item.kind == "tool_definition"
            && item.availability == Availability::Included
            && item.request_fragment.is_none()
            && item
                .text
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .as_ref()
                == Some(tool)
    });
    let item = matches.next()?;
    matches.next().is_none().then_some(item)
}

fn index(pointer: &str) -> Option<usize> {
    let token = pointer.strip_prefix("/tools/")?;
    let i: usize = token.parse().ok()?;
    (i.to_string() == token).then_some(i)
}

pub(super) fn prepare<'a>(call: &Call, edit: &'a Intervention) -> Result<PreparedEdit<'a>, String> {
    let request = call
        .recorded_request
        .as_ref()
        .ok_or("tool swaps require the captured request")?
        .parse()?;
    let tools = request["tools"]
        .as_array()
        .ok_or("missing captured tool declarations")?;
    let mut names = BTreeSet::new();
    if !tools
        .iter()
        .all(|tool| name(tool).is_some_and(|n| names.insert(n)))
    {
        return Err("tool swaps require uniquely named function declarations".into());
    }
    let position = |pointer: &str| {
        index(pointer)
            .filter(|&i| i < tools.len())
            .ok_or("expected a captured /tools/index pointer")
    };
    let (i, j) = (position(&edit.pointer)?, position(&edit.replacement)?);
    if i == j
        || source(call, &tools[i]).map(|s| &s.id) != Some(&edit.context_id)
        || source(call, &tools[j]).is_none()
    {
        return Err("both positions must bind to distinct captured tool declarations".into());
    }
    let mut after = tools.clone();
    after.swap(i, j);
    let before = &request["tools"];
    Ok(PreparedEdit {
        pointer: "/tools",
        text_range: None,
        captured_context_sha256: super::sha256(
            crate::canonical_json(&json!([before, edit.pointer, edit.replacement])).as_bytes(),
        ),
        before: before.clone(),
        after: Some(Value::Array(after)),
    })
}

/// Plan an experiment on one recorded proposal. The first two remaining tools form the control.
pub fn plan(run: &Run, call_id: &str, alternative: Option<&str>) -> Option<Case> {
    let call = run.calls.iter().find(|c| c.id == call_id)?;
    let mut proposals = call.decisions.iter().filter(|d| d.kind == "tool_call");
    let decision = proposals.next()?;
    if proposals.next().is_some()
        || call.decisions.iter().any(|d| {
            d.evidence.message_index != decision.evidence.message_index
                || !matches!(d.kind.as_str(), "tool_call" | "model_output")
        })
    {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    let last = request["messages"].as_array()?.last()?;
    let received = match last["role"].as_str()? {
        "user" => None,
        "tool" => Some(super::capture::last_received_tool_message(call, &request)?),
        _ => return None,
    };
    let alternative = alternative.or_else(|| {
        let result = received.as_ref()?;
        result
            .payload
            .trim_start()
            .get(..6)?
            .eq_ignore_ascii_case("error:")
            .then_some(result.tool)
    })?;
    if decision.label == alternative
        || request.get("tool_choice").is_some_and(|v| v != "auto")
        || request.get("n").is_some_and(|n| n != 1)
        || !request["previous_response_id"].is_null()
    {
        return None;
    }
    let tools = request["tools"].as_array()?;
    let pos = |n: &str| tools.iter().position(|tool| name(tool) == Some(n));
    let (i, j) = (pos(&decision.label)?, pos(alternative)?);
    let mut others = (0..tools.len()).filter(|&k| k != i && k != j);
    let swap = |a: usize, b: usize| {
        Some(Intervention {
            context_id: source(call, &tools[a])?.id.clone(),
            pointer: format!("/tools/{a}"),
            operation: Operation::SwapToolDefinitions,
            text_range: None,
            replacement: format!("/tools/{b}"),
        })
    };
    let target = swap(i, j)?;
    let control = swap(others.next()?, others.next()?)?;
    let id = super::sha256(
        serde_json::to_vec(&(
            "catalog-order-v1",
            &run.id,
            &call.id,
            &decision.id,
            &target,
            &control,
        ))
        .ok()?
        .as_slice(),
    );
    let case = Case {
        version: 1,
        id,
        runner_id: "local-proposal-runner".into(),
        location: Location {
            run_id: run.id.clone(),
            call_id: call.id.clone(),
            decision_id: decision.id.clone(),
        },
        request,
        samples: SAMPLES,
        negative_control_context_id: Some(control.context_id.clone()),
        interventions: vec![target, control],
        test_pair: false,
        match_rule: MatchRule::KindAndLabel,
        sampling_design: SamplingDesign::Unspecified,
    };
    super::validate_case(&case, [run]).ok()?;
    Some(case)
}

/// Describe only trials that reproduced the original and switched to the nominated alternative.
pub fn effect(run: &Run, call: &Call, report: &Replay) -> Option<Value> {
    let [target, control] = report.variants.as_slice() else {
        return None;
    };
    if target.intervention.operation != Operation::SwapToolDefinitions
        || report.match_rule != MatchRule::KindAndLabel
        || report.baseline.len() < SAMPLES
        || report.control_comparison.as_ref()?.control_context_id != control.intervention.context_id
    {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    let alternative = name(request.pointer(&target.intervention.replacement)?)?;
    let plan = plan(run, &call.id, Some(alternative))?;
    if plan
        .interventions
        .iter()
        .ne(report.variants.iter().map(|v| &v.intervention))
    {
        return None;
    }
    let all = |trials: &[Trial], label: &str| {
        trials.len() == report.baseline.len() && trials.iter().all(|trial| {
            matches!(trial, Trial::Completed {choice} if choice.kind == "tool_call" && choice.label == label)
        })
    };
    let original = &report.recorded.label;
    if !(all(&report.baseline, original)
        && all(&control.trials, original)
        && all(&target.trials, alternative))
    {
        return None;
    }
    let excerpt = |s: &str| {
        let mut chars = s.chars();
        let mut text: String = chars.by_ref().take(320).collect();
        if chars.next().is_some() {
            text.push('…');
        }
        text
    };
    let question = request["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|m| m["role"] == "user")?["content"]
        .as_str()
        .map(excerpt);
    let previous = super::capture::last_received_tool_message(call, &request)
        .map(|r| json!({"tool":r.tool,"pointer":r.pointer,"excerpt":excerpt(r.payload)}));
    Some(json!({
        "original": original, "alternative": alternative, "question_excerpt":question, "previous_result":previous,
        "trials_per_order":report.baseline.len(),
        "target_pointers":[target.intervention.pointer,target.intervention.replacement],
        "control_pointers":[control.intervention.pointer,control.intervention.replacement]
    }))
}
