//! Compare a quoted dollar amount after reversing records in a received tool message.
use super::{
    capture, Case, Intervention, Location, MatchRule, Operation, Replay, SamplingDesign, Trial,
};
use crate::{Call, Run};
use regex::Regex;
use serde_json::{json, value::RawValue, Value};
use std::sync::LazyLock;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

const AMOUNT: &str = r"^[\p{L} ,']{0,240}\$(0|[1-9][0-9]{0,8})(?:\.00)?[.!]?\s*$";
static PRICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(AMOUNT).unwrap());
static ORDERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(first|last|listed|top|ranked|rank|order|second|third|earliest|latest|next|previous)\b").unwrap()
});

fn reverse(payload: &str) -> Option<(String, usize)> {
    if payload.len() > 32_768 {
        return None;
    }
    let rows: Vec<&RawValue> = serde_json::from_str(payload).ok()?;
    if !(2..=32).contains(&rows.len()) || rows.iter().any(|r| !r.get().starts_with('{')) {
        return None;
    }
    let mut result = payload.to_owned();
    // Replace from the end to keep slot offsets in the coordinates of the received string.
    for (slot, value) in rows.iter().rev().zip(&rows) {
        let literal = slot.get();
        let offset = (literal.as_ptr() as usize).checked_sub(payload.as_ptr() as usize)?;
        let range = offset..offset.checked_add(literal.len())?;
        if payload.get(range.clone())? != literal {
            return None;
        }
        result.replace_range(range, value.get());
    }
    (result != payload).then_some((result, rows.len()))
}

struct Evidence<'a> {
    case: Case,
    tool: &'a str,
    execution: &'a str,
    question: String,
    count: usize,
}

fn evidence<'a>(run: &'a Run, call: &Call) -> Option<Evidence<'a>> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    if decision.kind != "model_output" || !PRICE.is_match(decision.outcome.as_str()?) {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    let capture::ReceivedToolMessage {
        received,
        item,
        pointer,
        payload,
        tool,
        question,
    } = capture::received_tool_message(call, &request)?;
    let question = question.to_owned();
    if ORDERED.is_match(&question) {
        return None;
    }
    let mut sources = run
        .calls
        .iter()
        .filter(|c| c.decisions.iter().any(|d| d.kind == "tool_execution"))
        .flat_map(|c| {
            c.tool_results
                .iter()
                .filter(|r| r.tool_call_id == received.tool_call_id)
                .map(move |r| (c, r))
        });
    let (source, result) = sources.next()?;
    let [execution] = source.decisions.as_slice() else {
        return None;
    };
    let time = |s: Option<&str>| OffsetDateTime::parse(s?, &Rfc3339).ok();
    if sources.next().is_some()
        || source.tool_ok.is_none()
        || execution.label != tool
        || result.outcome != received.outcome
        || time(source.ended_at.as_deref())? > time(call.started_at.as_deref())?
    {
        return None;
    }
    let (replacement, count) = reverse(payload)?;
    let edit = Intervention {
        context_id: item.id.clone(),
        pointer,
        operation: Operation::ReplaceText,
        replacement,
        text_range: None,
    };
    let id = super::sha256(
        &serde_json::to_vec(&(
            "tool-record-order-v1",
            &run.id,
            &call.id,
            &decision.id,
            &edit,
        ))
        .ok()?,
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
        samples: super::retrieval_order::TRIALS_PER_ORDER,
        interventions: vec![edit],
        test_pair: false,
        negative_control_context_id: None,
        match_rule: MatchRule::TextCapture {
            pattern: AMOUNT.into(),
        },
        sampling_design: SamplingDesign::Unspecified,
    };
    super::validate_case(&case, [run]).ok()?;
    Some(Evidence {
        case,
        tool: &execution.label,
        execution: &source.id,
        question,
        count,
    })
}

/// Build a proposal-only experiment when one successful tool result matches the recorded request.
pub fn plan(run: &Run, call: &Call) -> Option<Case> {
    Some(evidence(run, call)?.case)
}

fn amount(text: &str) -> Option<u64> {
    PRICE.captures(text)?.get(1)?.as_str().parse().ok()
}

pub fn stable_answers(report: &Replay) -> Option<(u64, u64)> {
    let [variant] = report.variants.as_slice() else {
        return None;
    };
    let agreed = |trials: &[Trial]| {
        let value = |t: &Trial| match t {
            Trial::Completed { choice }
                if choice.kind == "model_output" && choice.label == report.recorded.label =>
            {
                amount(choice.outcome.as_str()?)
            }
            _ => None,
        };
        let n = value(trials.first()?)?;
        (trials.len() >= super::retrieval_order::TRIALS_PER_ORDER
            && trials.iter().all(|t| value(t) == Some(n)))
        .then_some(n)
    };
    let original = agreed(&report.baseline)?;
    (amount(report.recorded.outcome.as_str()?) == Some(original))
        .then_some((original, agreed(&variant.trials)?))
}

/// Resolve an integer in a tool result. A duplicate object key has no unique JSON Pointer location.
pub fn record_integer(payload: &str, pointer: &str) -> Option<u64> {
    if payload.len() > 32_768 {
        return None;
    }
    let raw = super::record_fields::at(payload, pointer)?;
    serde_json::from_str(raw.get()).ok()
}

/// Match typed integer fields only. Nested arrays and excessive nesting make the witness ambiguous.
fn field_locations(payload: &str, original: u64, reversed: u64) -> Option<Value> {
    let rows: Vec<&RawValue> = serde_json::from_str(payload).ok()?;
    let mut found = [None, None];
    for (index, row) in rows.iter().enumerate() {
        let mut pending = vec![(String::new(), *row, 0)];
        while let Some((path, object, depth)) = pending.pop() {
            if depth > 8 {
                return None;
            }
            let super::record_fields::Fields(fields) = serde_json::from_str(object.get()).ok()?;
            for (key, raw) in fields {
                let field = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                let literal = raw.get();
                if literal.starts_with('{') {
                    pending.push((field, raw, depth + 1));
                    continue;
                }
                if literal.starts_with('[') {
                    return None;
                }
                let Ok(number) = literal.parse::<u64>() else {
                    continue;
                };
                let slot = if number == original {
                    0
                } else if number == reversed {
                    1
                } else {
                    continue;
                };
                let start = (literal.as_ptr() as usize).checked_sub(payload.as_ptr() as usize)?;
                let end = start.checked_add(literal.len())?;
                if found[slot].is_some() || payload.get(start..end)? != literal {
                    return None;
                }
                found[slot] = Some((index, field, [start, end]));
            }
        }
    }
    let [Some((a, x, bytes_a)), Some((b, y, bytes_b))] = found else {
        return None;
    };
    (a != b && x == y).then(|| {
        json!({"original":{"pointer":format!("/{a}{x}"),"bytes":bytes_a},
        "reversed":{"pointer":format!("/{b}{y}"),"bytes":bytes_b}})
    })
}

/// Identify comparable request settings without retaining another copy of the conversation.
fn comparison_setup(request: &Value, tool: &str, call: &Call) -> Option<String> {
    let definitions = request.get("tools")?.as_array()?;
    if definitions
        .iter()
        .filter(|d| d["type"] == "function" && d["function"]["name"] == tool)
        .count()
        != 1
    {
        return None;
    }
    let mut settings = request.clone();
    for message in settings.get_mut("messages")?.as_array_mut()? {
        match message.get("role")?.as_str()? {
            "system" | "developer" => {}
            role @ ("user" | "assistant" | "tool") => *message = json!({"role":role}),
            _ => return None,
        }
    }
    let sources: Vec<_> = call
        .context
        .iter()
        .filter(|item| item.source_id.is_some() || item.source_version.is_some())
        .map(|item| (&item.role, &item.source_id, &item.source_version))
        .collect();
    Some(super::sha256(
        crate::canonical_json(&json!([settings, sources])).as_bytes(),
    ))
}

/// Attach a source and two measured amounts only to a verified, single-edit replay.
pub fn effect(run: &Run, call: &Call, report: &Replay) -> Option<Value> {
    if !matches!(&report.match_rule,MatchRule::TextCapture{pattern} if pattern==AMOUNT) {
        return None;
    }
    let (original, reversed) = stable_answers(report)?;
    if original == reversed {
        return None;
    }
    let bound = evidence(run, call)?;
    let edit = &report.variants[0].intervention;
    if bound.case.interventions.first() != Some(edit) {
        return None;
    }
    let payload = bound.case.request.pointer(&edit.pointer)?.as_str()?;
    let locations = field_locations(payload, original, reversed);
    let witness = super::sha256(
        crate::canonical_json(&json!([
            report.location.decision_id,
            report.baseline_request_sha256,
            report.recorded
        ]))
        .as_bytes(),
    );
    Some(
        json!({"answer_witness":witness,"comparison_setup":comparison_setup(&bound.case.request,bound.tool,call),"field_matches":locations,"tool":bound.tool,"execution":bound.execution,"question":bound.question,"records":bound.count,"pointer":edit.pointer,
        "original":original,"reversed":reversed,"trials":report.baseline.len()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identify_only_unique_fields_in_distinct_records() {
        let payload = r#"[{"é":{"x/y":11}},  {"é":{"x/y":7}}]"#;
        let result = field_locations(payload, 11, 7).unwrap();
        assert_eq!(result["reversed"]["pointer"], "/1/é/x~1y");
        for (arm, expected) in [("original", "11"), ("reversed", "7")] {
            let bytes = &result[arm]["bytes"];
            assert_eq!(
                &payload[bytes[0].as_u64().unwrap() as usize..bytes[1].as_u64().unwrap() as usize],
                expected
            );
        }
        for malformed in [
            r#"[{"x":1,"x":3},{"x":2}]"#,
            r#"[{"x":1},{"x":2,"y":1}]"#,
            r#"[{"x":1},{"y":2}]"#,
            r#"[{"x":1},{"x":2,"y":[1]}]"#,
        ] {
            assert!(field_locations(malformed, 1, 2).is_none());
        }
    }
    #[test]
    fn preserve_record_bytes_and_reject_ambiguous_amounts() {
        let original = "[ { \"clé\" : 1 },\n {\"id\":21}\t]";
        assert_eq!(
            reverse(original),
            Some(("[ {\"id\":21},\n { \"clé\" : 1 }\t]".into(), 2))
        );
        for invalid in [
            "$5–$8",
            "$23.50",
            "The choices are $1 and $2.",
            "-$30",
            "$4,000",
            "$50 per day",
        ] {
            assert_eq!(amount(invalid), None);
        }
        assert_eq!(amount("The fee is $50."), Some(50));
    }
}
