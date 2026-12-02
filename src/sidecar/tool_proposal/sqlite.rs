//! Check a declared SQLite tool against the tables included in this request.
mod messages;

use super::{
    arguments, occurrence, supported, Availability, Call, Catalog, Decision, Observation, Run,
};
use crate::sidecar::findings::source;
use crate::sidecar::tool_handoffs::timestamp;
use a2context::sqlite_proposal::{self, Assessment, Format, Source};
use serde_json::{json, Value};

/// A schema check can predict an error before dispatch. Only the matching execution can confirm it.
fn runtime_error(run: &Run, origin: &Call, proposal: &Decision, column: &str) -> Option<Value> {
    let trace = origin.trace_id.as_deref()?;
    let id = proposal.tool_call_id.as_deref().filter(|s| !s.is_empty())?;
    let calls = || {
        run.calls
            .iter()
            .filter(|c| c.trace_id.as_deref() == Some(trace))
    };
    let proposals = calls()
        .flat_map(|c| &c.decisions)
        .filter(|d| d.kind == "tool_call" && d.tool_call_id.as_deref() == Some(id));
    if proposals.take(2).count() != 1 {
        return None;
    }
    let mut executions = calls()
        .filter(|c| c.decisions.iter().any(|d| d.kind == "tool_execution"))
        .flat_map(|c| {
            c.tool_results
                .iter()
                .filter(move |r| r.tool_call_id == id)
                .map(move |r| (c, r))
        });
    let (execution, result) = executions.next()?;
    let [decision] = execution.decisions.as_slice() else {
        return None;
    };
    let span = execution.span_id.as_deref()?;
    if executions.next().is_some()
        || decision.label != proposal.label
        || result.evidence.span_id.as_deref() != Some(span)
        || decision.evidence.span_id.as_deref() != Some(span)
        || timestamp(origin.ended_at.as_deref())? > timestamp(execution.started_at.as_deref())?
    {
        return None;
    }
    let message = result.outcome.as_ref()?.as_str()?;
    if message
        .strip_prefix("Error: ")
        .unwrap_or(message)
        .strip_prefix("no such column: ")
        != Some(column)
    {
        return None;
    }
    Some(json!({"call":execution.id,"invocation":id,"message":message,"evidence":result.evidence}))
}

pub(super) fn finding(
    run: &Run,
    call: &Call,
    decision: &Decision,
    catalog: &Catalog<'_>,
    body: &Value,
) -> Option<Observation> {
    // A generic search tool can also take a string called "query".
    if !decision
        .label
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case("sqlite"))
    {
        return None;
    }
    let request = call.recorded_request.as_ref()?;
    let (schema, _) = catalog.schema(&decision.label)?;
    if !supported(schema) || request.body.contains("__REDACTED__") {
        return None;
    }
    let properties = schema["properties"].as_object()?;
    let mut fields = ["sql", "query"]
        .into_iter()
        .filter(|k| properties.contains_key(*k));
    let field = fields.next()?;
    if fields.next().is_some()
        || !supported(&properties[field])
        || properties[field]["type"] != "string"
    {
        return None;
    }
    let args = arguments(&decision.outcome)?;
    let sql = args[field].as_str()?;
    let mut inputs = Vec::new();
    let mut evidence = Vec::new();
    let mut identity = Vec::new();
    for item in &call.context {
        let format = match item.kind.as_str() {
            "sqlite_create_table" => Format::CreateTable,
            "sqlite_rendered_table" => Format::LlamaIndexTable,
            _ => continue,
        };
        if item.availability != Availability::Included || inputs.len() >= 32 {
            return None;
        }
        let fragment = item.request_fragment.as_ref()?;
        let version = item.source_version.as_ref()?;
        identity.push((item.source_id.as_ref()?.clone(), version.clone()));
        inputs.push(Source {
            format,
            fragment: fragment.clone(),
            sha256: version.clone(),
        });
        let mut witness = source(item);
        witness["fragment"] = json!(fragment);
        evidence.push(witness);
    }
    let from_messages = inputs.is_empty();
    if from_messages {
        inputs = messages::sources(body)?;
    }
    let report = sqlite_proposal::check(body, sql, &inputs);
    let Assessment::UnknownColumn {
        column,
        declared_in,
    } = report.assessment
    else {
        return None;
    };
    if from_messages {
        for (table, input) in report.tables.iter().zip(&inputs) {
            let id = format!("sqlite-table:{table}");
            identity.push((id.clone(), input.sha256.clone()));
            evidence.push(
                json!({"id":id,"source":id,"version":input.sha256,"fragment":input.fragment,
                "origin":"schema_message"}),
            );
        }
    }
    identity.sort_unstable();
    let key = json!([
        "sqlite_column",
        run.source,
        run.organization_id,
        call.model,
        decision.label,
        field,
        column,
        identity
    ]);
    let mut detail = json!({"tool":decision.label, "argument_pointer":format!("/{field}"), "sql":sql,
        "column":column, "declared_in":declared_in,"tables":report.tables,"sources":evidence,
        "decision":decision.id, "request_evidence":request.evidence, "proposal_evidence":decision.evidence});
    if let Some(alternative) = report.spelling_alternative {
        detail["spelling_alternative"] = json!(alternative);
    }
    if let Some(witness) = runtime_error(run, call, decision, &column) {
        detail["runtime_error"] = witness;
    }
    Some(occurrence("sqlite_column", key, call, detail))
}
