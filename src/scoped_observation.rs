//! Compare a structured answer with the unique delivered observation for its declared scope.
use crate::{
    document_handoffs::request::{request_evidence, Location, SourceMatch},
    record_fields::string_scope,
    Call, Run,
};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use std::collections::BTreeMap;

const MAX_ENVELOPE_BYTES: usize = 4096;

#[derive(Deserialize)]
struct Target<'a> {
    #[serde(borrow)]
    scope: &'a RawValue,
    display: Display,
}

#[derive(Deserialize)]
struct Display {
    unit: String,
    scale_power: i32,
    decimal_places: Option<i32>,
}

#[derive(Deserialize)]
struct Observation<'a> {
    #[serde(borrow)]
    scope: &'a RawValue,
    #[serde(borrow)]
    value: &'a RawValue,
    status: Option<&'a str>,
}

impl Observation<'_> {
    fn value(&self) -> Option<Option<Decimal>> {
        let value = Decimal::parse(self.value)?;
        let state = if value.is_some() {
            "reported"
        } else {
            "unavailable"
        };
        self.status
            .is_none_or(|status| status == state)
            .then_some(value)
    }
}

fn scope(raw: &RawValue) -> Option<BTreeMap<String, String>> {
    string_scope(raw.get()).filter(|fields| fields.len() >= 2)
}

// Keep the exact JSON decimal for comparison, including values beyond f64's exact range.
#[derive(PartialEq, Eq)]
pub(crate) struct Decimal {
    coefficient: i128,
    places: i32,
}

impl Decimal {
    fn normalized(mut coefficient: i128, mut places: i32) -> Self {
        if coefficient == 0 {
            places = 0;
        } else {
            while coefficient % 10 == 0 {
                coefficient /= 10;
                places -= 1;
            }
        }
        Self {
            coefficient,
            places,
        }
    }

    pub(crate) fn parse(raw: &RawValue) -> Option<Option<Self>> {
        let text = raw.get();
        if text == "null" {
            return Some(None);
        }
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if !(-60..=60).contains(&exponent) || whole.len() + fraction.len() > 38 {
            return None;
        }
        let coefficient = format!("{whole}{fraction}").parse::<i128>().ok()?;
        Some(Some(Self::normalized(
            coefficient,
            fraction.len() as i32 - exponent,
        )))
    }

    fn display(self, policy: &Display) -> Self {
        let places = self.places + policy.scale_power;
        let Some(precision) = policy.decimal_places.filter(|&p| p < places) else {
            return Self::normalized(self.coefficient, places);
        };
        let Some(divisor) = 10_i128.checked_pow((places - precision) as u32) else {
            return Self::normalized(0, 0);
        };
        let mut rounded = self.coefficient / divisor;
        if (self.coefficient % divisor).abs() >= divisor / 2 {
            rounded += self.coefficient.signum();
        }
        Self::normalized(rounded, precision)
    }

    pub(crate) fn text(&self) -> String {
        let digits = self.coefficient.abs().to_string();
        let sign = if self.coefficient < 0 { "-" } else { "" };
        if self.places <= 0 {
            return format!("{sign}{digits}{}", "0".repeat((-self.places) as usize));
        }
        let places = self.places as usize;
        if digits.len() <= places {
            return format!("{sign}0.{}{digits}", "0".repeat(places - digits.len()));
        }
        let (whole, fraction) = digits.split_at(digits.len() - places);
        format!("{sign}{whole}.{fraction}")
    }
}

fn fragment<'a>(source: &SourceMatch<'_>, body: &'a Value) -> Option<&'a str> {
    let Location::Unique {
        pointer,
        bytes: [start, end],
    } = &source.location
    else {
        return None;
    };
    let text = body.pointer(pointer)?.as_str()?.get(*start..*end)?;
    (text.len() <= MAX_ENVELOPE_BYTES).then_some(text)
}

fn envelope<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.strip_prefix(prefix).unwrap_or(text)
}

/// Detect disagreement in a completed JSON response with an explicitly scoped request.
/// All values come from captured text and each input must have one exact delivery location.
pub fn assess(run: &Run, call: &Call) -> Option<Value> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let answer = decision.outcome.as_str()?;
    let capture = call.recorded_request.as_ref()?;
    if decision.kind != "model_output"
        || call.completed_choice.as_ref()?.reason != "stop"
        || call.inference_error.is_some()
        || !run.calls.iter().any(|source| source.retrieval.is_some())
        || answer.len() > MAX_ENVELOPE_BYTES
        || capture.body.len() > 512 * 1024
        || answer.contains("__REDACTED__")
        || capture.body.contains("__REDACTED__")
    {
        return None;
    }
    let body = capture.parse().ok()?;
    let format = &body["response_format"];
    let contract = &format["json_schema"];
    let name = contract["name"].as_str()?;
    if format["type"] != "json_schema"
        || contract["strict"] != true
        || !contract["schema"].is_object()
        || name.is_empty()
        || name.len() > 128
    {
        return None;
    }
    let reply: Observation<'_> = serde_json::from_str(answer).ok()?;
    let reported = reply.value()?;
    let mut reply_scope = scope(reply.scope)?;
    let reply_unit = reply_scope.remove("unit")?;

    let bindings = request_evidence(run, call);
    if bindings.source_limit_reached || bindings.unordered_retrievals > 0 {
        return None;
    }
    let (target_location, locations) = bindings.sources.split_first()?;
    let retrieval = run
        .calls
        .iter()
        .find(|source| source.id == target_location.retrieval_call)?;
    let documents = &retrieval.retrieval.as_ref()?.documents;
    let mut queries = retrieval
        .context
        .iter()
        .filter(|input| input.kind == "retrieval_query");
    if target_location.item != queries.next()?.id
        || queries.next().is_some()
        || documents.is_empty()
        || documents.len() != locations.len()
    {
        return None;
    }
    let target_text = fragment(target_location, &body)?;
    let target: Target<'_> = serde_json::from_str(envelope(target_text, "Request ")).ok()?;
    let mut requested = scope(target.scope)?;
    let display = &target.display;
    if display.unit.trim().is_empty()
        || !(-18..=18).contains(&display.scale_power)
        || display
            .decimal_places
            .is_some_and(|n| !(0..=18).contains(&n))
    {
        return None;
    }
    let mut matching = None;
    for (location, doc) in locations.iter().zip(documents) {
        if location.retrieval_call != retrieval.id || location.item != doc.id {
            return None;
        }
        let text = fragment(location, &body)?;
        let record: Observation<'_> = serde_json::from_str(envelope(text, "Observation ")).ok()?;
        if scope(record.scope)? == requested
            && matching
                .replace((location, doc, text, record.value()?))
                .is_some()
        {
            return None;
        }
    }
    let (source, document, source_text, expected) = matching?;
    let source_unit = requested.remove("unit")?;
    let delivered = expected.as_ref().map(Decimal::text);
    let expected = expected.map(|value| value.display(display));
    let reason = if reply_scope != requested {
        "scope_mismatch"
    } else if reply_unit != display.unit {
        "unit_mismatch"
    } else if expected.is_some() && reported.is_none() {
        "false_unavailable"
    } else if expected.is_none() && reported.is_some() {
        "false_available"
    } else if expected != reported {
        "value_mismatch"
    } else {
        return None;
    };

    Some(json!({
        "sources": [], "reason": reason, "contract": name,
        "schema_digest": crate::replay::sha256(&serde_json::to_vec(&contract["schema"]).ok()?),
        "request": capture.evidence,
        "target": { "location": target_location, "text": target_text },
        "source": { "location": source, "text": source_text, "value": delivered, "unit": source_unit,
            "document": document.document_identity.as_ref().map(|id| &id.id) },
        "expected": { "scope": requested, "value": expected.as_ref().map(Decimal::text), "unit": display.unit },
        "reply": { "evidence": decision.evidence, "text": answer, "scope": reply_scope,
            "value": reported.as_ref().map(Decimal::text), "unit": reply_unit }
    }))
}
