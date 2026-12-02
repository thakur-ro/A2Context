//! Identify a dated measurement in a document that can be located in the model request.
use crate::{
    document_handoffs::request::{request_evidence, Location},
    record_fields::Fields,
    Availability, Call, Run,
};
use serde::Serialize;
use serde_json::{Number, Value};
use std::collections::BTreeMap;
use time::{Date, Month};

/// One observation with its measurement, other identifying fields and captured locations.
#[derive(Serialize)]
pub struct DatedRecord<'a> {
    pub date: String,
    pub date_field: String,
    pub measurement: String,
    pub value: Number,
    pub identity: BTreeMap<String, String>,
    pub document: &'a str,
    pub retrieval: &'a str,
    pub pointer: String,
    pub bytes: [usize; 2],
    pub question: &'a str,
    pub question_pointer: String,
}

/// Parse an entire calendar day in extended ISO format.
pub fn iso_day(value: &str) -> Option<Date> {
    let b = value.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return None;
    }
    Date::from_calendar_date(
        value[..4].parse().ok()?,
        Month::try_from(value[5..7].parse::<u8>().ok()?).ok()?,
        value[8..].parse().ok()?,
    )
    .ok()
}

/// Extract a flat record only when the retrieval query and document each have a unique witness.
pub fn received<'a>(run: &'a Run, call: &'a Call) -> Option<DatedRecord<'a>> {
    let mut sources = run
        .calls
        .iter()
        .filter_map(|c| c.retrieval.as_ref().map(|r| (c, r)));
    let (source, retrieval) = sources.next()?;
    let [doc] = retrieval.documents.as_slice() else {
        return None;
    };
    let text = doc.text.as_deref()?;
    if sources.next().is_some()
        || doc.availability != Availability::Included
        || text.len() > 4096
        || !text.trim_start().starts_with('{')
    {
        return None;
    }
    let fields: Fields = serde_json::from_str(text).ok()?;
    if !(3..=20).contains(&fields.0.len()) {
        return None;
    }
    let mut day = None;
    let mut metric = None;
    let mut identity = BTreeMap::new();
    for (key, raw) in fields.0 {
        if key.is_empty() || key.len() > 128 {
            return None;
        }
        match serde_json::from_str(raw.get()).ok()? {
            Value::String(v) if iso_day(&v).is_some() => {
                if day.is_some()
                    || !matches!(
                        key.as_str(),
                        "date"
                            | "as_of"
                            | "effective_date"
                            | "observation_date"
                            | "observed_on"
                            | "recorded_on"
                            | "report_date"
                    )
                {
                    return None;
                }
                day = Some((key, v));
            }
            Value::Number(n) if metric.is_none() => metric = Some((key, n)),
            Value::String(v) if !v.is_empty() && v.len() <= 128 => {
                identity.insert(key, v);
            }
            _ => return None,
        }
    }
    let (date_field, date) = day?;
    let (measurement, value) = metric?;
    let capture = &call.recorded_request.as_ref()?.body;
    if identity.is_empty() || capture.len() > 128 * 1024 || capture.contains("__REDACTED__") {
        return None;
    }
    let mut queries = source
        .context
        .iter()
        .filter(|x| x.kind == "retrieval_query");
    let q = queries.next()?;
    let question = q.text.as_deref()?;
    if queries.next().is_some() || question.is_empty() || question.len() > 1600 {
        return None;
    }
    let evidence = request_evidence(run, call);
    if evidence.source_limit_reached || evidence.unordered_retrievals != 0 {
        return None;
    }
    let [query, record] = evidence.sources.as_slice() else {
        return None;
    };
    if query.retrieval_call != source.id
        || query.item != q.id
        || record.item != doc.id
        || record.retrieval_call != source.id
    {
        return None;
    }
    let Location::Unique { pointer, bytes } = &record.location else {
        return None;
    };
    let Location::Unique {
        pointer: qp,
        bytes: qb,
    } = &query.location
    else {
        return None;
    };
    let body: Value = serde_json::from_str(capture).ok()?;
    let messages = body["messages"].as_array()?;
    let (i, user) = messages
        .iter()
        .enumerate()
        .find(|(_, m)| m["role"] == "user")?;
    if messages.iter().filter(|m| m["role"] == "user").count() != 1
        || messages
            .iter()
            .any(|m| !matches!(m["role"].as_str(), Some("system" | "developer" | "user")))
        || !body["previous_response_id"].is_null()
        || !body["conversation"].is_null()
        || qp != &format!("/messages/{i}/content")
        || user["content"] != question
        || *qb != [0, question.len()]
    {
        return None;
    }
    Some(DatedRecord {
        date,
        date_field,
        measurement,
        value,
        identity,
        document: &doc.document_identity.as_ref()?.id,
        retrieval: &source.id,
        pointer: pointer.clone(),
        bytes: *bytes,
        question,
        question_pointer: qp.clone(),
    })
}
