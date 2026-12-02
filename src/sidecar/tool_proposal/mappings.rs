//! Persist one verified field disagreement per observation.
use super::{digest, occurrence, Call, Catalog, Decision, Observation, Run};
use serde_json::{json, Value};

pub(super) fn findings(
    run: &Run,
    call: &Call,
    decision: &Decision,
    catalog: &Catalog<'_>,
    body: &Value,
) -> Vec<Observation> {
    let Some(request) = &call.recorded_request else {
        return Vec::new();
    };
    if request.body.len() > 256 * 1024 || request.body.contains("__REDACTED__") {
        return Vec::new();
    }
    let check = catalog.check_numeric_mappings(body, &decision.label, &decision.outcome);
    if check.disagreements.is_empty() {
        return Vec::new();
    }
    let Some((schema, _)) = catalog.schema(&decision.label) else {
        return Vec::new();
    };
    let schema_hash = digest(schema.to_string());
    check
        .disagreements
        .into_iter()
        .map(|witness| {
            let key = json!([
                "argument_mapping",
                run.source,
                run.organization_id,
                call.model,
                decision.label,
                schema_hash,
                witness.field
            ]);
            let mut detail = json!(witness);
            detail["tool"] = json!(decision.label);
            detail["schema_sha256"] = json!(schema_hash);
            detail["decision"] = json!(decision.id);
            detail["request_evidence"] = json!(request.evidence);
            detail["proposal_evidence"] = json!(decision.evidence);
            detail["sources"] = json!([]);
            occurrence("argument_mapping", key, call, detail)
        })
        .collect()
}
