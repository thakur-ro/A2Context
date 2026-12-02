//! Compare a typed reply with an application check recorded in the same provider request.
use crate::{
    record_fields::{at, string_scope},
    scoped_observation::Decimal,
    Call, Evidence, RequestFragment,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue, Value};

pub(crate) const ATTRIBUTE: &str = "a2context.answer.check";
const MAX_FRAGMENT: usize = 4096;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Captured {
    pub evidence: Evidence,
    report: Receipt,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    check_id: String,
    check_version: String,
    request_sha256: String,
    target: RequestFragment,
    result: RequestFragment,
    reply_scope: String,
    reply_value: String,
}

pub(crate) fn capture(raw: &Value, evidence: Evidence) -> Option<Captured> {
    let raw = raw.as_str()?;
    if raw.len() > MAX_FRAGMENT {
        return None;
    }
    let report: Receipt = serde_json::from_str(raw).ok()?;
    report.target.validate().ok()?;
    report.result.validate().ok()?;
    (report.version == 1
        && [&report.check_id, &report.check_version]
            .iter()
            .all(|s| !s.trim().is_empty() && s.len() <= 128)
        && report.request_sha256.len() == 64
        && crate::replay::valid_pointer(&report.reply_scope)
        && crate::replay::valid_pointer(&report.reply_value)
        && report.reply_scope != report.reply_value
        && (report.target.pointer != report.result.pointer
            || report.target.text_range.disjoint(report.result.text_range)))
    .then_some(Captured { evidence, report })
}

#[derive(PartialEq, Eq)]
enum Scalar {
    Null,
    Boolean(bool),
    Text(String),
    Number(Decimal),
}

impl Scalar {
    fn parse(raw: &RawValue) -> Option<Self> {
        match raw.get() {
            "null" => Some(Self::Null),
            "true" => Some(Self::Boolean(true)),
            "false" => Some(Self::Boolean(false)),
            text if text.starts_with('"') => serde_json::from_str(text).ok().map(Self::Text),
            _ => Decimal::parse(raw)?.map(Self::Number),
        }
    }

    fn display(&self) -> String {
        match self {
            Self::Null => "null".into(),
            Self::Boolean(value) => value.to_string(),
            Self::Text(value) => json!(value).to_string(),
            Self::Number(value) => value.text(),
        }
    }
}

fn fragment(fragment: &RequestFragment, body: &str) -> Option<String> {
    let field = at(body, &fragment.pointer)?;
    let decoded: String = serde_json::from_str(field.get()).ok()?;
    let text = decoded.get(fragment.text_range.bytes())?;
    (text.len() <= MAX_FRAGMENT && !text.contains("__REDACTED__")).then(|| text.to_owned())
}

/// Compare explicit values and scopes. Missing, clipped, or ambiguous evidence leaves the check unresolved.
pub fn assess(call: &Call) -> Option<Value> {
    let check = call.answer_check.as_ref()?;
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let answer = decision.outcome.as_str()?;
    let request = call.recorded_request.as_ref()?;
    if decision.kind != "model_output"
        || call.completed_choice.as_ref()?.reason != "stop"
        || call.inference_error.is_some()
        || call
            .prompt_processing
            .as_ref()
            .is_some_and(|r| r.processed_tokens < r.rendered_tokens)
        || answer.len() > 8192
        || request.body.len() > 512 * 1024
        || answer.contains("__REDACTED__")
    {
        return None;
    }
    let report = &check.report;
    if report.request_sha256 != crate::replay::sha256(request.body.as_bytes()) {
        return None;
    }
    let target = fragment(&report.target, &request.body)?;
    let result = fragment(&report.result, &request.body)?;
    let scope = string_scope(&target)?;
    if string_scope(at(&result, "/scope")?.get())? != scope {
        return None;
    }
    let expected = Scalar::parse(at(&result, "/value")?)?;
    let returned_scope = string_scope(at(answer, &report.reply_scope)?.get())?;
    let returned = Scalar::parse(at(answer, &report.reply_value)?)?;
    let reason = if scope != returned_scope {
        "scope_mismatch"
    } else if expected != returned {
        "value_mismatch"
    } else {
        return None;
    };
    Some(json!({
        "sources":[], "reason":reason, "check_id":report.check_id, "check_version":report.check_version,
        "declaration":check.evidence, "request":request.evidence,
        "target":{"scope":scope,"fragment":report.target},
        "result":{"value":expected.display(),"fragment":report.result,"text":result},
        "reply":{"value":returned.display(),"scope":returned_scope,"scope_pointer":report.reply_scope,
                 "value_pointer":report.reply_value,"text":answer,"evidence":decision.evidence}
    }))
}
