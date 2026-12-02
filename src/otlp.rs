//! Normalize captured OTLP spans and merge batches by trace and span ID.

mod catalogs;
mod propagation;
pub use catalogs::CATALOG_EXPANSION_LIMIT;

use crate::genai::{empty_call, optional_str, record_inference};
use crate::openinference::{self, Kind};
use crate::record_fields::Fields;
use crate::{
    Availability, Call, ContextItem, Decision, Evidence, Run, ToolResult, TraceSpan, SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Export {
    #[serde(default)]
    resource_spans: Vec<ResourceSpans>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceSpans {
    #[serde(default)]
    resource: Option<Resource>,
    #[serde(default)]
    scope_spans: Vec<ScopeSpans>,
}

#[derive(Default, Deserialize)]
struct Resource {
    #[serde(default)]
    attributes: Vec<Attribute>,
}

#[derive(Deserialize)]
struct ScopeSpans {
    #[serde(default)]
    spans: Vec<Span>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Span {
    #[serde(default)]
    events: Vec<SpanEvent>,
    #[serde(default)]
    status: Value,
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    name: Option<String>,
    start_time_unix_nano: Option<Value>,
    end_time_unix_nano: Option<Value>,
    #[serde(default)]
    attributes: Vec<Attribute>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpanEvent {
    time_unix_nano: Option<Value>,
    name: Option<String>,
    #[serde(default)]
    attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ExceptionFingerprint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location: Option<(usize, i128)>,
    kind: String,
    digest: String,
}

#[derive(Deserialize)]
struct Attribute {
    key: String,
    #[serde(default)]
    value: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RecordedSpan {
    // Preserve only list cardinality and its source when content capture is disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retrieval_count: Option<crate::RetrievalCount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exception: Option<ExceptionFingerprint>,
    // None for snapshots written before span status was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reported_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reported_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    output_limit: Vec<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catalog_source: Option<String>,
    /// Nanoseconds are kept for ordering before formatting timestamps for the inspector.
    start: Option<i128>,
    end: Option<i128>,
    parent_span_id: Option<String>,
    name: Option<String>,
    attrs: Value,
    organization_id: Option<String>,
    user_id: Option<String>,
    conversation_id: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

type Spans = BTreeMap<String, (usize, RecordedSpan)>;

/// Stored OTLP evidence for one trace, including spans that arrived before inference.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct StoredTrace(Spans);

#[derive(Debug, Serialize)]
pub struct WorkflowBoundary {
    pub ended_at: String,
    pub captured_spans: usize,
    pub evidence: Evidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_type: Option<crate::ToolErrorType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<WorkflowText>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<WorkflowText>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_segments: Option<Vec<WorkflowResponseSegment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_dispatch_limit: Option<WorkflowToolDispatchLimit>,
}

#[derive(Debug, Serialize)]
pub struct WorkflowToolDispatchLimit {
    pub evidence: Evidence,
    pub denials: Vec<ToolDispatchDenial>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolDispatchDenial {
    pub invocation: String,
    pub tool: String,
}

const TOOL_DISPATCH_LIMIT: &str = "a2context.tool_dispatch.limit";

fn workflow_tool_dispatch_limit(span: &str, attrs: &Value) -> Option<WorkflowToolDispatchLimit> {
    let text = attrs[TOOL_DISPATCH_LIMIT].as_str()?;
    if text.len() > 16 * 1024 {
        return None;
    }
    let denials: Vec<ToolDispatchDenial> = serde_json::from_str(text).ok()?;
    if !(1..=32).contains(&denials.len()) {
        return None;
    }
    let mut ids = BTreeSet::new();
    for item in &denials {
        if item.invocation.is_empty()
            || item.invocation.len() > 128
            || item.tool.is_empty()
            || item.tool.len() > 128
            || !ids.insert(&item.invocation)
        {
            return None;
        }
    }
    Some(WorkflowToolDispatchLimit {
        evidence: anchor(span, TOOL_DISPATCH_LIMIT),
        denials,
    })
}

#[derive(Debug, Serialize)]
pub struct WorkflowText {
    pub text: String,
    pub evidence: Evidence,
}

#[derive(Debug, Serialize)]
pub struct WorkflowResponseSegment {
    pub call: String,
    pub evidence: Evidence,
    /// UTF-8 byte range in the captured application response.
    pub bytes: [usize; 2],
}

pub struct WorkflowFailure<'a> {
    pub boundary: WorkflowBoundary,
    pub response: Option<&'a Call>,
    pub failed_step: Option<&'a Call>,
}

fn workflow_text(span_id: &str, attrs: &Value, field: &str) -> Option<WorkflowText> {
    let text = attrs[field].as_str()?;
    (text.len() <= 65_536 && text != "__REDACTED__" && !text.trim().is_empty()).then(|| {
        WorkflowText {
            text: text.to_owned(),
            evidence: anchor(span_id, field),
        }
    })
}

pub struct CapturePolicy<'a> {
    pub content: bool,
    pub metadata: &'a BTreeSet<String>,
}

#[derive(Default)]
pub struct Archive {
    traces: BTreeMap<String, Trace>,
}

struct Trace {
    spans: Spans,
    run: Option<Run>,
    last_update: usize,
}

/// The updates in a batch are validated together before any are applied.
pub struct Batch {
    traces: BTreeMap<String, Trace>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.traces.is_empty()
    }

    pub fn runs(&self) -> impl Iterator<Item = &Run> {
        self.traces.values().filter_map(|trace| trace.run.as_ref())
    }

    pub fn into_updates(self) -> impl Iterator<Item = (String, StoredTrace, Option<Run>)> {
        let mut updates: Vec<_> = self.traces.into_iter().collect();
        updates.sort_unstable_by_key(|(_, trace)| trace.last_update);
        updates
            .into_iter()
            .map(|(id, trace)| (format!("otlp:{id}"), StoredTrace(trace.spans), trace.run))
    }
}

impl StoredTrace {
    /// Rebuild the normalized evidence after an importer upgrade.
    pub fn normalize(&self, trace_id: &str) -> Result<Option<Run>, String> {
        normalize_trace(trace_id, &self.0, true)
    }

    /// Locate an exception whose message exactly matches a captured request field.
    pub fn matching_tool_exception(
        &self,
        execution: &str,
        request: &crate::RecordedRequest,
        pointer: &str,
    ) -> Option<(usize, &str)> {
        let (_, span) = self.0.get(execution)?;
        let (_, receiver) = self.0.get(request.evidence.span_id.as_deref()?)?;
        let event = span.exception.as_ref()?;
        let (index, timestamp) = event.location?;
        if span.reported_error != Some(true)
            || !genai_tool_span(&span.attrs, span.name.as_deref())
            || !(span.start?..=span.end?).contains(&timestamp)
            || request.evidence.field != "a2context.request.body"
            || receiver.attrs["a2context.request.body"].as_str()? != request.body
        {
            return None;
        }
        let field = crate::record_fields::at(&request.body, pointer)?;
        let message = serde_json::from_str::<String>(field.get()).ok()?;
        ((4..=4096).contains(&message.len())
            && crate::replay::sha256(message.as_bytes()) == event.digest)
            .then_some((index, &event.kind))
    }

    /// Locate the recorded end of one enclosing root, using the spans available now.
    pub fn workflow_boundary(&self, run: &Run) -> Option<WorkflowBoundary> {
        if !run.span_conversations.is_empty()
            || !run.calls.iter().any(|call| self.inference_span(&call.id))
        {
            return None;
        }
        let mut roots = self
            .0
            .iter()
            .filter(|(_, (_, span))| span.parent_span_id.is_none());
        let (root_id, (_, root)) = roots.next()?;
        if roots.next().is_some() || run.calls.iter().any(|call| &call.id == root_id) {
            return None;
        }
        let (start, end) = (root.start?, root.end?);
        if start > end {
            return None;
        }
        let mut children = BTreeMap::<&str, Vec<&str>>::new();
        for (id, (_, span)) in &self.0 {
            let Some(parent_id) = span.parent_span_id.as_deref() else {
                continue;
            };
            let (_, parent) = self.0.get(parent_id)?;
            let (start, end) = (span.start?, span.end?);
            if parent.start? > start || start > end || end > parent.end? {
                return None;
            }
            children.entry(parent_id).or_default().push(id);
        }
        let mut stack = vec![root_id.as_str()];
        let mut visited = 0;
        while let Some(id) = stack.pop() {
            visited += 1;
            stack.extend(children.remove(id).unwrap_or_default());
        }
        if visited != self.0.len() {
            return None;
        }
        let response = workflow_text(root_id, &root.attrs, "a2context.application.response");
        let response_segments = response
            .as_ref()
            .and_then(|reply| self.response_segments(run, &reply.text));
        let error = (root.reported_error == Some(true)).then(|| anchor(root_id, "status.code"));
        let error_type = error.as_ref().and_then(|_| {
            let name = root.attrs["error.type"]
                .as_str()
                .filter(|s| valid_error_type(s))?;
            Some(crate::ToolErrorType {
                name: name.to_owned(),
                evidence: anchor(root_id, "error.type"),
            })
        });
        Some(WorkflowBoundary {
            ended_at: format_time(end).ok()?,
            captured_spans: visited,
            evidence: anchor(root_id, "endTimeUnixNano"),
            error,
            error_type,
            task: workflow_text(root_id, &root.attrs, "a2context.application.task"),
            response,
            response_segments,
            tool_dispatch_limit: workflow_tool_dispatch_limit(root_id, &root.attrs),
        })
    }

    pub fn has_tool_dispatch_limit(&self) -> bool {
        self.0.values().any(|(_, span)| {
            span.parent_span_id.is_none() && span.attrs[TOOL_DISPATCH_LIMIT].is_string()
        })
    }

    /// A reported root error following a uniquely ordered recorded response or failed call.
    pub fn workflow_failure<'a>(&self, run: &'a Run) -> Option<WorkflowFailure<'a>> {
        if !self
            .0
            .values()
            .any(|(_, span)| span.parent_span_id.is_none() && span.reported_error == Some(true))
        {
            return None;
        }
        let boundary = self.workflow_boundary(run)?;
        boundary.error.as_ref()?;
        let mut last = None;
        let mut tied = false;
        for call in run
            .calls
            .iter()
            .filter(|call| self.inference_span(&call.id))
        {
            let end = self.0.get(&call.id)?.1.end?;
            match last {
                Some((_, prior)) if end < prior => (),
                Some((_, prior)) if end == prior => tied = true,
                _ => {
                    last = Some((call, end));
                    tied = false;
                }
            }
        }
        let (call, end) = last?;
        let root_end = self.0.get(boundary.evidence.span_id.as_deref()?)?.1.end?;
        let has_response = !call.decisions.is_empty()
            || call.completed_choice.is_some()
            || !call.output_limit.is_empty();
        if tied || end >= root_end {
            return None;
        }
        if !has_response && (call.inference_error.is_none() || boundary.response.is_some()) {
            return None;
        }
        // An enclosing tool can report an error after its own model call ends.
        let failed_branch = if has_response {
            Vec::new()
        } else {
            propagation::ancestors(&self.0, &call.id)?
        };
        let mut failures = run.calls.iter().filter(|other| {
            (other.tool_error.is_some() || other.inference_error.is_some())
                && (other.id == call.id || !failed_branch.contains(&other.id.as_str()))
                && self
                    .0
                    .get(&other.id)
                    .and_then(|(_, span)| span.end)
                    .is_some_and(|other_end| other_end >= end)
        });
        let failed_step = failures.next();
        if failures.next().is_some() {
            return None;
        }
        Some(WorkflowFailure {
            boundary,
            response: has_response.then_some(call),
            failed_step,
        })
    }

    fn response_segments(&self, run: &Run, response: &str) -> Option<Vec<WorkflowResponseSegment>> {
        let mut calls = Vec::new();
        for id in self.0.keys().filter(|id| self.inference_span(id)) {
            if calls.len() == 16 {
                return None;
            }
            let (_, span) = self.0.get(id)?;
            let call = run.calls.iter().find(|call| call.id == *id)?;
            calls.push((span.start?, span.end?, call));
        }
        calls.sort_unstable_by_key(|(start, _, _)| *start);
        let (_, _, final_call) = calls.last().copied()?;
        if calls.len() < 2 || final_call.completed_choice.as_ref()?.reason != "stop" {
            return None;
        }
        let mut lower = 0;
        let mut previous_end = None;
        let mut segments = Vec::new();
        let mut contributors = 0;
        for (start, end, call) in calls {
            call.completed_choice.as_ref()?;
            if start >= end
                || previous_end.is_some_and(|value| value > start)
                || call.inference_error.is_some()
            {
                return None;
            }
            previous_end = Some(end);
            let before = segments.len();
            for part in call
                .decisions
                .iter()
                .filter(|part| part.kind == "model_output")
            {
                let text = part.outcome.as_str()?;
                let upper = lower + text.len();
                if segments.len() == 32 || response.get(lower..upper) != Some(text) {
                    return None;
                }
                segments.push(WorkflowResponseSegment {
                    call: call.id.clone(),
                    evidence: part.evidence.clone(),
                    bytes: [lower, upper],
                });
                lower = upper;
            }
            contributors += usize::from(segments.len() > before);
        }
        (contributors >= 2 && lower == response.len() && segments.last()?.call == final_call.id)
            .then_some(segments)
    }

    /// Whether the recorded operation supplies an inference coverage denominator.
    pub fn inference_span(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|(_, span)| {
            let attrs = &span.attrs;
            if genai_tool_span(attrs, span.name.as_deref()) {
                return false;
            }
            let operation = attrs["gen_ai.operation.name"].as_str();
            matches!(
                operation,
                Some("chat" | "generate_content" | "text_completion")
            ) || (operation.is_none() && attrs.get("gen_ai.request.model").is_some())
                || openinference::kind(attrs) == Some(Kind::Llm)
        })
    }

    /// Whether the span records a tool execution, even without payload capture.
    pub fn tool_span(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|(_, span)| {
            genai_tool_span(&span.attrs, span.name.as_deref())
                || openinference::kind(&span.attrs) == Some(Kind::Tool)
        })
    }

    /// Export the captured inference inputs understood by preflight for one span.
    /// The original serialized request is preserved for digest verification.
    pub fn pending_request(&self, id: &str) -> Option<crate::preflight::Request> {
        let (_, span) = self.0.get(id)?;
        let attrs = span.attrs.as_object()?;
        let captured = |key| {
            if key == catalogs::FIELD {
                catalogs::value(span, &self.0)
            } else {
                crate::span_metadata::attribute(attrs, key).map(|(_, value)| value)
            }
        };
        captured(crate::span_metadata::REQUEST)?;
        let mut attributes: Map<String, Value> = [
            crate::span_metadata::REQUEST,
            "gen_ai.request.model",
            "gen_ai.input.messages",
            "gen_ai.system_instructions",
            "gen_ai.tool.definitions",
        ]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), captured(key)?.clone())))
        .collect();
        if let Some(raw) = captured("a2context.context.semantics") {
            let mut declarations: Value = match raw.as_str() {
                Some(encoded) => serde_json::from_str(encoded).ok()?,
                None => raw.clone(),
            };
            declarations
                .as_object_mut()?
                .retain(|key, _| matches!(key.as_str(), "version" | "context" | "request_sources"));
            attributes.insert("a2context.context.semantics".into(), declarations);
        }
        Some(crate::preflight::Request {
            version: 1,
            scope: None,
            attributes,
        })
    }

    pub fn metadata(&self) -> BTreeMap<String, String> {
        let mut visible = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for (_, span) in self.0.values() {
            for (key, value) in &span.metadata {
                if visible
                    .insert(key.clone(), value.clone())
                    .is_some_and(|old| old != *value)
                {
                    ambiguous.insert(key.as_str());
                }
            }
        }
        visible.retain(|key, _| !ambiguous.contains(key.as_str()));
        // Remote child services should not erase the workflow of a single recorded root.
        if ambiguous.contains("service.name") {
            let mut roots = self
                .0
                .values()
                .filter(|(_, span)| span.parent_span_id.is_none());
            if let (Some((_, root)), None) = (roots.next(), roots.next()) {
                if let Some(service) = root.metadata.get("service.name").filter(|s| !s.is_empty()) {
                    visible.insert("service.name".into(), service.clone());
                }
            }
        }
        visible
    }
}

/// Accept one export request or an array of export requests (including decoded JSONL).
pub fn import(document: &Value) -> Result<Vec<Run>, String> {
    let archive = Archive::default();
    let batch = archive.prepare(document)?;
    let runs: Vec<_> = batch
        .traces
        .into_values()
        .filter_map(|trace| trace.run)
        .collect();
    if runs.is_empty() {
        return Err("the OTLP export contains no supported GenAI or OpenInference spans".into());
    }
    Ok(runs)
}

impl Archive {
    pub fn runs(&self) -> impl Iterator<Item = &Run> {
        self.traces.values().filter_map(|trace| trace.run.as_ref())
    }

    pub fn commit(&mut self, batch: Batch) {
        self.traces.extend(batch.traces);
    }

    pub fn prepare(&self, document: &Value) -> Result<Batch, String> {
        prepare(document, None, |id| {
            Ok(self
                .traces
                .get(id)
                .map(|trace| StoredTrace(trace.spans.clone()))
                .unwrap_or_default())
        })
    }
}

/// Merge a batch against trace snapshots loaded on demand, applying capture policy before storage.
pub fn prepare_stored(
    document: &Value,
    policy: &CapturePolicy<'_>,
    mut load: impl FnMut(&str) -> Result<StoredTrace, String>,
) -> Result<Batch, String> {
    prepare(document, Some(policy), |id| load(&format!("otlp:{id}")))
}

fn prepare(
    document: &Value,
    policy: Option<&CapturePolicy<'_>>,
    mut load: impl FnMut(&str) -> Result<StoredTrace, String>,
) -> Result<Batch, String> {
    let exports = document
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(document));
    let mut updates = BTreeMap::<String, Spans>::new();
    let mut changed = BTreeMap::new();
    let mut position = 0;
    for (index, value) in exports.iter().enumerate() {
        let export: Export = serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid OTLP export {}: {error}", index + 1))?;
        for resource in export.resource_spans {
            let resource_attrs = decode_attrs(
                resource
                    .resource
                    .as_ref()
                    .map(|resource| resource.attributes.as_slice())
                    .unwrap_or_default(),
            )?;
            for scope in resource.scope_spans {
                for span in scope.spans {
                    position += 1;
                    let trace_id = normalize_id(&span.trace_id, 32, "traceId")?;
                    let span_id = normalize_id(&span.span_id, 16, "spanId")?;
                    let mut attrs = decode_attrs(&span.attributes)?;
                    let metadata = policy
                        .map(|policy| {
                            policy
                                .metadata
                                .iter()
                                .map(String::as_str)
                                .chain(["service.name"])
                                .filter_map(|key| {
                                    let value =
                                        attrs.get(key).or_else(|| resource_attrs.get(key))?;
                                    let value = match value {
                                        Value::String(value) => value.clone(),
                                        Value::Bool(_) | Value::Number(_) => value.to_string(),
                                        _ => return None,
                                    };
                                    (value.len() <= 200).then(|| (key.to_owned(), value))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let operation = attrs["gen_ai.operation.name"].as_str();
                    let explicit_tool = genai_tool_span(&attrs, span.name.as_deref());
                    let kind = openinference::kind(&attrs);
                    let tool_span = !inference_operation(operation)
                        && (explicit_tool || kind == Some(Kind::Tool));
                    let model_span = inference_operation(operation)
                        || (!explicit_tool && kind == Some(Kind::Llm))
                        || (!tool_span
                            && operation.is_none()
                            && attrs.get("gen_ai.request.model").is_some());
                    let failed =
                        span.status["code"] == 2 || span.status["code"] == "STATUS_CODE_ERROR";
                    let is_root = span.parent_span_id.as_deref().is_none_or(str::is_empty);
                    let exception = (policy.is_none_or(|p| p.content) && failed)
                        .then(|| fingerprint(&span.events))
                        .flatten();
                    let mut record = RecordedSpan {
                        retrieval_count: None,
                        catalog_source: None,
                        reported_ok: tool_span.then_some(
                            span.status["code"] == 1 || span.status["code"] == "STATUS_CODE_OK",
                        ),
                        reported_error: (tool_span
                            || model_span
                            || (is_root && failed)
                            || (!is_root
                                && (attrs["error.type"].is_string() || exception.is_some())
                                && policy.is_none_or(|p| p.content)))
                        .then_some(failed),
                        exception,
                        output_limit: Vec::new(),
                        start: parse_time(span.start_time_unix_nano.as_ref())
                            .map_err(|error| format!("span {span_id}: {error}"))?,
                        end: parse_time(span.end_time_unix_nano.as_ref())
                            .map_err(|error| format!("span {span_id}: {error}"))?
                            .filter(|end| *end != 0),
                        name: span.name.filter(|name| !name.is_empty()),
                        parent_span_id: span
                            .parent_span_id
                            .filter(|id| !id.is_empty())
                            .map(|id| id.to_ascii_lowercase()),
                        organization_id: identity(
                            &attrs,
                            &resource_attrs,
                            "a2context.organization.id",
                        ),
                        user_id: identity(&attrs, &resource_attrs, "a2context.user.id")
                            .or_else(|| openinference::scope_id(&attrs, "user.id")),
                        conversation_id: optional_str(&attrs, "gen_ai.conversation.id")
                            .or_else(|| openinference::scope_id(&attrs, "session.id")),
                        metadata,
                        attrs: Value::Null,
                    };
                    if policy.is_some_and(|policy| !policy.content) {
                        if model_span {
                            record.output_limit =
                                crate::genai::output_limits(&attrs, &span_id, false);
                        }
                        record.retrieval_count = openinference::retrieval_count(&attrs, &span_id);
                        record.name = None;
                        attrs
                            .as_object_mut()
                            .expect("decoded attributes")
                            .retain(|key, _| {
                                matches!(
                                    key.as_str(),
                                    "gen_ai.operation.name"
                                        | "gen_ai.request.model"
                                        | "openinference.span.kind"
                                        | "llm.model_name"
                                        | "a2context.turn.id"
                                        | "nexusweave.turn.id"
                                )
                            });
                    }
                    record.attrs = attrs;
                    if policy.is_some() && updates.len() >= 64 && !updates.contains_key(&trace_id) {
                        return Err(
                            "sidecar export exceeds 64 trace IDs. Send smaller batches.".into()
                        );
                    }
                    let spans = match updates.entry(trace_id.clone()) {
                        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            entry.insert(load(&trace_id)?.0)
                        }
                    };
                    if let Some((_, prior)) = spans.get(&span_id) {
                        catalogs::match_retry(&mut record, prior, spans)
                            .map_err(|_| format!("conflicting copies of OTLP span {span_id}"))?;
                    }
                    if let Some((_, existing)) = spans.get_mut(&span_id) {
                        if existing.retrieval_count.is_none() && record.retrieval_count.is_some() {
                            existing.retrieval_count.clone_from(&record.retrieval_count);
                            changed.insert(trace_id.clone(), position);
                        }
                        if existing.exception.is_none() && record.exception.is_some() {
                            existing.exception.clone_from(&record.exception);
                            changed.insert(trace_id.clone(), position);
                        }
                        if let (Some(old), Some(new)) = (&mut existing.exception, &record.exception)
                        {
                            if old.kind == new.kind
                                && old.digest == new.digest
                                && old.location.is_none()
                                && new.location.is_some()
                            {
                                old.location = new.location;
                                changed.insert(trace_id.clone(), position);
                            }
                        }
                        if existing.reported_error.is_none() && record.reported_error.is_some() {
                            existing.reported_error = record.reported_error;
                            changed.insert(trace_id.clone(), position);
                        }
                        if existing.reported_ok.is_none() && record.reported_ok.is_some() {
                            existing.reported_ok = record.reported_ok;
                            changed.insert(trace_id.clone(), position);
                        }
                        if existing.output_limit.is_empty() && !record.output_limit.is_empty() {
                            existing.output_limit.clone_from(&record.output_limit);
                            changed.insert(trace_id.clone(), position);
                        }
                        if existing != &record {
                            return Err(format!("conflicting copies of OTLP span {span_id}"));
                        }
                    } else {
                        if policy.is_some() && spans.len() >= 512 {
                            return Err("sidecar trace exceeds 512 spans".into());
                        }
                        changed.insert(trace_id, position);
                        spans.insert(span_id, (spans.len(), record));
                    }
                }
            }
        }
    }

    let mut expansion = catalogs::Expansion::default();
    let traces = updates
        .into_iter()
        .filter_map(|(id, spans)| {
            changed
                .get(&id)
                .map(|&last_update| (id, spans, last_update))
        })
        .map(|(trace_id, mut spans, last_update)| {
            if policy.is_some() {
                catalogs::compact(&mut spans, &mut expansion)?;
            }
            let run = normalize_trace(&trace_id, &spans, policy.is_some())?;
            Ok((
                trace_id,
                Trace {
                    spans,
                    run,
                    last_update,
                },
            ))
        })
        .collect::<Result<_, String>>()?;
    Ok(Batch { traces })
}

fn normalize_trace(trace_id: &str, spans: &Spans, all_spans: bool) -> Result<Option<Run>, String> {
    let mut ordered: Vec<_> = spans.iter().collect();
    ordered.sort_by_key(|(_, (position, span))| (span.start.is_none(), span.start, *position));
    let mut calls = Vec::new();
    for (id, (_, span)) in &ordered {
        if let Some(call) = normalize_span(trace_id, id, span, spans)? {
            calls.push(call);
        }
    }
    if calls.is_empty() {
        return Ok(None);
    }
    let mut conversations = spans
        .values()
        .filter_map(|(_, s)| s.conversation_id.as_ref());
    let first = conversations.next();
    let mixed = conversations.any(|id| Some(id) != first);
    let mut propagation = propagation::through_tool(spans, &calls);
    let trace_spans = if all_spans
        || mixed
        || ordered
            .iter()
            .any(|(_, (_, span))| span.parent_span_id.is_some())
    {
        ordered
            .into_iter()
            .map(|(id, (_, span))| {
                Ok(TraceSpan {
                    propagated_exception: if propagation
                        .as_ref()
                        .is_some_and(|(tool, _)| tool == id)
                    {
                        propagation.take().map(|(_, witness)| witness)
                    } else {
                        None
                    },
                    returned_exception: returned_exception(span, spans),
                    nested_error_type: nested_error_type(span, spans).map(str::to_owned),
                    id: id.clone(),
                    parent_span_id: span.parent_span_id.clone(),
                    name: span.name.clone(),
                    started_at: span.start.map(format_time).transpose()?,
                })
            })
            .collect::<Result<_, String>>()?
    } else {
        Vec::new()
    };
    let run = Run {
        schema_version: SCHEMA_VERSION,
        id: format!("otlp:{trace_id}"),
        source: "otlp".to_owned(),
        organization_id: agreeing(spans, trace_id, "organization", |span| {
            &span.organization_id
        })?,
        user_id: agreeing(spans, trace_id, "user", |span| &span.user_id)?,
        conversation_id: first.filter(|_| !mixed).cloned(),
        span_conversations: if mixed {
            spans
                .iter()
                .filter_map(|(id, (_, span))| Some((id.clone(), span.conversation_id.clone()?)))
                .collect()
        } else {
            BTreeMap::new()
        },
        calls,
        spans: trace_spans,
    };
    crate::validate(&run)?;
    Ok(Some(run))
}

fn valid_error_type(kind: &str) -> bool {
    (3..=200).contains(&kind.len())
        && kind.bytes().any(|c| c.is_ascii_alphabetic())
        && kind
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
}

fn fingerprint(events: &[SpanEvent]) -> Option<ExceptionFingerprint> {
    let mut exceptions = events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.name.as_deref() == Some("exception"));
    let (index, event) = exceptions.next()?;
    if exceptions.next().is_some() {
        return None;
    }
    let attr = |key: &str| {
        let mut a = event.attributes.iter().filter(|a| a.key == key);
        let value = a.next()?.value["stringValue"].as_str()?;
        a.next().is_none().then_some(value)
    };
    let kind = attr("exception.type")?;
    let message = attr("exception.message")?;
    (valid_error_type(kind) && (4..=4096).contains(&message.len())).then(|| ExceptionFingerprint {
        location: parse_time(event.time_unix_nano.as_ref())
            .ok()
            .flatten()
            .map(|at| (index, at)),
        kind: kind.into(),
        digest: crate::replay::sha256(message.as_bytes()),
    })
}

fn failed_child_parent<'a>(span: &RecordedSpan, spans: &'a Spans) -> Option<&'a RecordedSpan> {
    if span.reported_error != Some(true) {
        return None;
    }
    let (_, parent) = spans.get(span.parent_span_id.as_ref()?)?;
    let (start, end) = (span.start?, span.end?);
    (parent.start? <= start && start <= end && end <= parent.end?).then_some(parent)
}

fn nested_error_type<'a>(span: &'a RecordedSpan, spans: &Spans) -> Option<&'a str> {
    failed_child_parent(span, spans)?;
    span.attrs["error.type"]
        .as_str()
        .filter(|s| valid_error_type(s))
}

fn returned_exception(span: &RecordedSpan, spans: &Spans) -> Option<crate::ReturnedException> {
    let event = span.exception.as_ref()?;
    let parent = failed_child_parent(span, spans)?;
    if !genai_tool_span(&parent.attrs, parent.name.as_deref()) {
        return None;
    }
    let text = parent.attrs["gen_ai.tool.call.result"].as_str()?;
    let message_start = |decoded: &str| {
        [Some(0), decoded.strip_prefix("Error: ").map(|_| 7)]
            .into_iter()
            .flatten()
            .find(|&start| {
                (4..=4096).contains(&(decoded.len() - start))
                    && crate::replay::sha256(&decoded.as_bytes()[start..]) == event.digest
            })
    };
    if let Some(start) = message_start(text) {
        return Some(crate::ReturnedException {
            kind: event.kind.clone(),
            bytes: [start, text.len()],
            result_pointer: None,
        });
    }
    // MCP can wrap an exception message in a single text content block.
    // Require unique fields and locate the original escaped bytes in the result.
    let [Fields(fields)] = serde_json::from_str::<[Fields<'_>; 1]>(text).ok()?;
    let field = |name| {
        fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, raw)| raw.get())
    };
    if serde_json::from_str::<String>(field("type")?).ok()? != "text" {
        return None;
    }
    let literal = field("text")?;
    let decoded = serde_json::from_str::<String>(literal).ok()?;
    let start = message_start(&decoded)?;
    let encoded = literal.strip_prefix('"')?.strip_suffix('"')?;
    if start > 0 && !encoded.starts_with("Error: ") {
        return None;
    }
    let offset = (encoded.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
    Some(crate::ReturnedException {
        kind: event.kind.clone(),
        bytes: [offset + start, offset + encoded.len()],
        result_pointer: Some("/0/text".into()),
    })
}

fn genai_tool_span(attrs: &Value, name: Option<&str>) -> bool {
    if let Some(operation) = attrs.get("gen_ai.operation.name") {
        return operation == "execute_tool";
    }
    // Pydantic AI emits the operation in the span name. The tool name and
    // invocation ID must also be present to distinguish it from a label.
    name.and_then(|name| name.strip_prefix("execute_tool "))
        .filter(|name| !name.is_empty())
        .is_some_and(|name| {
            attrs["gen_ai.tool.name"].as_str() == Some(name)
                && optional_str(attrs, "gen_ai.tool.call.id").is_some()
        })
}

fn inference_operation(operation: Option<&str>) -> bool {
    matches!(
        operation,
        Some("chat" | "generate_content" | "text_completion")
    )
}

fn normalize_span(
    trace_id: &str,
    id: &str,
    span: &RecordedSpan,
    spans: &Spans,
) -> Result<Option<Call>, String> {
    let resolved = catalogs::attributes(span, spans)?;
    let attrs = resolved.as_ref();
    let operation = attrs["gen_ai.operation.name"].as_str();
    let explicit_inference = inference_operation(operation);
    let explicit_tool = genai_tool_span(attrs, span.name.as_deref());
    let use_openinference = openinference::kind(attrs).filter(|kind| {
        if explicit_inference {
            return *kind == Kind::Llm
                && ![
                    "gen_ai.input.messages",
                    "gen_ai.input.messages_ref",
                    "gen_ai.output.messages",
                    "gen_ai.system_instructions",
                    "gen_ai.tool.definitions",
                ]
                .iter()
                .any(|field| attrs.get(field).is_some());
        }
        if explicit_tool {
            return *kind == Kind::Tool
                && attrs.get("gen_ai.tool.call.id").is_none()
                && attrs.get("gen_ai.tool.call.result").is_none()
                && attrs.get("gen_ai.tool.call.arguments").is_none();
        }
        true
    });
    let is_inference = explicit_inference
        || (!explicit_tool && operation.is_none() && attrs.get("gen_ai.request.model").is_some());
    if !is_inference && !explicit_tool && use_openinference.is_none() {
        return Ok(None);
    }

    let time = span.start.map(format_time).transpose()?;
    let mut call = empty_call(id, Some(trace_id.to_owned()), time);
    call.ended_at = span.end.map(format_time).transpose()?;
    if span.reported_ok == Some(true) && (explicit_tool || use_openinference == Some(Kind::Tool)) {
        call.tool_ok = Some(anchor(id, "status.code"));
    }
    if span.reported_error == Some(true) && (explicit_tool || use_openinference == Some(Kind::Tool))
    {
        call.tool_error = Some(anchor(id, "status.code"));
        if let Some(name) = span.attrs["error.type"]
            .as_str()
            .filter(|s| valid_error_type(s))
        {
            call.tool_error_type = Some(crate::ToolErrorType {
                name: name.to_owned(),
                evidence: anchor(id, "error.type"),
            });
        }
    }
    if use_openinference.map_or(is_inference, |kind| kind == Kind::Llm) {
        if span.reported_error == Some(true) {
            call.inference_error = Some(anchor(id, "status.code"));
        }
        call.output_limit = if span.output_limit.is_empty() {
            crate::genai::output_limits(attrs, id, true)
        } else {
            span.output_limit.clone()
        };
    }
    if explicit_tool || use_openinference == Some(Kind::Tool) {
        let field = "gen_ai.tool.call.arguments";
        if let Some(value) = attrs.get(field).filter(|value| match value {
            Value::String(text) => text.len() <= 65_536 && !text.is_empty(),
            Value::Object(_) => value.to_string().len() <= 65_536,
            _ => false,
        }) {
            call.executed_tool_arguments = Some(crate::ExecutedToolArguments {
                value: value.clone(),
                evidence: anchor(id, field),
            });
        }
        let field = "a2context.tool.binding";
        if let Some(raw) = attrs.get(field).and_then(Value::as_str) {
            call.tool_binding = crate::tool_arguments::binding(raw, anchor(id, field));
        }
        let field = "a2context.tool.native_definition";
        if let Some(raw) = attrs
            .get(field)
            .and_then(Value::as_str)
            .filter(|s| s.len() <= 65_536)
        {
            if let Ok(definition @ Value::Object(_)) = serde_json::from_str(raw) {
                call.native_tool_definition = Some(crate::NativeToolDefinition {
                    definition,
                    evidence: anchor(id, field),
                });
            }
        }
    }
    call.turn_id = crate::span_metadata::string(attrs, "a2context.turn.id").map(str::to_owned);
    if let Some(kind) = use_openinference {
        openinference::record(&mut call, attrs, span.name.as_deref(), kind);
        if let Some(retrieval) = &mut call.retrieval {
            retrieval.reported_count = span
                .retrieval_count
                .clone()
                .or_else(|| openinference::retrieval_count(attrs, id));
        }
        if kind != Kind::Tool {
            crate::span_metadata::apply(&mut call, attrs, str::to_owned);
        }
        Ok(Some(call))
    } else if is_inference {
        let mut call =
            record_inference(call, attrs).map_err(|error| format!("span {id}: {error}"))?;
        if attrs.get("openinference.span.kind").is_none()
            || openinference::kind(attrs) == Some(Kind::Llm)
        {
            openinference::record_received_documents(&mut call, attrs);
        }
        if !call
            .context
            .iter()
            .any(|item| item.evidence.field == "gen_ai.input.messages")
        {
            if let Some(reference) = optional_str(attrs, "gen_ai.input.messages_ref") {
                call.context.push(ContextItem {
                    id: "input-reference".into(),
                    kind: "external_context".into(),
                    role: None,
                    text: None,
                    content_reference: None,
                    document_identity: None,
                    request_fragment: None,
                    source_id: Some(reference),
                    source_version: None,
                    authority: None,
                    availability: Availability::Unknown,
                    evidence: anchor(id, "gen_ai.input.messages_ref"),
                    rule: None,
                });
            }
        }
        crate::span_metadata::apply(&mut call, attrs, str::to_owned);
        Ok(Some(call))
    } else {
        let result_field = "gen_ai.tool.call.result";
        let outcome = attrs
            .get(result_field)
            .filter(|value| !value.is_null())
            .cloned();
        let tool_name = "gen_ai.tool.name";
        let tool_label = optional_str(attrs, tool_name);
        let label_field = if tool_label.is_some() {
            tool_name
        } else {
            "name"
        };
        let label = tool_label
            .or_else(|| span.name.clone())
            .unwrap_or_else(|| "Tool execution".into());
        if outcome.is_some() || attrs.get(tool_name).is_some() || span.name.is_some() {
            call.decisions.push(Decision {
                id: "tool_result".into(),
                kind: "tool_execution".into(),
                label,
                outcome: outcome.clone().unwrap_or(Value::Null),
                evidence: anchor(
                    id,
                    if outcome.is_some() {
                        result_field
                    } else {
                        label_field
                    },
                ),
                tool_call_id: None,
                applies_to: None,
            });
        }
        let id_field = "gen_ai.tool.call.id";
        if let Some(tool_call_id) = optional_str(attrs, id_field) {
            let evidence_field = if outcome.is_some() {
                result_field
            } else {
                id_field
            };
            call.tool_results.push(ToolResult {
                tool_call_id,
                outcome,
                evidence: anchor(id, evidence_field),
            });
        }
        Ok(Some(call))
    }
}

fn anchor(id: &str, field: &str) -> Evidence {
    Evidence {
        span_id: Some(id.to_owned()),
        field: field.to_owned(),
        message_index: None,
        part_index: None,
    }
}

fn identity(attrs: &Value, resource: &Value, field: &str) -> Option<String> {
    crate::span_metadata::string(attrs, field)
        .or_else(|| crate::span_metadata::string(resource, field))
        .map(str::to_owned)
}

fn agreeing(
    spans: &BTreeMap<String, (usize, RecordedSpan)>,
    trace: &str,
    label: &str,
    select: impl Fn(&RecordedSpan) -> &Option<String>,
) -> Result<Option<String>, String> {
    let mut recorded = spans.values().filter_map(|(_, span)| select(span).as_ref());
    let first = recorded.next();
    if recorded.any(|value| Some(value) != first) {
        return Err(format!(
            "conflicting {label} identifiers in OTLP trace {trace}"
        ));
    }
    Ok(first.cloned())
}

fn normalize_id(value: &str, length: usize, field: &str) -> Result<String, String> {
    if value.len() != length
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(format!(
            "invalid OTLP {field}, expected {length} hexadecimal characters"
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn parse_time(value: Option<&Value>) -> Result<Option<i128>, String> {
    value
        .filter(|value| !value.is_null())
        .map(|value| {
            let time = match value {
                Value::String(text) => text.parse::<u64>().ok(),
                value => value.as_u64(),
            };
            time.map(i128::from)
                .ok_or_else(|| "invalid startTimeUnixNano".to_owned())
        })
        .transpose()
}

fn format_time(nanos: i128) -> Result<String, String> {
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(|error| error.to_string())?
        .format(&Rfc3339)
        .map_err(|error| error.to_string())
}

fn decode_attrs(attributes: &[Attribute]) -> Result<Value, String> {
    let values = attributes
        .iter()
        .map(|attribute| decode_value(&attribute.value).map(|value| (attribute.key.clone(), value)))
        .collect::<Result<Map<_, _>, _>>()?;
    Ok(Value::Object(values))
}

fn decode_value(value: &Value) -> Result<Value, String> {
    if let Some(array) = value.get("arrayValue") {
        let members = array["values"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        return members
            .iter()
            .map(decode_value)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array);
    }
    if let Some(list) = value.get("kvlistValue") {
        let entries: Vec<Attribute> = serde_json::from_value(
            list["values"]
                .as_array()
                .cloned()
                .map(Value::Array)
                .unwrap_or_else(|| Value::Array(Vec::new())),
        )
        .map_err(|error| error.to_string())?;
        return decode_attrs(&entries);
    }
    if let Some(number) = value.get("intValue") {
        return number
            .as_i64()
            .or_else(|| number.as_str()?.parse().ok())
            .map(Value::from)
            .ok_or_else(|| "invalid OTLP intValue".into());
    }
    Ok(["stringValue", "boolValue", "doubleValue", "bytesValue"]
        .into_iter()
        .find_map(|field| value.get(field))
        .cloned()
        .unwrap_or(Value::Null))
}
