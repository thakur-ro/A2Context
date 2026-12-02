//! Join a captured provider proposal to the definition recorded on the same model call.
mod choice;
mod examples;
mod followup;
mod mappings;
mod retry_plan;
pub(super) use retry_plan::prepare as retry_source_plan;
mod sqlite;
pub(super) use examples::replay_plan;
pub(super) use followup::attach;

use super::findings::{digest, occurrence, Observation};
use a2context::tool_contract::{
    arguments, integer_bound_violation, supported, undeclared_fields, Assessment, Catalog,
};
use a2context::{Availability, Call, Decision, Evidence, Run};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn findings(run: &Run, call: &Call) -> Vec<Observation> {
    let mut issues: Vec<_> = choice::mismatch(run, call).into_iter().collect();
    issues.extend(choice::empty_completion(run, call));
    visit_proposals(call, |decision, catalog, evidence, body| {
        if let Some(issue) = missing(run, call, decision, catalog, evidence) {
            issues.push(issue);
        }
        if let Some(body) = body {
            issues.extend(bound(run, call, decision, catalog, evidence));
            issues.extend(examples::findings(run, call, decision, catalog, body));
            issues.extend(mappings::findings(run, call, decision, catalog, body));
            issues.extend(sqlite::finding(run, call, decision, catalog, body));
        }
    });
    issues
}

fn bound(
    run: &Run,
    call: &Call,
    decision: &Decision,
    catalog: &Catalog<'_>,
    evidence: &Evidence,
) -> Option<Observation> {
    let (schema, pointer) = catalog.schema(&decision.label)?;
    let args = arguments(&decision.outcome)?;
    let check = integer_bound_violation(schema, pointer, &args)?;
    let key = json!([
        run.source,
        run.organization_id,
        call.model,
        decision.label,
        digest(schema.to_string()),
        check.argument_pointer,
        check.keyword
    ]);
    let detail = json!({"tool": decision.label, "check": check, "decision": decision.id,
        "proposal_evidence": decision.evidence, "request_evidence": evidence, "sources": []});
    Some(occurrence("tool_argument_bound", key, call, detail))
}

pub(super) fn recent_contracts(run: &Run) -> Vec<Value> {
    let Some(last) = run.calls.last() else {
        return Vec::new();
    };
    let scope = run.conversation_scope(&last.id);
    let mut contracts = Vec::new();
    for call in run
        .calls
        .iter()
        .rev()
        .filter(|call| {
            run.conversation_scope(&call.id) == scope
                && call.decisions.iter().any(|d| d.kind == "tool_call")
        })
        .take(4)
    {
        visit_proposals(call, |decision, catalog, evidence, body| {
            if contracts.len() < 12 && body.is_some() && decision.tool_call_id.is_some() {
                if let Some(contract) = closed_contract(call, decision, catalog, evidence) {
                    contracts.push(contract);
                }
            }
        });
    }
    contracts
}

fn closed_contract(
    call: &Call,
    decision: &Decision,
    catalog: &Catalog<'_>,
    evidence: &Evidence,
) -> Option<Value> {
    let (schema, pointer) = catalog.schema(&decision.label)?;
    let args = arguments(&decision.outcome)?;
    let keys = undeclared_fields(schema, &args)?;
    let fields: Vec<_> = keys.iter().filter(|key| key.len() <= 128).take(8).collect();
    let schema = schema.to_string();
    Some(json!({
        "call": call.id, "decision": decision.id, "tool":decision.label, "request_evidence": evidence,
        "schema_pointer": pointer, "schema_sha256": digest(&schema),
        "schema": schema.chars().take(451).collect::<String>(),
        "undeclared_fields": fields, "undeclared_count":keys.len(),
    }))
}

fn visit_proposals<'a>(
    call: &'a Call,
    mut visit: impl FnMut(&'a Decision, &Catalog<'_>, &Evidence, Option<&Value>),
) {
    let mut proposals = call
        .decisions
        .iter()
        .filter(|d| d.kind == "tool_call")
        .peekable();
    if proposals.peek().is_none() {
        return;
    }
    if let Some(request) = &call.recorded_request {
        if let Ok(body) = serde_json::from_str::<Value>(&request.body) {
            let catalog = Catalog::from_request(&body);
            for d in proposals {
                visit(d, &catalog, &request.evidence, Some(&body));
            }
        }
    } else if let Some(fields) = instrumented_definitions(call) {
        for d in proposals {
            if let Some(Some((tool, evidence))) = fields.get(&d.label) {
                visit(d, &Catalog::from_declaration(tool), evidence, None);
            }
        }
    }
}

type Definitions<'a> = BTreeMap<String, Option<(Value, &'a Evidence)>>;

fn instrumented_definitions(call: &Call) -> Option<Definitions<'_>> {
    let mut fields = BTreeMap::new();
    for item in call
        .context
        .iter()
        .filter(|item| item.kind == "tool_definition")
    {
        let indexed = match item.evidence.field.as_str() {
            "gen_ai.tool.definitions" => item.evidence.part_index.is_some(),
            field => field
                .strip_prefix("llm.tools.")
                .and_then(|s| s.strip_suffix(".tool.json_schema"))
                .is_some_and(|index| index.parse::<usize>().is_ok()),
        };
        if !indexed || item.availability != Availability::Included {
            return None;
        }
        let tool: Value = serde_json::from_str(item.text.as_deref()?).ok()?;
        // An unnamed or redacted entry could be a second definition of the same function.
        let name = tool
            .pointer("/function/name")
            .or_else(|| tool.get("name"))?
            .as_str()?;
        Catalog::from_declaration(&tool).schema(name)?;
        fields
            .entry(name.to_owned())
            .and_modify(|existing| *existing = None)
            .or_insert(Some((tool, &item.evidence)));
    }
    Some(fields)
}

fn missing(
    run: &Run,
    call: &Call,
    decision: &Decision,
    catalog: &Catalog<'_>,
    evidence: &Evidence,
) -> Option<Observation> {
    let assessment = catalog.check(&decision.label, &decision.outcome);
    let Assessment::MissingRequired {
        ref schema_pointer, ..
    } = assessment
    else {
        return None;
    };
    let (schema, pointer) = catalog.schema(&decision.label)?;
    let location = schema_pointer.strip_prefix(pointer)?;
    let schema_hash = digest(schema.to_string());
    let mut key = json!([
        run.source,
        run.organization_id,
        call.model,
        decision.label,
        schema_hash,
        location
    ]);
    let mut detail = json!({"tool":decision.label,"schema_sha256":schema_hash,"check":assessment,"decision":decision.id,
        "proposal_evidence":decision.evidence,"sources":[]});
    if call.recorded_request.is_none() {
        key.as_array_mut()?.push(json!("instrumented-definition"));
        detail["definition_evidence"] = json!(evidence);
    } else {
        detail["request_evidence"] = json!(evidence);
    }
    Some(occurrence("missing_tool_argument", key, call, detail))
}

#[derive(serde::Deserialize)]
pub(super) struct Submission {
    request: Value,
    tool: String,
    arguments: Value,
    #[serde(default)]
    check_mappings: bool,
    #[serde(default)]
    check_retry: bool,
    #[serde(default)]
    plan_retry_sources: bool,
}

pub(super) fn check(input: Submission) -> Value {
    let catalog = Catalog::from_request(&input.request);
    let mut result = json!(catalog.check(&input.tool, &input.arguments));
    if let Some((schema, pointer)) = catalog.schema(&input.tool) {
        if let Some(violation) = arguments(&input.arguments)
            .and_then(|args| integer_bound_violation(schema, pointer, &args))
        {
            result["integer_bound_violation"] = json!(violation);
        }
    }
    if input.check_retry || input.plan_retry_sources {
        result["previous_tool_error"] = super::repeated_tool_error::previous_error(
            &input.request,
            &input.tool,
            &input.arguments,
        )
        .unwrap_or_else(|| json!({"status":"unassessed"}));
    }
    if input.plan_retry_sources {
        result["retry_source_plan"] = json!(retry_plan::prepare(
            &input.request,
            &input.tool,
            &input.arguments,
            &result["previous_tool_error"]
        ));
    }
    if input.check_mappings {
        result["numeric_mapping"] =
            json!(catalog.check_numeric_mappings(&input.request, &input.tool, &input.arguments));
    }
    result
}
