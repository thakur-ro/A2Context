//! Reorder a single, source-bound block of retrieved documents on a captured numeric answer.
mod fields;
mod presentation;
pub use presentation::receipt as presentation_receipt;

use super::{Case, Intervention, Location, MatchRule, Operation, Replay, SamplingDesign, Trial};
use crate::document_handoffs::request::{request_evidence, Location as Match};
use crate::{Availability, Call, Run};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeSet, sync::LazyLock};

/// Number of proposal samples in each presentation order.
pub const TRIALS_PER_ORDER: usize = 3;

const NUMBER: &str =
    r"^\s*\**\s*(0|[1-9][0-9]{0,8}|[1-9][0-9]{0,2}(?:,[0-9]{3}){1,2})\s*\.?\s*\**\s*$";
static INTEGER: LazyLock<Regex> = LazyLock::new(|| Regex::new(NUMBER).unwrap());
static SEQUENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(listed|shown first|shown last|above|below|following row)\b").unwrap()
});

#[derive(Serialize)]
pub struct Document<'a> {
    pub id: &'a str,
    pub bytes: [usize; 2],
}

#[derive(Serialize)]
pub struct Plan<'a> {
    pub retrieval_call: &'a str,
    pub question: &'a str,
    pub pointer: String,
    pub documents: Vec<Document<'a>>,
    pub case: Case,
}

fn integer(text: &str) -> Option<u64> {
    INTEGER
        .captures(text)?
        .get(1)?
        .as_str()
        .replace(',', "")
        .parse()
        .ok()
}

struct Block<'a> {
    retrieval_call: &'a str,
    question: &'a str,
    input_id: String,
    pointer: String,
    documents: Vec<Document<'a>>,
    request: Value,
}

fn document_block<'a>(run: &'a Run, call: &Call) -> Option<Block<'a>> {
    let bindings = request_evidence(run, call);
    if bindings.source_limit_reached || bindings.unordered_retrievals != 0 {
        return None;
    }
    let retrieval_id = bindings.sources.first()?.retrieval_call;
    if bindings
        .sources
        .iter()
        .any(|s| s.retrieval_call != retrieval_id)
    {
        return None;
    }
    let retriever = run.calls.iter().find(|c| c.id == retrieval_id)?;
    let documents = &retriever.retrieval.as_ref()?.documents;
    if !(2..=32).contains(&documents.len()) {
        return None;
    }
    let mut queries = retriever
        .context
        .iter()
        .filter(|i| i.kind == "retrieval_query");
    let query = queries.next()?;
    let question = query.text.as_deref()?;
    if queries.next().is_some() {
        return None;
    }
    let locate = |id: &str| {
        let source = bindings.sources.iter().find(|s| s.item == id)?;
        match &source.location {
            Match::Unique { pointer, bytes } => Some((pointer.as_str(), *bytes)),
            _ => None,
        }
    };
    let (query_pointer, query_bytes) = locate(&query.id)?;
    let mut rows = Vec::with_capacity(documents.len());
    let (pointer, _) = locate(&documents.first()?.id)?;
    for doc in documents {
        let (path, bytes) = locate(&doc.id)?;
        if path != pointer
            || (path == query_pointer && bytes[0] < query_bytes[1] && query_bytes[0] < bytes[1])
        {
            return None;
        }
        rows.push(Document {
            id: &doc.document_identity.as_ref()?.id,
            bytes,
        });
    }
    if rows.iter().map(|d| d.id).collect::<BTreeSet<_>>().len() != rows.len() {
        return None;
    }
    rows.sort_by_key(|d| d.bytes[0]);
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    if request
        .get("previous_response_id")
        .is_some_and(|id| !id.is_null())
    {
        return None;
    }
    let text = request.pointer(pointer)?.as_str()?;
    // A numbered heading or citation marker between excerpts belongs to its passage.
    for pair in rows.windows(2) {
        if !text
            .get(pair[0].bytes[1]..pair[1].bytes[0])?
            .trim()
            .is_empty()
        {
            return None;
        }
    }
    let mut inputs = call.context.iter().filter(|i| {
        i.availability == Availability::Included
            && i.request_fragment.is_none()
            && i.text.as_deref() == Some(text)
    });
    let input = inputs.next()?;
    if inputs.next().is_some() {
        return None;
    }
    Some(Block {
        retrieval_call: &retriever.id,
        question,
        input_id: input.id.clone(),
        pointer: pointer.into(),
        documents: rows,
        request,
    })
}

pub fn plan<'a>(run: &'a Run, call: &Call) -> Option<Plan<'a>> {
    let [answer] = call.decisions.as_slice() else {
        return None;
    };
    if answer.kind != "model_output" || integer(answer.outcome.as_str()?).is_none() {
        return None;
    }
    let Block {
        retrieval_call,
        question,
        input_id,
        pointer,
        documents: rows,
        request,
    } = document_block(run, call)?;
    if SEQUENCE.is_match(question) {
        return None;
    }
    let text = request.pointer(&pointer)?.as_str()?;
    let mut replacement = text.to_owned();
    for (slot, value) in rows.iter().rev().zip(&rows) {
        replacement.replace_range(
            slot.bytes[0]..slot.bytes[1],
            text.get(value.bytes[0]..value.bytes[1])?,
        );
    }
    let edit = Intervention {
        context_id: input_id,
        pointer: pointer.clone(),
        operation: Operation::ReplaceText,
        replacement,
        text_range: None,
    };
    let id = super::sha256(
        &serde_json::to_vec(&("retrieved-order-v1", &run.id, &call.id, &answer.id, &edit)).ok()?,
    );
    let case = Case {
        version: 1,
        id,
        runner_id: "local-proposal-runner".into(),
        location: Location {
            run_id: run.id.clone(),
            call_id: call.id.clone(),
            decision_id: answer.id.clone(),
        },
        request,
        samples: TRIALS_PER_ORDER,
        interventions: vec![edit],
        test_pair: false,
        negative_control_context_id: None,
        match_rule: MatchRule::TextCapture {
            pattern: NUMBER.into(),
        },
        sampling_design: SamplingDesign::Unspecified,
    };
    super::validate_case(&case, [run]).ok()?;
    Some(Plan {
        retrieval_call,
        question,
        pointer,
        documents: rows,
        case,
    })
}

fn agreed(trials: &[Trial], label: &str) -> Option<u64> {
    if trials.len() < TRIALS_PER_ORDER {
        return None;
    }
    let value = |t: &Trial| match t {
        Trial::Completed { choice } if choice.kind == "model_output" && choice.label == label => {
            integer(choice.outcome.as_str()?)
        }
        _ => None,
    };
    let n = value(trials.first()?)?;
    trials.iter().all(|t| value(t) == Some(n)).then_some(n)
}

/// The recorded number reproduced in every original trial, and each reordered trial agreed.
pub fn stable_answers(report: &Replay) -> Option<(u64, u64)> {
    let [variant] = report.variants.as_slice() else {
        return None;
    };
    let original = agreed(&report.baseline, &report.recorded.label)?;
    let reversed = agreed(&variant.trials, &report.recorded.label)?;
    (integer(report.recorded.outcome.as_str()?) == Some(original)).then_some((original, reversed))
}

/// Describe an order effect only after both trial groups consistently returned distinct numbers.
pub fn effect(run: &Run, call: &Call, report: &Replay) -> Option<Value> {
    let [variant] = report.variants.as_slice() else {
        return None;
    };
    if !matches!(&report.match_rule, MatchRule::TextCapture {pattern} if pattern == NUMBER) {
        return None;
    }
    let (original, reversed) = stable_answers(report)?;
    if original == reversed {
        return None;
    }
    let p = plan(run, call)?;
    if p.case.interventions[0] != variant.intervention {
        return None;
    }
    let text = p.case.request.pointer(&p.pointer)?.as_str()?;
    let records: Vec<_> = p.documents.iter().map(|d| {
        let mut chars = text[d.bytes[0]..d.bytes[1]].chars();
        let excerpt: String = chars.by_ref().take(320).collect();
        serde_json::json!({"id":d.id,"bytes":d.bytes,"excerpt":excerpt,"truncated":chars.next().is_some()})
    }).collect();
    Some(
        serde_json::json!({"original":original,"reversed":reversed,"trials":variant.trials.len(),
        "question":p.question,"retrieval_call":p.retrieval_call,"pointer":p.pointer,"documents":records,"field_matches":fields::matched(text,&p.documents,original,reversed)}),
    )
}
