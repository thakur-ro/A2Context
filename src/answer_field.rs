//! Locate a literal reply from a different field than the one explicitly named in the question.
use crate::{
    document_handoffs::request::{request_evidence, Location},
    record_fields::Fields,
    Call, Run,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::LazyLock};

static LEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*(what|which)\s+((is|was)\s+(the\s+)?)?").unwrap());
static TAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(\s+(has|had|have|is|was|were|are|did|do|does|won|wins|came|comes|of|for|in|with|that)\b|\s*\?\s*$)").unwrap()
});

struct Part<'a> {
    text: &'a str,
    pointer: String,
    start: usize,
    document: Option<&'a str>,
}

struct Input<'a> {
    question: Part<'a>,
    rows: Vec<Part<'a>>,
    retrieval: Option<&'a str>,
}

fn fragments(body: &Value) -> Option<Input<'_>> {
    let messages = body["messages"].as_array()?;
    let last = messages.last()?;
    if last["role"] != "user" {
        return None;
    }
    let text = last["content"].as_str()?;
    let (records, question) = text.rsplit_once('\n')?;
    let pointer = format!("/messages/{}/content", messages.len() - 1);
    let mut rows = Vec::new();
    let mut start = 0;
    for line in records.split('\n') {
        if rows.len() == 128 || !line.trim_start().starts_with('{') {
            return None;
        }
        rows.push(Part {
            text: line,
            pointer: pointer.clone(),
            start,
            document: None,
        });
        start += line.len() + 1;
    }
    Some(Input {
        question: Part {
            text: question,
            pointer,
            start,
            document: None,
        },
        rows,
        retrieval: None,
    })
}

fn retrieved<'a>(run: &'a Run, call: &'a Call, body: &'a Value) -> Option<Input<'a>> {
    let bindings = request_evidence(run, call);
    if bindings.source_limit_reached || bindings.unordered_retrievals != 0 {
        return None;
    }
    let id = bindings.sources.first()?.retrieval_call;
    let source = run.calls.iter().find(|s| s.id == id)?;
    let docs = &source.retrieval.as_ref()?.documents;
    let mut queries = source
        .context
        .iter()
        .filter(|c| c.kind == "retrieval_query");
    let query = queries.next()?;
    if queries.next().is_some() || docs.is_empty() || bindings.sources.len() != docs.len() + 1 {
        return None;
    }
    let mut parts = Vec::new();
    for (item, loc) in std::iter::once(query).chain(docs).zip(bindings.sources) {
        let Location::Unique { pointer, bytes } = loc.location else {
            return None;
        };
        if loc.retrieval_call != id || loc.item != item.id {
            return None;
        }
        let text = body.pointer(&pointer)?.as_str()?.get(bytes[0]..bytes[1])?;
        parts.push(Part {
            text,
            pointer,
            start: bytes[0],
            document: item.document_identity.as_ref().map(|d| d.id.as_str()),
        });
    }
    let mut parts = parts.into_iter();
    Some(Input {
        question: parts.next()?,
        rows: parts.collect(),
        retrieval: Some(id),
    })
}

fn object(text: &str) -> Option<Fields<'_>> {
    let data = if let Some(t) = text.strip_prefix("Row ") {
        let (n, raw) = t.split_once(' ')?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw
    } else {
        text
    };
    let fields: Fields<'_> = serde_json::from_str(data).ok()?;
    (fields.0.len() <= 100).then_some(fields)
}

fn scalar(value: Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn overlapping_names(left: &str, right: &str) -> bool {
    let words = |name: &str| {
        name.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
    };
    let (left, right) = (words(left), words(right));
    let (short, long) = if left.len() <= right.len() {
        (&left, &right)
    } else {
        (&right, &left)
    };
    short.is_empty() || long.windows(short.len()).any(|window| window == short)
}

fn requested_header<'a>(question: &str, keys: &'a BTreeSet<String>) -> Option<&'a str> {
    let mut matches = keys.iter().filter(|key| {
        !key.trim().is_empty()
            && key.len() <= 160
            && question
                .get(..key.len())
                .is_some_and(|s| s.to_lowercase() == key.to_lowercase())
            && TAIL.is_match(&question[key.len()..])
    });
    let header = matches.next()?;
    matches.next().is_none().then_some(header)
}

// A header can also begin an entity name, as in “the University of Akron’s enrollment”.
fn names_possessor(question: &str, header: &str, value: &str) -> bool {
    value.len() > header.len()
        && question
            .get(..value.len())
            .is_some_and(|s| s.to_lowercase() == value.to_lowercase())
        && ["'s ", "’s "]
            .iter()
            .any(|suffix| question[value.len()..].starts_with(suffix))
}

/// The returned member offsets include the JSON literal's quotes when the value is a string.
/// The comparison identifies a field match. It does not select a replacement answer.
pub fn assess(run: &Run, call: &Call) -> Option<Value> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let answer = decision.outcome.as_str()?;
    let capture = call.recorded_request.as_ref()?;
    if decision.kind != "model_output"
        || answer.is_empty()
        || answer != answer.trim()
        || answer.len() > 120
        || answer.contains("__REDACTED__")
        || capture.body.len() > 512 * 1024
        || capture.body.contains("__REDACTED__")
    {
        return None;
    }
    let body: Value = serde_json::from_str(&capture.body).ok()?;
    if body.get("n").is_some_and(|n| n != 1) {
        return None;
    }
    let input = if run.calls.iter().any(|c| c.retrieval.is_some()) {
        retrieved(run, call, &body)?
    } else {
        fragments(&body)?
    };
    let q = input.question.text;
    if q.len() > 1600 {
        return None;
    }
    let at = LEAD.find(q)?.end();
    let (first, rest) = input.rows.split_first()?;
    let first_fields = object(first.text)?;
    let schema: BTreeSet<String> = first_fields.0.iter().map(|(key, _)| key.clone()).collect();
    let target = requested_header(&q[at..], &schema)?;
    let remaining = rest.iter().map(|row| Some((row, object(row.text)?)));
    let mut match_row = None;
    for entry in std::iter::once(Some((first, first_fields))).chain(remaining) {
        let (row, fields) = entry?;
        if fields.0.len() != schema.len() || fields.0.iter().any(|(k, _)| !schema.contains(k)) {
            return None;
        }
        let mut neighbor = None;
        let mut hit = None;
        for (key, raw) in fields.0 {
            let v: Value = serde_json::from_str(raw.get()).ok()?;
            if v.is_null() {
                continue;
            }
            let value = scalar(v)?;
            let start =
                (raw.get().as_ptr() as usize).checked_sub(row.text.as_ptr() as usize)? + row.start;
            let bytes = [start, start + raw.get().len()];
            if key == target {
                if value.to_lowercase() == answer.to_lowercase()
                    || names_possessor(&q[at..], target, &value)
                {
                    return None;
                }
                if value.len() <= 180 && !matches!(value.trim(), "" | "?" | "-" | "—") {
                    neighbor = Some((value, bytes));
                }
            } else if value == answer {
                if hit.is_some() || match_row.is_some() || overlapping_names(target, &key) {
                    return None;
                }
                hit = Some((key, bytes));
            }
        }
        if let Some((field, bytes)) = hit {
            let (near, near_bytes) = neighbor?;
            match_row = Some(
                json!({"field":field,"bytes":bytes,"neighbor":near,"neighbor_bytes":near_bytes,
                        "pointer":row.pointer,"document":row.document}),
            );
        }
    }
    let start = input.question.start + at;
    Some(
        json!({"requested":target,"question":q,"question_bytes":[start,start+target.len()],
        "question_pointer":input.question.pointer,"answer":answer,"cell":match_row?,"retrieval":input.retrieval,
        "decision":decision.id,"output_evidence":decision.evidence,"request_evidence":capture.evidence,"sources":[]}),
    )
}
