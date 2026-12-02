//! Compare a delivered prefix of retrieved records with the full captured retrieval.
use super::{
    record_fields::Fields, Case, Choice, Intervention, Location, MatchRule, Operation, Replay,
    SamplingDesign, Trial,
};
use crate::{
    document_handoffs::request::{request_evidence, Location as Match},
    Availability, Call, Run,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const SAMPLES: usize = 2;

/// Only complete, source-bound row blocks are eligible for proposal-only comparisons.
pub struct Plan {
    pub case: Case,
    pub reversed: Value,
    pub recorded: Choice,
    question: String,
    retrieval: String,
    question_pointer: String,
    question_bytes: [usize; 2],
    included: usize,
    added: usize,
    original_matches: Vec<Cell>,
    // A proposed reply must name a cell from the added records alone.
    novel: BTreeMap<String, Vec<Cell>>,
}

struct Cell {
    document_index: usize,
    field: String,
    bytes: [usize; 2],
}

fn cells(row: &str, document_index: usize) -> Option<Vec<(String, Cell)>> {
    let Fields(fields) = serde_json::from_str(&row[row.find('{')?..]).ok()?;
    if fields.len() > 128 {
        return None;
    }
    let mut cells = Vec::new();
    for (field, raw) in fields {
        let value = match serde_json::from_str(raw.get()).ok()? {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Null => continue,
            _ => return None,
        };
        if value.is_empty() || value.len() > 512 {
            continue;
        }
        let start = (raw.get().as_ptr() as usize).checked_sub(row.as_ptr() as usize)?;
        cells.push((
            normalized(&value),
            Cell {
                document_index,
                field,
                bytes: [start, start + raw.get().len()],
            },
        ));
    }
    Some(cells)
}

fn normalized(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Plan {
    pub fn changed_cell(&self, reply: &Choice) -> Option<&str> {
        if reply.kind != self.recorded.kind || reply.label != self.recorded.label {
            return None;
        }
        let key = normalized(reply.outcome.as_str()?);
        self.novel.get_key_value(&key).map(|(key, _)| key.as_str())
    }
}

pub fn plan(run: &Run, call: &Call) -> Option<Plan> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let original = decision.outcome.as_str()?;
    if decision.kind != "model_output" || original.is_empty() || original.len() > 512 {
        return None;
    }
    if !run.calls.iter().any(|c| c.retrieval.is_some()) {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    if request.get("n").is_some_and(|n| n != 1)
        || request
            .get("previous_response_id")
            .is_some_and(|v| !v.is_null())
    {
        return None;
    }
    let bindings = request_evidence(run, call);
    let first = bindings.sources.first()?;
    if bindings.source_limit_reached
        || bindings.unordered_retrievals != 0
        || bindings
            .sources
            .iter()
            .any(|s| s.retrieval_call != first.retrieval_call)
    {
        return None;
    }
    let retrieval = run.calls.iter().find(|c| c.id == first.retrieval_call)?;
    let documents = &retrieval.retrieval.as_ref()?.documents;
    if !(3..=32).contains(&documents.len()) {
        return None;
    }
    let mut queries = retrieval
        .context
        .iter()
        .filter(|i| i.kind == "retrieval_query");
    let q = queries.next()?;
    let question = q.text.as_deref()?;
    if queries.next().is_some() || first.item != q.id {
        return None;
    }
    let Match::Unique {
        pointer: qptr,
        bytes: qbytes,
    } = &first.location
    else {
        return None;
    };
    let mut field = None;
    let mut received = Vec::new();
    let mut extra = Vec::new();
    let mut original_cells = BTreeSet::new();
    let mut original_matches = Vec::new();
    let previous = normalized(original);
    let mut added_cells: BTreeMap<String, Vec<Cell>> = BTreeMap::new();
    let mut identities = BTreeSet::new();
    let mut total = 0;
    for (index, doc) in documents.iter().enumerate() {
        let source = bindings.sources.iter().find(|s| s.item == doc.id)?;
        let id = &doc.document_identity.as_ref()?.id;
        let row = doc.text.as_deref()?;
        total += row.len();
        if id.is_empty() || !identities.insert(id) || total > 32768 {
            return None;
        }
        let included = match &source.location {
            Match::Unique { pointer, bytes } if extra.is_empty() => {
                if field.replace(pointer).is_some_and(|p| p != pointer)
                    || (qptr == pointer && bytes[0] < qbytes[1] && qbytes[0] < bytes[1])
                {
                    return None;
                }
                received.push((*bytes, row));
                true
            }
            Match::NoLiteralMatch => {
                extra.push(row);
                false
            }
            _ => return None,
        };
        for (value, cell) in cells(row, index)? {
            if included {
                if value == previous {
                    original_matches.push(cell);
                }
                original_cells.insert(value);
            } else {
                added_cells.entry(value).or_default().push(cell);
            }
        }
    }
    if received.len() < 2 || extra.is_empty() {
        return None;
    }
    let user = normalized(question);
    added_cells.retain(|v, _| {
        !v.is_empty() && *v != previous && !original_cells.contains(v) && !user.contains(v)
    });
    if added_cells.is_empty() {
        return None;
    }
    let pointer = field?;
    let text = request.pointer(pointer)?.as_str()?;
    let sep = text.get(received[0].0[1]..received[1].0[0])?;
    if sep.is_empty()
        || sep.len() > 16
        || !sep.trim().is_empty()
        || received
            .windows(2)
            .any(|r| text.get(r[0].0[1]..r[1].0[0]) != Some(sep))
    {
        return None;
    }
    let mut contexts = call.context.iter().filter(|i| {
        i.availability == Availability::Included
            && i.request_fragment.is_none()
            && i.text.as_deref() == Some(text)
    });
    let input = contexts.next()?;
    if contexts.next().is_some() {
        return None;
    }
    let end = received.last()?.0[1];
    let mut expanded = text.to_owned();
    expanded.insert_str(end, &format!("{sep}{}", extra.join(sep)));
    let mut reverse_text = text.to_owned();
    reverse_text.replace_range(
        received[0].0[0]..end,
        &received
            .iter()
            .rev()
            .map(|r| r.1)
            .collect::<Vec<_>>()
            .join(sep),
    );
    let mut reversed = request.clone();
    *reversed.pointer_mut(pointer)? = Value::String(reverse_text);
    let edit = Intervention {
        context_id: input.id.clone(),
        pointer: pointer.clone(),
        operation: Operation::ReplaceText,
        replacement: expanded,
        text_range: None,
    };
    let id = super::sha256(
        &serde_json::to_vec(&(
            "retrieval-expansion-v1",
            &run.id,
            &call.id,
            &decision.id,
            &edit,
            &reversed,
        ))
        .ok()?,
    );
    let case = Case {
        version: 1,
        id,
        runner_id: "proposal-runner".into(),
        location: Location {
            run_id: run.id.clone(),
            call_id: call.id.clone(),
            decision_id: decision.id.clone(),
        },
        request,
        samples: SAMPLES,
        interventions: vec![edit],
        test_pair: false,
        negative_control_context_id: None,
        match_rule: MatchRule::Exact,
        sampling_design: SamplingDesign::Unspecified,
    };
    super::validate_case(&case, [run]).ok()?;
    Some(Plan {
        case,
        reversed,
        recorded: Choice {
            kind: decision.kind.clone(),
            label: decision.label.clone(),
            outcome: decision.outcome.clone(),
        },
        question: question.into(),
        retrieval: retrieval.id.clone(),
        question_pointer: qptr.clone(),
        question_bytes: *qbytes,
        included: received.len(),
        added: extra.len(),
        novel: added_cells,
        original_matches,
    })
}

/// Reconstruct the actual intervention before labeling a stored replay as an expansion.
pub fn effect(run: &Run, call: &Call, report: &Replay) -> Option<Value> {
    let [variant] = report.variants.as_slice() else {
        return None;
    };
    if report.match_rule != MatchRule::Exact
        || report.baseline.len() < 2
        || !report
            .baseline
            .iter()
            .all(|t| matches!(t,Trial::Completed{choice} if choice==&report.recorded))
    {
        return None;
    }
    let Trial::Completed { choice } = variant.trials.first()? else {
        return None;
    };
    if variant.trials.len() != report.baseline.len()
        || !variant
            .trials
            .iter()
            .all(|t| matches!(t,Trial::Completed{choice:c} if c==choice))
    {
        return None;
    }
    let p = plan(run, call)?;
    if p.case.interventions[0] != variant.intervention {
        return None;
    }
    let cell = p.changed_cell(choice)?;
    let witnesses = &p.novel[cell];
    let retrieval = run
        .calls
        .iter()
        .find(|c| c.id == p.retrieval)?
        .retrieval
        .as_ref()?;
    // Match comparable experiments across questions while retaining all other prompt bytes.
    let mut settings = p.case.request.clone();
    let field = settings.pointer_mut(&p.question_pointer)?;
    let text = field.as_str()?;
    *field = json!([
        text.get(..p.question_bytes[0])?,
        text.get(p.question_bytes[1]..)?
    ]);
    let sources: Vec<_> = retrieval
        .documents
        .iter()
        .map(|d| {
            json!([
                d.document_identity.as_ref().map(|i| &i.id),
                d.source_id,
                d.source_version,
                d.text
            ])
        })
        .collect();
    let setup = super::sha256(crate::canonical_json(&json!([settings, sources])).as_bytes());
    let examples = |cells: &[Cell]| -> Option<Vec<Value>> {
        cells.iter().take(3).map(|w| {
            let doc=retrieval.documents.get(w.document_index)?;
            let row=doc.text.as_deref()?;
            let value:Value=serde_json::from_str(row.get(w.bytes[0]..w.bytes[1])?).ok()?;
            Some(json!({"document":doc.document_identity.as_ref()?.id,"field":w.field,"value":value,
                "bytes":w.bytes,"origin":doc.evidence,"row":row}))
        }).collect()
    };

    Some(
        json!({"comparison_setup":setup,"question":p.question,"original":report.recorded.outcome,"expanded":choice.outcome,"included":p.included,"added":p.added,"trials":report.baseline.len(),
        "retrieval_call":p.retrieval,"pointer":variant.intervention.pointer,"matches":examples(witnesses)?,"matching_cells":witnesses.len(),
        "original_matches":examples(&p.original_matches)?,"original_matching_cells":p.original_matches.len()}),
    )
}
