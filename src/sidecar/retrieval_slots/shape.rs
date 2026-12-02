//! Compare requests after removing source-bound document lines and isolating the query.
use super::super::{findings::digest, tool_handoffs::timestamp};
use a2context::{Availability, Run};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Serialize, Deserialize)]
pub(super) struct Sample {
    pub call: String,
    pub retrieval: String,
    pub decision: String,
    pub pointer: String,
    pub query: String,
    pub answer_hash: String,
    pub short_answer: Option<String>,
    pub query_end: usize,
    pub slot: Option<(bool, usize)>, // Relative to the text before or after the query.
    pub documents: usize,
    pub document_bytes: Option<[usize; 2]>,
    #[serde(default)]
    pub passage_preview: Option<String>,
}

pub(super) fn extract(run: &Run, scope: &str, workflow: &str) -> Option<(String, i64, Sample)> {
    let mut retrievals = run.calls.iter().filter(|c| c.retrieval.is_some());
    let source = retrievals.next()?;
    let mut receivers = run.calls.iter().filter(|c| c.recorded_request.is_some());
    let call = receivers.next()?;
    let start = timestamp(call.started_at.as_deref())?;
    let end = timestamp(source.ended_at.as_deref())?;
    if retrievals.next().is_some()
        || receivers.next().is_some()
        || run.conversation_scope(&source.id) != run.conversation_scope(&call.id)
        || source.id == call.id
        || source.trace_id.is_none()
        || source.trace_id != call.trace_id
        || timestamp(source.started_at.as_deref())? > end
        || end > start
    {
        return None;
    }
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let answer = decision.outcome.as_str()?;
    let capture = call.recorded_request.as_ref()?;
    if decision.kind != "model_output"
        || answer.contains("__REDACTED__")
        || capture.body.len() > 512 * 1024
        || capture.body.contains("__REDACTED__")
    {
        return None;
    }
    let mut queries = source
        .context
        .iter()
        .filter(|x| x.kind == "retrieval_query");
    let q = queries.next()?.text.as_deref()?;
    if q.trim().is_empty() || q.len() > 4096 || queries.next().is_some() {
        return None;
    }
    let mut body: Value = serde_json::from_str(&capture.body).ok()?;
    if body.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let messages = body["messages"].as_array_mut()?;
    let mut field = None;
    for (i, m) in messages.iter().enumerate() {
        let text = m["content"].as_str()?;
        if let Some(lo) = text.find(q) {
            if field.is_some() || text.rfind(q) != Some(lo) {
                return None;
            }
            field = Some((i, lo));
        }
    }
    let (index, query_start) = field?;
    let query_end = query_start + q.len();
    let text = messages[index]["content"].as_str()?;
    let documents = &source.retrieval.as_ref()?.documents;
    if documents.len() > 64 {
        return None;
    }
    let mut ranges = Vec::with_capacity(documents.len());
    for doc in documents {
        let value = doc.text.as_deref()?;
        if value.is_empty() || doc.availability != Availability::Included {
            return None;
        }
        let lo = text.find(value)?;
        if text.rfind(value) != Some(lo) {
            return None;
        }
        ranges.push((lo, lo + value.len()));
    }
    ranges.sort_unstable();
    let mut before = text[..query_start].to_owned();
    let mut after = text[query_end..].to_owned();
    let mut slot = None;
    let mut document_bytes = None;
    let mut passage_preview = None;
    if let (Some(&(lo, _)), Some(&(_, hi))) = (ranges.first(), ranges.last()) {
        if (lo != 0 && !text[..lo].ends_with('\n'))
            || !text[hi..].starts_with('\n')
            || ranges
                .windows(2)
                .any(|p| text.get(p[0].1..p[1].0) != Some("\n"))
        {
            return None;
        }
        let end = hi + 1;
        if end <= query_start {
            before.replace_range(lo..end, "");
            slot = Some((false, lo));
        } else if lo >= query_end {
            after.replace_range(lo - query_end..end - query_end, "");
            slot = Some((true, lo - query_end));
        } else {
            return None;
        }
        document_bytes = Some([lo, hi]);
        passage_preview = Some(text[lo..ranges[0].1].chars().take(180).collect());
    }
    messages[index]["content"] = json!({"surrounding_query":[before,after]});
    let key = digest(
        json!([
            "retrieval_slot",
            scope,
            workflow,
            source.retrieval.as_ref()?.label,
            run.source,
            run.organization_id,
            run.user_id,
            call.model,
            body
        ])
        .to_string(),
    );
    Some((
        key,
        start.unix_timestamp(),
        Sample {
            call: call.id.clone(),
            retrieval: source.id.clone(),
            decision: decision.id.clone(),
            pointer: format!("/messages/{index}/content"),
            query: q.to_owned(),
            answer_hash: digest(answer),
            short_answer: (!answer.trim().is_empty() && answer.len() <= 128)
                .then(|| answer.to_owned()),
            query_end,
            slot,
            documents: documents.len(),
            document_bytes,
            passage_preview,
        },
    ))
}
