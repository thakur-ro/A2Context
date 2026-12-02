//! Localize matching exception events using parentage and event time.
use super::{ExceptionFingerprint, RecordedSpan, Spans};
use crate::{Call, PropagatedException};
use std::collections::BTreeSet;

fn bounds(s: &RecordedSpan) -> Option<(i128, i128)> {
    let (start, end) = (s.start?, s.end?);
    (start <= end).then_some((start, end))
}

fn event(s: &RecordedSpan) -> Option<(&ExceptionFingerprint, usize, i128)> {
    let exception = s.exception.as_ref()?;
    let (index, at) = exception.location?;
    let (start, end) = bounds(s)?;
    (start <= at && at <= end).then_some((exception, index, at))
}

pub(super) fn ancestors<'a>(spans: &'a Spans, mut id: &'a str) -> Option<Vec<&'a str>> {
    let mut path = Vec::new();
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(id) {
            return None;
        }
        path.push(id);
        let (_, child) = spans.get(id)?;
        let Some(parent) = child.parent_span_id.as_deref() else {
            return Some(path);
        };
        let (start, end) = bounds(child)?;
        let (left, right) = bounds(&spans.get(parent)?.1)?;
        if start < left || end > right {
            return None;
        }
        id = parent;
    }
}

fn last_tool_response(id: &str, span: &RecordedSpan) -> Option<crate::ReceivedToolResponse> {
    let field = "gen_ai.input.messages";
    let messages = crate::genai::array_field(&span.attrs, field).ok()?;
    let message = messages.last()?;
    if !matches!(message["role"].as_str(), Some("tool" | "user")) {
        return None;
    }
    let [part] = message["parts"].as_array()?.as_slice() else {
        return None;
    };
    if part["type"] != "tool_call_response" {
        return None;
    }
    let invocation = part["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)?;
    let result = part
        .get("response")
        .or_else(|| part.get("result"))
        .or_else(|| part.get("content"))?;
    if result.is_null() {
        return None;
    }
    let rendered;
    let text = if let Some(value) = result.as_str() {
        value
    } else {
        rendered = result.to_string();
        &rendered
    };
    if text.trim().is_empty() || text.contains("__REDACTED__") {
        return None;
    }
    let mut chars = text.chars();
    let excerpt = chars.by_ref().take(320).collect();
    Some(crate::ReceivedToolResponse {
        invocation: invocation.into(),
        excerpt,
        truncated: chars.next().is_some(),
        evidence: crate::Evidence {
            span_id: Some(id.into()),
            field: field.into(),
            message_index: Some(messages.len() - 1),
            part_index: Some(0),
        },
    })
}

pub(super) fn through_tool<'a>(
    spans: &'a Spans,
    calls: &[Call],
) -> Option<(&'a str, PropagatedException)> {
    if !calls.iter().any(|c| c.tool_error.is_some()) {
        return None;
    }
    let mut roots = spans
        .iter()
        .filter(|(_, (_, s))| s.parent_span_id.is_none());
    let (root, (_, top)) = roots.next()?;
    if roots.next().is_some() {
        return None;
    }
    let (failure, root_event, root_at) = event(top)?;
    let mut matches = BTreeSet::new();
    let mut longest = Vec::new();
    for (id, (_, s)) in spans {
        if id == root {
            continue;
        }
        let Some((error, _, at)) = event(s) else {
            continue;
        };
        if error.kind != failure.kind || error.digest != failure.digest {
            continue;
        }
        let path = ancestors(spans, id)?;
        if path.last().copied() != Some(root.as_str()) || at > root_at {
            return None;
        }
        matches.insert(id.as_str());
        if path.len() > longest.len() {
            longest = path;
        }
    }
    let leaf = *longest.first()?;
    if longest.iter().filter(|id| matches.contains(**id)).count() != matches.len() {
        return None;
    }
    let tool = longest.iter().copied().find(|id| {
        matches.contains(id) && calls.iter().any(|c| c.id == *id && c.tool_error.is_some())
    })?;
    // A wrapper can only re-report an exception after the inner event.
    let mut inner_at = None;
    for id in &longest {
        if matches.contains(id) {
            let (_, _, at) = event(&spans.get(*id)?.1)?;
            if inner_at.is_some_and(|inner| inner > at) {
                return None;
            }
            inner_at = Some(at);
        }
    }
    let stage = &spans.get(leaf)?.1;
    let (_, stage_event, at) = event(stage)?;
    let mut models = Vec::new();
    for (id, (_, s)) in spans {
        if !matches!(
            s.attrs["gen_ai.operation.name"].as_str(),
            Some("chat" | "generate_content" | "text_completion")
        ) {
            continue;
        }
        let path = ancestors(spans, id)?;
        if path.contains(&leaf) {
            models.push((id, s, bounds(s)?));
        }
    }
    models.sort_by_key(|(_, _, (_, end))| *end);
    let last = models
        .split_last()
        .and_then(|((id, s, (start, end)), earlier)| {
            (*end <= at && earlier.iter().all(|(_, _, (_, e))| e <= start)).then_some((*id, *s))
        });
    let reason = last.and_then(|(_, s)| {
        let outputs = crate::genai::array_field(&s.attrs, "gen_ai.output.messages").ok()?;
        let [choice] = outputs.as_slice() else {
            return None;
        };
        let reason = choice["finish_reason"].as_str()?;
        (choice["role"] == "assistant"
            && !reason.is_empty()
            && reason.len() <= 48
            && reason
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        .then(|| reason.to_owned())
    });
    Some((
        tool,
        PropagatedException {
            kind: failure.kind.clone(),
            root: root.clone(),
            root_event,
            stage: leaf.to_owned(),
            stage_name: stage.name.clone(),
            stage_event,
            model_span: last.map(|(id, _)| id.clone()),
            last_tool_response: last.and_then(|(id, span)| last_tool_response(id, span)),
            finish_reason: reason,
        },
    ))
}
