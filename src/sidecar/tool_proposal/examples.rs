//! Locate a proposed value in a parameter example and prepare an isolated edit of that value.
use super::{arguments, digest, occurrence, Call, Catalog, Decision, Observation, Run};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

static EXAMPLE_INTRO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:such as|for example|e\.g\.)[,:]?\s+").expect("example introduction")
});
static QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:'[^'\n]{1,120}'|"[^"\n]{1,120}"|`[^`\n]{1,120}`)"#)
        .expect("quoted example value")
});
static LIST_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:[ \t]*,[ \t]*(?:(?:or|and)[ \t]+)?|[ \t]+(?:or|and)[ \t]+)")
        .expect("example list separator")
});

fn contains_text(input: &Value, needle: &str) -> bool {
    match input {
        Value::String(text) => text.to_lowercase().contains(needle),
        Value::Array(values) => values.iter().any(|v| contains_text(v, needle)),
        Value::Object(values) => values.values().any(|v| contains_text(v, needle)),
        _ => false,
    }
}

pub(super) fn location(field: &Value, value: &str) -> Option<(String, usize, usize)> {
    if let Some(i) = field["examples"]
        .as_array()
        .and_then(|xs| xs.iter().position(|v| v == value))
    {
        return Some((format!("examples/{i}"), 0, value.len()));
    }
    let description = field["description"].as_str()?;
    for intro in EXAMPLE_INTRO.find_iter(description) {
        let mut offset = intro.end();
        while let Some(quoted) = QUOTED_VALUE.find(&description[offset..]) {
            let start = offset + 1;
            let end = offset + quoted.end() - 1;
            if &description[start..end] == value {
                return Some(("description".into(), start, end));
            }
            offset = end + 1;
            let Some(separator) = LIST_SEPARATOR.find(&description[offset..]) else {
                break;
            };
            offset += separator.end();
        }
    }
    None
}

pub(super) fn findings(
    run: &Run,
    call: &Call,
    decision: &Decision,
    catalog: &Catalog<'_>,
    body: &Value,
) -> Option<Observation> {
    let request = call.recorded_request.as_ref()?;
    let conversation = body.get("messages").or_else(|| body.get("input"))?;
    if request.body.len() > 256 * 1024
        || request.body.contains("__REDACTED__")
        || !(conversation.as_array().is_some_and(|a| !a.is_empty())
            || conversation.as_str().is_some_and(|s| !s.is_empty()))
        || !body["previous_response_id"].is_null()
        || !body["conversation"].is_null()
    {
        return None;
    }
    let (schema, root) = catalog.schema(&decision.label)?;
    let args = arguments(&decision.outcome)?;
    let fields = args.as_object()?;
    if !super::supported(schema) || fields.len() > 32 {
        return None;
    }
    let mut matches = Vec::new();
    for (name, arg) in fields {
        let Some(value) = arg.as_str() else { continue };
        let field = &schema["properties"][name];
        if value.trim().is_empty()
            || value.chars().count() > 120
            || !super::supported(field)
            || field.get("enum").is_some()
            || field.get("const").is_some()
            || field["default"] == value
        {
            continue;
        }
        let Some((suffix, start, end)) = location(field, value) else {
            continue;
        };
        let needle = value.to_lowercase();
        if ["messages", "input", "system", "instructions"]
            .iter()
            .filter_map(|k| body.get(k))
            .any(|input| contains_text(input, &needle))
        {
            continue;
        }
        let token = name.replace('~', "~0").replace('/', "~1");
        matches.push(json!({
            "field": name,
            "literal": value,
            "argument_pointer": format!("/{token}"),
            "request_fragment": {
                "pointer": format!("{root}/properties/{token}/{suffix}"),
                "text_range": {"start_byte": start, "end_byte": end}
            }
        }));
    }
    if matches.is_empty() {
        return None;
    }
    let schema_hash = digest(schema.to_string());
    let fields: Vec<_> = matches
        .iter()
        .map(|m| (&m["field"], &m["literal"]))
        .collect();
    let key = json!([
        run.source,
        run.organization_id,
        call.model,
        decision.label,
        schema_hash,
        fields
    ]);
    Some(occurrence(
        "argument_example",
        key,
        call,
        json!({
            "tool": decision.label, "schema_sha256": schema_hash, "matches": matches,
            "decision": decision.id, "proposal_evidence": decision.evidence,
            "request_evidence": request.evidence, "sources": []
        }),
    ))
}

pub(in crate::sidecar) fn replay_plan(
    run: &Run,
    call_id: &str,
    decision_id: &str,
    field: &str,
) -> Option<Value> {
    let call = run.calls.iter().find(|c| c.id == call_id)?;
    let decision = call
        .decisions
        .iter()
        .find(|decision| decision.id == decision_id && decision.kind == "tool_call")?;
    let request = call.recorded_request.as_ref()?;
    let body: Value = serde_json::from_str(&request.body).ok()?;
    let evidence = findings(run, call, decision, &Catalog::from_request(&body), &body)?;
    let matched = evidence.detail["matches"]
        .as_array()?
        .iter()
        .find(|m| m["field"] == field)?;
    let fragment = &matched["request_fragment"];
    let source = json!({
        "id": "example",
        "source_id": format!("{}.{} example",decision.label,field),
        "source_version": evidence.detail["schema_sha256"],
        "request_fragment": fragment
    });
    let mut attributes = json!({
        "a2context.request.body": request.body,
        "a2context.context.semantics": {"version": 1, "request_sources": [source]}
    });
    if let Some(model) = &call.model {
        attributes["gen_ai.request.model"] = json!(model);
    }
    let replacement = if matched["literal"] == "[example omitted]" {
        "[value omitted]"
    } else {
        "[example omitted]"
    };
    let case_id = digest(json!([run.id, call.id, decision.id, field]).to_string());
    let plan = json!({
        "request": {"version": 1, "attributes": attributes},
        "case": {
            "version": 1,
            "id": format!("example-{case_id}"),
            "runner_id": "local-proposal-runner",
            "samples": 3,
            "expected": {"kind": "tool_call", "label": decision.label, "outcome": {(field): matched["literal"]}},
            "match_rule": {"kind": "outcome_fields", "pointers": [matched["argument_pointer"]]},
            "interventions": [{
                "context_id": "request-source:example",
                "operation": "replace_text_fragment",
                "replacement": replacement,
                "pointer": fragment["pointer"],
                "text_range": fragment["text_range"]
            }]
        }
    });
    let parsed: a2context::replay::shadow::Plan = serde_json::from_value(plan.clone()).ok()?;
    a2context::replay::shadow::validate_case(parsed.request, &parsed.case).ok()?;
    Some(plan)
}
