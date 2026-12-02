//! Attach declaration evidence to an existing error only when the proposal and execution match.
use super::{time, tool, Call, Run};
use a2context::tool_contract::{arguments, supported, undeclared_fields, Catalog};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn required(schema: &Value) -> Option<Vec<&str>> {
    if schema["type"] != "object" || !schema["properties"].is_object() {
        return None;
    }
    let Some(list) = schema.get("required") else {
        return Some(Vec::new());
    };
    let fields = list
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    (fields.iter().collect::<BTreeSet<_>>().len() == fields.len()).then_some(fields)
}

fn compare(
    model: &Call,
    proposal: &a2context::Decision,
    execution: &Call,
) -> Option<(String, Value)> {
    let name = tool(execution)?;
    let native = execution.native_tool_definition.as_ref()?;
    if native.definition["name"] != name {
        return None;
    }
    let capture = model.recorded_request.as_ref()?;
    let request: Value = serde_json::from_str(&capture.body).ok()?;
    if request.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let catalog = Catalog::from_request(&request);
    let (sent, pointer) = catalog.schema(name)?;
    let source = &native.definition["inputSchema"];
    let original = required(source)?.into_iter().collect::<BTreeSet<_>>();
    let args = arguments(&proposal.outcome)?;
    let args = args.as_object()?;
    let mut fields = Vec::new();
    let mut omission = None;
    for (index, key) in required(sent)?.into_iter().enumerate() {
        if !original.contains(key)
            && source["properties"].get(key).is_some()
            && sent["properties"].get(key).is_some()
        {
            let escaped = key.replace('~', "~0").replace('/', "~1");
            let field = json!({"name":key,"native_pointer":format!("/inputSchema/properties/{escaped}"),
                "request_pointer":format!("{pointer}/required/{index}"),"argument_pointer":format!("/{escaped}")});
            if args.contains_key(key) {
                fields.push(field);
            } else if supported(source)
                && supported(sent)
                && ["dependentRequired", "dependencies"]
                    .iter()
                    .all(|keyword| source.get(keyword).is_none())
            {
                if let Some(error) = missing_argument(execution, key) {
                    omission = Some((field, error));
                }
            }
        }
    }
    if let Some((field, error)) = omission {
        let key = super::super::findings::digest(
            serde_json::to_vec(&("missing", source, sent, &model.model)).ok()?,
        );
        return Some((
            key,
            json!({"native_evidence":native.evidence,"request_evidence":capture.evidence,
            "proposal_evidence":proposal.evidence,"proposal_call":model.id,"decision":proposal.id,
            "invocation":proposal.tool_call_id,"fields":[field],"missing_argument_error":error}),
        ));
    }
    if fields.is_empty() {
        return None;
    }
    let key = super::super::findings::digest(
        serde_json::to_vec(&(
            source,
            sent,
            fields.iter().map(|f| &f["name"]).collect::<Vec<_>>(),
            &model.model,
        ))
        .ok()?,
    );
    Some((
        key,
        json!({"native_evidence":native.evidence,"request_evidence":capture.evidence,
        "proposal_evidence":proposal.evidence,"proposal_call":model.id,"decision":proposal.id,
        "invocation":proposal.tool_call_id,"fields":fields}),
    ))
}

fn missing_argument(execution: &Call, name: &str) -> Option<Value> {
    let supplied = arguments(&execution.executed_tool_arguments.as_ref()?.value)?;
    if !supplied.is_object() || supplied.get(name).is_some() {
        return None;
    }
    let [result] = execution.tool_results.as_slice() else {
        return None;
    };
    let text = result.outcome.as_ref()?.as_str()?;
    let message = format!("Argument {name} is required");
    (text.trim() == message).then(|| json!({"message":message,"evidence":result.evidence}))
}

fn undeclared(
    model: &Call,
    proposal: &a2context::Decision,
    execution: &Call,
) -> Option<(String, Value)> {
    let capture = model.recorded_request.as_ref()?;
    let submitted = execution.executed_tool_arguments.as_ref()?;
    if capture.body.len() > 512 * 1024 {
        return None;
    }
    let args = arguments(&proposal.outcome)?;
    if args != arguments(&submitted.value)? {
        return None;
    }
    let body: Value = serde_json::from_str(&capture.body).ok()?;
    if body.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let catalog = Catalog::from_request(&body);
    let (schema, pointer) = catalog.schema(&proposal.label)?;

    let mut fields = undeclared_fields(schema, &args)?;
    if fields.is_empty() {
        return None;
    }
    fields.sort_unstable();
    let key = super::super::findings::digest(serde_json::to_vec(schema).ok()?);
    let names: Vec<_> = fields
        .iter()
        .filter(|name| name.len() <= 128)
        .take(8)
        .collect();
    Some((
        key,
        json!({"fields":names,"field_count":fields.len(),
        "schema_pointer":format!("{pointer}/additionalProperties"),"request_evidence":capture.evidence,
        "proposal_call":model.id,"proposal_evidence":proposal.evidence,"invocation":proposal.tool_call_id,
        "executed_arguments":submitted.evidence}),
    ))
}

pub(super) fn failures<'a>(
    run: &'a Run,
    executions: &BTreeMap<&str, Option<&'a Call>>,
) -> BTreeMap<&'a str, (String, &'static str, Value)> {
    let failed: BTreeMap<_, _> = executions
        .iter()
        .filter_map(|(&id, call)| {
            let call = (*call)?;
            (call.tool_error.is_some() && call.tool_results.len() == 1).then_some((id, call))
        })
        .collect();
    if failed.is_empty() {
        return BTreeMap::new();
    }

    let mut matched = BTreeMap::new();
    for model in &run.calls {
        for proposal in model.decisions.iter().filter(|p| p.kind == "tool_call") {
            let Some(&execution) = proposal
                .tool_call_id
                .as_deref()
                .and_then(|id| failed.get(id))
            else {
                continue;
            };
            if run.conversation_scope(&model.id) != run.conversation_scope(&execution.id) {
                continue;
            }
            matched
                .entry(execution.id.as_str())
                .and_modify(|origin| *origin = None)
                .or_insert(Some((execution, model, proposal)));
        }
    }
    matched
        .into_iter()
        .filter_map(|(id, unique)| {
            let (execution, model, proposal) = unique?;
            if tool(execution)? != proposal.label
                || time(model.ended_at.as_deref())? > time(execution.started_at.as_deref())?
            {
                return None;
            }
            let (key, kind, detail) = compare(model, proposal, execution)
                .map(|(key, detail)| (key, "contract_difference", detail))
                .or_else(|| {
                    undeclared(model, proposal, execution)
                        .map(|(key, detail)| (key, "undeclared_arguments", detail))
                })?;
            Some((id, (key, kind, detail)))
        })
        .collect()
}
