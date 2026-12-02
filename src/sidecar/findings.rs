use a2context::{activation, replay, replay_effects, Availability, Call, ContextItem, Run};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub struct Observation {
    pub kind: &'static str,
    pub group: String,
    pub call_id: String,
    pub observed: Option<String>,
    pub detail: Value,
    pub action: super::recommendations::Action,
}

pub(super) fn digest(value: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(value))
}

/// A factor links evidence about the same source set. Each experiment retains its own comparison.
pub(super) fn factor_id(run: &Run, observation: &Observation) -> String {
    let sources = observation.detail["sources"]
        .as_array()
        .expect("finding sources");
    // The repeat preview shows only the first two sources, so preserve its full group identity.
    let full_repeat = (observation.detail["copies"].as_u64().unwrap_or(0) > 2)
        .then_some(observation.group.as_str());
    source_set_id(run, sources, full_repeat)
}

pub(super) fn source_set_id(run: &Run, sources: &[Value], full_repeat: Option<&str>) -> String {
    let mut identities: Vec<_> = sources
        .iter()
        .map(|source| {
            let stable = source["source"].as_str();
            (
                stable.is_none().then_some(run.id.as_str()),
                stable.or(source["id"].as_str()),
                source["version"].as_str(),
            )
        })
        .collect();
    identities.sort_unstable();
    digest(json!([run.source, run.organization_id, identities, full_repeat]).to_string())
}

pub(super) fn source(item: &ContextItem) -> Value {
    json!({"id": item.id, "source": item.source_id, "version": item.source_version, "role": item.role})
}

pub(super) fn identity<'a>(
    run: &'a Run,
    item: &'a ContextItem,
) -> (Option<&'a str>, &'a str, Option<&'a str>) {
    let (namespace, source) = item
        .source_id
        .as_deref()
        .map_or((Some(run.id.as_str()), item.id.as_str()), |id| (None, id));
    (namespace, source, item.source_version.as_deref())
}

pub(super) fn occurrence(
    kind: &'static str,
    key: Value,
    call: &Call,
    detail: Value,
) -> Observation {
    let action = super::recommendations::action(kind, &detail);
    Observation {
        kind,
        group: digest(key.to_string()),
        call_id: call.id.clone(),
        observed: call.started_at.clone(),
        detail,
        action,
    }
}

pub(super) fn source_gap(
    run: &Run,
    call: &Call,
    coverage: &a2context::preflight::SourceCoverage,
) -> Option<Observation> {
    if coverage.matched {
        return None;
    }
    // Alternative order has no effect on whether the requirement is met.
    let mut routes = BTreeSet::new();
    let mut expected = BTreeSet::new();
    for alternative in &coverage.alternatives {
        let required: BTreeSet<_> = alternative.required.iter().collect();
        expected.extend(required.iter().copied());
        routes.insert((
            required,
            alternative.unconfirmed.iter().collect::<BTreeSet<_>>(),
        ));
    }
    let present: Vec<_> = call
        .context
        .iter()
        .filter(|item| {
            item.availability == Availability::Included
                && item.request_fragment.is_some()
                && item
                    .source_id
                    .as_ref()
                    .is_some_and(|id| expected.contains(id))
        })
        .collect();
    let versions: BTreeSet<_> = present
        .iter()
        .map(|item| (&item.source_id, &item.source_version))
        .collect();
    let mut key = vec![
        json!("source_gap"),
        json!(run.source),
        json!(run.organization_id),
        json!(coverage.name),
        json!(routes),
        json!(versions),
    ];
    if !coverage.expected_text_sha256.is_empty() {
        key.push(json!(coverage
            .expected_text_sha256
            .keys()
            .collect::<Vec<_>>()));
        key.push(json!(coverage.text_mismatches));
    }
    let sources: Vec<_> = present
        .into_iter()
        .map(|item| {
            let mut evidence = source(item);
            if item
                .source_id
                .as_ref()
                .is_some_and(|id| coverage.text_mismatches.contains(id))
            {
                evidence["request_fragment"] = json!(item.request_fragment);
                evidence["captured_text_sha256"] = json!(item.text.as_ref().map(digest));
            }
            evidence
        })
        .collect();
    Some(occurrence(
        "source_gap",
        Value::Array(key),
        call,
        json!({"coverage":coverage,"sources":sources}),
    ))
}

fn baseline_check(run: &Run, report: &replay::Replay) -> Option<Observation> {
    let summary = &report.baseline_summary;
    if summary.matched != 0 {
        return None;
    }
    let call = run
        .calls
        .iter()
        .find(|call| call.id == report.location.call_id)?;
    let reason = if summary.completed == 0 {
        "no_completion"
    } else if summary.completed == summary.unscored {
        "no_score"
    } else {
        "no_match"
    };
    Some(occurrence(
        "baseline_check",
        json!([
            "baseline_check",
            run.source,
            run.organization_id,
            call.model,
            report.runner_id,
            report.match_rule,
            report.recorded.kind,
            report.recorded.label,
            reason
        ]),
        call,
        json!({"reason":reason, "runner":report.runner_id, "model":call.model, "sources":[],
            "match_rule":report.match_rule, "recorded":super::outcomes::preview(&report.recorded),
            "measurement":{"location":report.location, "replay_id":report.id, "baseline":summary}}),
    ))
}

pub(super) fn render_findings(
    run: &Run,
    call: &Call,
    captured: &a2context::pending::rendering::text::Captured,
    findings: &mut Vec<Observation>,
) {
    if let Some(measured) = captured.verified(call) {
        for field in measured["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["status"] == "unchanged")
        {
            let group = json!([
                "render_omission",
                run.source,
                run.organization_id,
                run.user_id,
                call.model,
                measured["renderer_sha256"],
                field["pointer"],
                field["source_sha256"]
            ]);
            let detail = json!({"sources":[],"pointer":field["pointer"],"source_sha256":field["source_sha256"],"renderer":measured["renderer"],
                        "renderer_sha256":measured["renderer_sha256"],"bytes":measured["baseline_bytes"],"control":measured["control_pointer"],
                        "request":call.recorded_request.as_ref().map(|r|&r.evidence),"measurement":captured.evidence});
            let observation = occurrence("render_omission", group, call, detail);
            if !findings
                .iter()
                .any(|other| other.group == observation.group && other.call_id == call.id)
            {
                findings.push(observation);
            }
        }
    }
}

fn structural(
    run: &Run,
    recorded: Option<&a2context::otlp::StoredTrace>,
    whole_trace: bool,
) -> Result<Vec<Observation>, String> {
    let mut findings = super::tool_errors::findings(run, recorded, whole_trace);
    if whole_trace {
        findings
            .extend(recorded.and_then(|capture| super::tool_dispatch_limit::finding(run, capture)));
    }
    for call in &run.calls {
        if let Some(status) = call.inference_error.as_ref().filter(|_| {
            call.decisions.is_empty()
                && call.completed_choice.is_none()
                && call.output_limit.is_empty()
        }) {
            findings.push(occurrence(
                "inference_error",
                json!([
                    "model-call-error",
                    run.source,
                    run.organization_id,
                    call.model
                ]),
                call,
                json!({"sources":[],"status_evidence":status,"model":call.model,
                       "request_evidence":call.recorded_request.as_ref().map(|request| &request.evidence)}),
            ));
        }
        if let Some(receipt) = call
            .prompt_processing
            .as_ref()
            .filter(|receipt| receipt.processed_tokens < receipt.rendered_tokens)
        {
            let mut detail = json!({"sources":[],"prompt_processing":receipt});
            if !call.output_limit.is_empty() {
                detail["finish_evidence"] = json!(call.output_limit);
            }
            findings.push(occurrence(
                "prompt_truncation",
                json!([
                    "prompt_truncation",
                    run.source,
                    run.organization_id,
                    call.model
                ]),
                call,
                detail,
            ));
        } else if !call.output_limit.is_empty() {
            findings.push(occurrence(
                "output_limit",
                json!([
                    "output-limit-v1",
                    run.source,
                    run.organization_id,
                    call.model
                ]),
                call,
                json!({"sources":[],"finish_evidence":call.output_limit,"model":call.model}),
            ));
        }
        if let Some(captured) = &call.render_check {
            render_findings(run, call, captured, &mut findings);
        }
        if let Some(detail) = a2context::answer_field::assess(run, call) {
            let group = json!([
                "answer_field",
                run.source,
                run.organization_id,
                run.user_id,
                call.model,
                detail["requested"],
                detail["cell"]["field"],
                detail["retrieval"].is_string()
            ]);
            findings.push(occurrence("answer_field", group, call, detail));
        }
        if let Some(detail) = a2context::scoped_observation::assess(run, call) {
            let group = json!([
                "scoped-observation-v1",
                run.source,
                run.organization_id,
                call.model,
                detail["contract"],
                detail["schema_digest"],
                detail["reason"]
            ]);
            findings.push(occurrence("scoped_observation", group, call, detail));
        }
        if let Some(detail) = a2context::answer_check::assess(call) {
            let group = json!([
                "answer-check-v1",
                run.source,
                run.organization_id,
                call.model,
                detail["check_id"],
                detail["check_version"],
                detail["reply"]["scope_pointer"],
                detail["reply"]["value_pointer"],
                detail["reason"]
            ]);
            findings.push(occurrence("answer_check", group, call, detail));
        }
        if let Some(claim) =
            replay::received_quantity::assess(call).filter(|c| c["present"] == false)
        {
            findings.push(occurrence(
                "missing_quantity",
                json!([
                    "received-extremum-v1",
                    run.source,
                    run.organization_id,
                    call.model,
                    claim["tool"],
                    claim["field"],
                    claim["operation"]
                ]),
                call,
                json!({"claim":claim,"sources":[]}),
            ));
        }
        findings.extend(super::capability::finding(run, call));
        findings.extend(super::citation::finding(run, call));
        findings.extend(super::reference_links::finding(run, call));
        findings.extend(super::citation_passages::finding(run, call));
        findings.extend(super::repeated_tool_error::finding(run, call));
        findings.extend(super::tool_proposal::findings(run, call));
        if let Some(issue) = super::tool_reference_score::witness(call) {
            let reason = match issue["matching_prior_calls"].as_u64() {
                None => "missing_id",
                Some(0) => "missing_invocation",
                Some(_) => "ambiguous_invocation",
            };
            findings.push(occurrence(
                "tool_reference",
                json!([
                    if issue["pointer"]
                        .as_str()
                        .is_some_and(|p| p.starts_with("/input/"))
                    {
                        "responses-tool-result-reference-v1"
                    } else {
                        "chat-tool-result-reference-v1"
                    },
                    run.source,
                    run.organization_id,
                    reason
                ]),
                call,
                json!({"reason":reason,"reference":issue,"sources":[]}),
            ));
        }
        if let Some(coverage) = a2context::preflight::verified_source_coverage(call) {
            findings.extend(source_gap(run, call, &coverage));
        }
        let mut rules = BTreeMap::<_, Vec<_>>::new();
        let mut texts = BTreeMap::<_, Vec<_>>::new();
        let assistant_tool_messages: BTreeSet<_> = call
            .context
            .iter()
            .filter(|item| {
                item.availability == Availability::Included
                    && item.evidence.field == "gen_ai.input.messages"
                    && item.kind == "tool_call"
                    && item.role.as_deref() == Some("assistant")
            })
            .filter_map(|item| item.evidence.message_index)
            .collect();
        for item in &call.context {
            if item.availability != Availability::Included {
                continue;
            }
            if let Some((rule, value)) = item
                .rule
                .as_ref()
                .and_then(|rule| Some((rule, rule.value.as_ref()?)))
            {
                rules
                    .entry((&rule.key, &rule.scope))
                    .or_default()
                    .push((item, value));
            }
            if let Some(text) = item.text.as_deref().filter(|text| !text.trim().is_empty()) {
                // Some exporters insert an empty-text marker alongside an assistant tool call.
                let empty_tool_message = text.trim_end() == "(no content)"
                    && item.kind == "text"
                    && item.role.as_deref() == Some("assistant")
                    && item.source_id.is_none()
                    && item.rule.is_none()
                    && item.evidence.field == "gen_ai.input.messages"
                    && item
                        .evidence
                        .message_index
                        .is_some_and(|index| assistant_tool_messages.contains(&index));
                if !empty_tool_message {
                    texts.entry(text).or_default().push(item);
                }
            }
        }
        for ((key, scope), mut entries) in rules {
            entries.sort_by_key(|(item, _)| (identity(run, item), item.id.as_str()));
            let (left, value) = entries[0];
            if let Some(&(right, other)) = entries.iter().find(|(_, other)| *other != value) {
                findings.push(occurrence("conflict", json!(["conflict", key, scope, identity(run, left), identity(run, right)]), call,
                    json!({"rule": key, "scope": scope, "sources": [source(left), source(right)],
                           "values": [preview(value), preview(other)], "declarations": entries.len()})));
            }
        }
        let fields = if texts.values().any(|items| {
            items.len() > 1 && items.iter().any(|item| item.request_fragment.is_some())
        }) {
            call.recorded_request
                .as_ref()
                .and_then(|body| serde_json::from_str(&body.body).ok())
                .map(|request| replay::request_field_matches(call, &request))
                .transpose()?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let pointers: BTreeMap<_, _> = fields
            .iter()
            .filter_map(|entry| {
                let [field] = entry.fields.as_slice() else {
                    return None;
                };
                Some((entry.context_id, field.pointer.as_str()))
            })
            .collect();
        for (text, mut entries) in texts {
            if entries.len() < 2 {
                continue;
            }
            entries.sort_by_key(|item| (identity(run, item), item.id.as_str()));
            let mut locations = BTreeSet::new();
            entries.retain(|item| {
                item.request_fragment.as_ref().is_none_or(|fragment| {
                    locations.insert((
                        fragment.pointer.as_str(),
                        fragment.text_range.start_byte,
                        fragment.text_range.end_byte,
                    ))
                })
            });
            entries.retain(|item| {
                item.request_fragment.is_some()
                    || (item.kind != "message" && item.evidence.field != "gen_ai.input.messages")
                    || !pointers
                        .get(item.id.as_str())
                        .is_some_and(|pointer| locations.contains(&(*pointer, 0, text.len())))
            });
            if entries.len() < 2 {
                continue;
            }
            let sources = entries
                .iter()
                .map(|item| identity(run, item))
                .collect::<Vec<_>>();
            let dialogue_only = entries.iter().all(|item| {
                item.source_id.is_none()
                    && matches!(item.role.as_deref(), Some("user" | "assistant"))
                    && matches!(item.kind.as_str(), "text" | "message")
                    && item.evidence.message_index.is_some()
            });
            findings.push(occurrence("duplicate", json!(["duplicate", digest(text), sources]), call,
                json!({"sources": [source(entries[0]), source(entries[1])], "copies": entries.len(), "dialogue_only": dialogue_only})));
        }
    }
    super::tool_proposal::attach(run, &mut findings);
    Ok(findings)
}

fn attach_workflow_error(
    run: &Run,
    failure: a2context::otlp::WorkflowFailure<'_>,
    findings: &mut Vec<Observation>,
) {
    let a2context::otlp::WorkflowFailure {
        boundary,
        response,
        failed_step,
    } = failure;
    let response_anchor = response.and_then(|call| {
        call.completed_choice
            .as_ref()
            .map(|choice| &choice.evidence)
            .or_else(|| call.output_limit.first())
            .or_else(|| call.decisions.first().map(|decision| &decision.evidence))
    });
    let detail = json!({
        "sources": [], "status_evidence": boundary.error, "reported_error": boundary.error_type,
        "end_evidence": boundary.evidence, "ended_at": boundary.ended_at, "last_response": response_anchor,
        "application_reply_captured": boundary.response.is_some(),
    });
    if let Some(step) = failed_step {
        if let Some(item) = findings.iter_mut().find(|item| {
            item.call_id == step.id && matches!(item.kind, "tool_error" | "inference_error")
        }) {
            item.detail["workflow_status"] = detail;
            item.action = super::recommendations::action(item.kind, &item.detail);
        }
        return;
    }
    let Some(call) = response else { return };
    let group = json!([
        "workflow-error-v1",
        run.source,
        run.organization_id,
        call.model,
        boundary.error_type.as_ref().map(|kind| &kind.name)
    ]);
    let mut item = occurrence("workflow_error", group, call, detail);
    item.observed = Some(boundary.ended_at);
    findings.push(item);
}

pub fn derive(
    run: &Run,
    reports: &[replay::Replay],
    activations: &[activation::Report],
    recorded: Option<&a2context::otlp::StoredTrace>,
) -> Result<Vec<Observation>, String> {
    let mut findings = if run.span_conversations.is_empty() {
        structural(run, recorded, true)?
    } else {
        // Structural checks may join several calls. Give each check only its own history.
        let mut groups = BTreeMap::new();
        for call in &run.calls {
            let scope = run.conversation_scope(&call.id);
            let view = groups.entry(scope).or_insert_with(|| Run {
                schema_version: run.schema_version,
                id: run.id.clone(),
                source: run.source.clone(),
                organization_id: run.organization_id.clone(),
                user_id: run.user_id.clone(),
                conversation_id: match scope {
                    a2context::ConversationScope::Conversation(id) => Some(id.to_owned()),
                    _ => None,
                },
                span_conversations: BTreeMap::new(),
                calls: Vec::new(),
                spans: Vec::new(),
            });
            view.calls.push(call.clone());
        }
        for span in &run.spans {
            if let Some(view) = groups.get_mut(&run.conversation_scope(&span.id)) {
                view.spans.push(span.clone());
            }
        }
        let mut observations = Vec::new();
        for view in groups.values() {
            observations.extend(structural(view, recorded, false)?);
        }
        observations
    };
    if let Some(failure) = recorded.and_then(|capture| capture.workflow_failure(run)) {
        attach_workflow_error(run, failure, &mut findings);
    }
    let structural_count = findings.len();
    findings.extend(
        reports
            .iter()
            .filter_map(|report| baseline_check(run, report)),
    );
    for call in &run.calls {
        super::recommendations::probes(run, call, reports, &mut findings);
    }
    super::recommendations::token_measurements(run, activations, &mut findings);
    super::recommendations::tool_mask_measurements(run, activations, &mut findings);
    let by_location: BTreeMap<_, _> = reports
        .iter()
        .map(|report| ((&report.location, report.id.as_str()), report))
        .collect();
    let mut layouts = BTreeMap::new();
    let mut captured_inputs = BTreeMap::new();
    for group in replay_effects::group(&[run], reports)? {
        for item in &group.occurrences {
            let Some(effect) = item.difference_pp else {
                continue;
            };
            let call = run
                .calls
                .iter()
                .find(|call| call.id == item.location.call_id)
                .ok_or("replay call is missing")?;
            let (edit, sources) = match &group.comparison.target {
                replay_effects::ComparisonTarget::Single(change) => ("individual", vec![change]),
                replay_effects::ComparisonTarget::Pair { pair } => ("joint", pair.iter().collect()),
                replay_effects::ComparisonTarget::Control {
                    target_edit,
                    control_edit,
                } => ("control", vec![target_edit, control_edit]),
            };
            let ids = match &item.target {
                replay_effects::OccurrenceTarget::Single { context_id } => vec![*context_id],
                replay_effects::OccurrenceTarget::Pair { context_ids, .. } => context_ids.to_vec(),
                replay_effects::OccurrenceTarget::Control {
                    target_context_id,
                    control_context_id,
                    ..
                } => vec![*target_context_id, *control_context_id],
            };
            let sources: Vec<_> = sources.iter().zip(ids)
                .map(|(change,id)| json!({"id": id,"source": change.source_id, "version": change.source_version, "role": change.context_role}))
                .collect();
            let report = by_location[&(item.location, item.replay_id)];
            let single_edits: Vec<_> = report.variants.iter().filter(|_| edit == "joint").map(|arm| {
                let proposal = super::outcomes::consistent(&arm.trials);
                json!({"id":arm.intervention.context_id,"replacement":arm.intervention.replacement.chars().take(200).collect::<String>(),
                    "summary":arm.summary,"difference_pp":arm.difference_pp,
                    "changed":proposal.zip(super::outcomes::consistent(&report.baseline)).map(|(edited,base)| edited!=base),
                    "proposal":proposal.map(super::outcomes::preview)})
            }).collect();
            let joint_only = edit == "joint"
                && effect != 0.0
                && report
                    .variants
                    .iter()
                    .all(|arm| arm.difference_pp == Some(0.0));
            let mut detail = json!({"effect_pp": effect, "measurement": item, "sources": sources, "edit": edit,
                       "runner": group.comparison.runner_id, "model": group.comparison.model,
                       "single_edits":single_edits, "joint_only":joint_only, "outcome": group.comparison.decision_label, "match_rule": group.comparison.match_rule,
                       "sampling_design": group.comparison.sampling_design});
            if replay::follow_through::is_experiment(report) {
                let Some(result) = replay::follow_through::effect(run, call, report) else {
                    continue;
                };
                detail["follow_through"] = result;
            }
            if report
                .variants
                .iter()
                .any(|v| v.intervention.operation == replay::Operation::SwapToolDefinitions)
            {
                if edit != "control" {
                    continue;
                }
                let Some(mut result) = replay::catalog_order::effect(run, call, report) else {
                    continue;
                };
                result["original_proposal"] = json!(
                    super::outcomes::consistent(&report.baseline).map(super::outcomes::preview)
                );
                result["edited_proposal"] =
                    json!(super::outcomes::consistent(&report.variants[0].trials)
                        .map(super::outcomes::preview));
                detail["catalog_order"] = result;
            }
            let input = if let Some(captured) = &call.recorded_request {
                use std::collections::btree_map::Entry;
                Some(match captured_inputs.entry(call.id.as_str()) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        entry.insert(super::variation::Input::new(call, captured)?)
                    }
                })
            } else {
                None
            };
            if edit == "joint" {
                detail["joint_input"] = json!(input.as_ref().map(|i| &i.digest));
                detail["joint_pattern"] =
                    json!(super::outcomes::joint_pattern(report).unwrap_or("unresolved"));
                if let Some(pair) = &report.pair {
                    detail["response_pair"] =
                        json!(super::outcomes::compare(&report.baseline, &pair.trials));
                }
                if let Some(trial) = super::order::trial(call, report) {
                    detail["order_test"] = trial;
                }
            }
            if let replay_effects::OccurrenceTarget::Single { context_id } = &item.target {
                if let Some(variant) = report
                    .variants
                    .iter()
                    .find(|v| v.intervention.context_id == *context_id)
                {
                    if let Some(input) = input {
                        input.annotate(&mut detail, &variant.intervention);
                    }
                    detail["response_pair"] =
                        json!(super::outcomes::compare(&report.baseline, &variant.trials));
                    if report.match_rule == replay::MatchRule::ToolCount {
                        let original = super::outcomes::stable_tool_count(&report.baseline);
                        let edited = super::outcomes::stable_tool_count(&variant.trials);
                        if let Some((original, edited)) =
                            original.zip(edited).filter(|(a, b)| a != b)
                        {
                            detail["tool_count_change"] = json!({"original":original,"edited":edited,
                                "pointer":variant.intervention.pointer,"trials":report.baseline.len()});
                        }
                    }
                    if variant.intervention.operation == replay::Operation::ReplaceJson
                        && report.match_rule == replay::MatchRule::KindAndLabel
                        && report.variants.len() == 1
                    {
                        if let Some(plan) = replay::catalog::plan(run, &call.id)
                            .filter(|p| p.case.interventions[0] == variant.intervention)
                        {
                            detail["catalog_edit"] = json!({
                                "tool":plan.reference.function,"unlisted":plan.reference.referenced_function,
                                "sentence":plan.reference.sentence,"pointer":plan.reference.description_pointer,"bytes":plan.reference.text_range,
                                "original_tools":super::outcomes::proposed_tools(&report.baseline),
                                "edited_tools":super::outcomes::proposed_tools(&variant.trials)
                            });
                        }
                    }
                    if let Some(change) = replay::value_edit::effect(run, call, report, variant) {
                        detail["value_edit"] = change;
                    }
                    if let Some(change) = replay::tool_order::effect(run, call, report) {
                        detail["tool_record_order"] = change;
                    }
                    if let Some(change) = replay::retrieval_expansion::effect(run, call, report) {
                        detail["retrieval_expansion"] = change;
                    }
                    if let Some(change) = replay::retrieval_order::effect(run, call, report) {
                        detail["retrieval_order"] = change;
                    } else if let Some((key, receipt)) =
                        replay::retrieval_order::presentation_receipt(run, call, report, variant)
                    {
                        detail[key] = receipt;
                    }
                    detail["baseline_answer"] =
                        json!(super::replacement::consistent_answer(&report.baseline));
                    detail["edited_answer"] =
                        json!(super::replacement::consistent_answer(&variant.trials));
                }
                if run.organization_id.is_some() {
                    let layout = layouts
                        .entry(call.id.as_str())
                        .or_insert_with(|| super::history::Layout::new(call));
                    if let Some(prior) = layout
                        .as_ref()
                        .and_then(|l| l.observation(run, report, context_id))
                    {
                        detail["prior"] = prior;
                    }
                }
            }
            findings.push(occurrence(
                "replay",
                json!(["replay", group.key]),
                call,
                detail,
            ));
        }
    }
    if !reports.is_empty() {
        let (structural, measurements) = findings.split_at_mut(structural_count);
        super::conflict::annotate(run, structural, measurements);
    }
    super::replacement::compare(run, reports, &mut findings);
    Ok(findings)
}

fn preview(value: &Value) -> String {
    let text = value.to_string();
    let mut chars = text.chars();
    let mut preview = chars.by_ref().take(120).collect::<String>();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_tool_message_placeholders_stay_in_evidence_without_a_duplicate_finding() {
        let input = vec![
            json!({"role":"assistant","parts":[{"type":"text","content":"(no content)"},
                {"type":"tool_call","id":"first","name":"lookup","arguments":{}}]}),
            json!({"role":"assistant","parts":[{"type":"text","content":"(no content)"},
                {"type":"tool_call","id":"second","name":"lookup","arguments":{}}]}),
            json!({"role":"assistant","parts":[{"type":"text","content":"(no content)\n\n"},
                {"type":"tool_call","id":"third","name":"lookup","arguments":{}}]}),
            json!({"role":"assistant","parts":[{"type":"text","content":"(no content)\n\n"},
                {"type":"tool_call","id":"fourth","name":"lookup","arguments":{}}]}),
            json!({"role":"assistant","parts":[{"type":"text","content":"(no content)"}]}),
            json!({"role":"assistant","parts":[{"type":"text","content":"(no content)"}]}),
        ];
        let document = json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
            "traceId":"11111111111111111111111111111111","spanId":"1111111111111111",
            "attributes":[
                {"key":"gen_ai.operation.name","value":{"stringValue":"chat"}},
                {"key":"gen_ai.input.messages","value":{"stringValue":json!(input).to_string()}}
            ]
        }]}]}]});
        let [run]: [Run; 1] = a2context::otlp::import(&document)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(run.calls[0].context.len(), 10);
        let observations = derive(&run, &[], &[], None).unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].kind, "duplicate");
        assert_eq!(observations[0].detail["sources"][0]["id"], "input:4:0");
        assert_eq!(observations[0].detail["sources"][1]["id"], "input:5:0");
    }

    /// Regenerate the pinned eight-session retail sample using docs/guide.md.
    #[test]
    #[ignore = "requires data/exgentic-evidence.json from the public retail sample"]
    fn public_retail_recommendations() {
        let file = std::fs::File::open("data/exgentic-evidence.json").unwrap();
        let runs: Vec<Run> = serde_json::from_reader(file).unwrap();
        let mut calls = 0;
        let mut repeats = 0;
        let mut repeated_calls = BTreeSet::new();
        let mut repeated_conversations = BTreeSet::new();
        for run in &runs {
            calls += run.calls.len();
            for observation in derive(run, &[], &[], None).unwrap() {
                assert_eq!(observation.kind, "duplicate");
                assert_eq!(observation.detail["dialogue_only"], true);
                repeated_calls.insert((&run.id, observation.call_id));
                repeated_conversations.insert(&run.conversation_id);
                repeats += 1;
            }
        }
        assert_eq!(
            (
                calls,
                repeats,
                repeated_calls.len(),
                repeated_conversations.len()
            ),
            (99, 101, 83, 8)
        );
        // Reconstruct what the dashboard could show after the same number of calls per session.
        let mut store = super::super::Store::open(std::path::Path::new(":memory:")).unwrap();
        for (depth, expected) in [(1, 0), (2, 0), (4, 8), (usize::MAX, 8)] {
            let mut prefix = runs.clone();
            for run in &mut prefix {
                run.calls.truncate(depth);
            }
            store.seed(&prefix, &[], &[], &[], 1).unwrap();
            let scope = BTreeMap::new();
            let impact = store.list("impact", &scope).unwrap();
            let gaps = store
                .list("conversations-without-findings", &scope)
                .unwrap();
            let findings = impact["conversations"].as_u64().unwrap();
            assert_eq!(findings, expected);
            assert_eq!(impact["captured_conversations"], 8);
            assert_eq!(impact["without_findings"], 8 - findings);
            assert_eq!(gaps["rows"].as_array().unwrap().len() as u64, 8 - findings);
            assert_eq!(impact["proposal_outcomes"]["no_pair"], findings);
            eprintln!("{} captured calls, {findings}/8 conversations with findings, 0/8 with comparable proposals",
                prefix.iter().map(|r| r.calls.len()).sum::<usize>());
        }
    }
}
