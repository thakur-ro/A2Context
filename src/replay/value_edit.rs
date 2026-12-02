//! Link a stable output value to an isolated source edit or an appended tool record.
mod append;

use super::{matching::Projection, Choice, MatchRule, Matcher, Operation, Replay, Trial, Variant};
use crate::{
    document_handoffs::request::{request_evidence, Location},
    Call, Run,
};
use serde_json::{json, Value};

fn excerpt(text: &str, start: usize, end: usize) -> String {
    let left = text[..start]
        .char_indices()
        .rev()
        .nth(59)
        .map_or(0, |p| p.0);
    let right = text[end..]
        .char_indices()
        .nth(60)
        .map_or(text.len(), |p| end + p.0);
    format!(
        "{}{}{}",
        if left > 0 { "…" } else { "" },
        &text[left..right],
        if right < text.len() { "…" } else { "" }
    )
}

fn scalar(projection: Projection<'_>) -> Option<Value> {
    let v = match projection {
        Projection::Capture(s) if s.len() <= 128 => Value::String(s.to_owned()),
        Projection::Exact(v) if v.is_number() || v.as_str().is_some_and(|s| s.len() <= 128) => {
            v.clone()
        }
        Projection::Fields(mut fields) if fields.len() == 1 => fields.pop()?,
        _ => return None,
    };
    (v.is_number()
        || v.as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 128))
    .then_some(v)
}

fn literal(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}

fn changed_bytes(before: &str, after: &str, old: &str, new: &str) -> Option<usize> {
    if old == new || before.len().checked_sub(old.len())? + new.len() != after.len() {
        return None;
    }
    let prefix = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = before
        .bytes()
        .rev()
        .zip(after.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    // Repeated or overlapping text can admit multiple exact replacements.
    let lower = (before.len() - old.len()).saturating_sub(suffix);
    let upper = prefix.min(before.len() - old.len());
    if lower > upper || upper - lower > 4096 {
        return None;
    }
    let mut candidates = (lower..=upper).filter(|&i| {
        before.get(i..i + old.len()) == Some(old) && after.get(i..i + new.len()) == Some(new)
    });
    let i = candidates.next()?;
    candidates.next().is_none().then_some(i)
}

fn whole_field(left: &str, token: &str, right: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let joined = |a: Option<char>, b: Option<char>| a.is_some_and(word) && b.is_some_and(word);
    let numeric_separator = |a: Option<char>, b: Option<char>| {
        matches!(a, Some('.' | ',')) && b.is_some_and(|c| c.is_ascii_digit())
    };
    let mut before = left.chars().rev();
    let mut after = right.chars();
    let prev = before.next();
    let next = after.next();
    let first = token.chars().next();
    let last = token.chars().next_back();
    !(joined(prev, first)
        || joined(last, next)
        || first.is_some_and(|c| c.is_ascii_digit()) && numeric_separator(prev, before.next())
        || last.is_some_and(|c| c.is_ascii_digit()) && numeric_separator(next, after.next()))
}

fn document(run: &Run, call: &Call, pointer: &str, start: usize, end: usize) -> Option<Value> {
    let evidence = request_evidence(run, call);
    if evidence.source_limit_reached || evidence.unordered_retrievals > 0 {
        return None;
    }
    let mut found = None;
    for source in evidence.sources {
        let retrieval = run
            .calls
            .iter()
            .find(|c| c.id == source.retrieval_call)?
            .retrieval
            .as_ref()?;
        let Some(doc) = retrieval.documents.iter().find(|d| d.id == source.item) else {
            continue;
        };
        match source.location {
            Location::Unique {
                pointer: field,
                bytes,
            } if field == pointer && bytes[0] <= start && end <= bytes[1] => {
                if found.is_some() {
                    return None;
                }
                found = Some(
                    json!({"id":doc.document_identity.as_ref()?.id, "retrieval_call":source.retrieval_call,
                    "bytes":[start-bytes[0],end-bytes[0]]}),
                );
            }
            Location::JsonContentMatch {
                pointer: field,
                bytes,
            } if field == pointer && bytes[0] < end && start < bytes[1] => return None,
            Location::Unique { .. }
            | Location::JsonContentMatch { .. }
            | Location::NoLiteralMatch => (),
            _ => return None,
        }
    }
    found
}

/// Called for a report already verified against the captured request. Every trial must agree.
pub fn effect(run: &Run, call: &Call, report: &Replay, variant: &Variant) -> Option<Value> {
    if variant.difference_pp != Some(-100.0)
        || report.baseline.len() < 2
        || report.baseline.len() != variant.trials.len()
    {
        return None;
    }
    let edit = &variant.intervention;
    if !matches!(
        edit.operation,
        Operation::ReplaceText | Operation::ReplaceTextFragment
    ) {
        return None;
    }
    let matcher = Matcher::new(&report.match_rule, &report.recorded).ok()?;
    let measure = |choice: &Choice| {
        (choice.kind == report.recorded.kind && choice.label == report.recorded.label)
            .then(|| scalar(matcher.project(choice)?))
            .flatten()
    };
    let old = measure(&report.recorded)?;
    let Trial::Completed { choice: edited } = variant.trials.first()? else {
        return None;
    };
    let new = measure(edited)?;
    if old == new || old.is_number() != new.is_number() {
        return None;
    }
    for (trials, expected) in [(&report.baseline, &old), (&variant.trials, &new)] {
        if !trials.iter().all(
            |t| matches!(t,Trial::Completed {choice} if measure(choice).as_ref()==Some(expected)),
        ) {
            return None;
        }
    }
    let original = literal(&old);
    let replacement = literal(&new);
    let body = call.recorded_request.as_ref()?.parse().ok()?;
    let text = body.pointer(&edit.pointer)?.as_str()?;
    let (before, base) = match (edit.operation, edit.text_range) {
        (Operation::ReplaceText, None) => (text, 0),
        (Operation::ReplaceTextFragment, Some(r)) => {
            (text.get(r.start_byte..r.end_byte)?, r.start_byte)
        }
        _ => return None,
    };
    let mut evidence = if let Some(index) =
        changed_bytes(before, &edit.replacement, &original, &replacement)
    {
        let start = base + index;
        let left = &text[..start];
        let right = &text[start + original.len()..];
        if !whole_field(left, &original, right) || !whole_field(left, &replacement, right) {
            return None;
        }
        let end = start + original.len();
        let mut evidence = json!({"bytes":[start,end], "excerpt":excerpt(text,start,end)});
        if let Some(origin) = document(run, call, &edit.pointer, start, end) {
            evidence["document"] = origin;
        }
        evidence
    } else {
        let msg = super::capture::received_tool_message(call, &body)?;
        if msg.pointer != edit.pointer
            || msg.item.id != edit.context_id
            || edit.operation != Operation::ReplaceText
        {
            return None;
        }
        json!({"appended_record":append::evidence(msg.payload,&edit.replacement,&original,&replacement)?})
    };
    let output = |choice: &Choice| -> Option<Value> {
        if let MatchRule::OutcomeFields { pointers } = &report.match_rule {
            return Some(json!({"pointer":pointers.first()?}));
        }
        if choice.outcome.is_number() && matches!(report.match_rule, MatchRule::Exact) {
            return Some(json!({"pointer":""}));
        }
        let full = choice.outcome.as_str()?;
        let part = match matcher.project(choice)? {
            Projection::Capture(s) => s,
            Projection::Exact(_) => full,
            _ => return None,
        };
        let lo = part.as_ptr() as usize - full.as_ptr() as usize;
        Some(json!({"bytes":[lo,lo+part.len()],"excerpt":excerpt(full,lo,lo+part.len())}))
    };
    evidence["original"] = old;
    evidence["replacement"] = new;
    evidence["trials"] = json!(report.baseline.len());
    evidence["pointer"] = json!(edit.pointer);
    evidence["context_id"] = json!(edit.context_id);
    evidence["kind"] = json!(report.recorded.kind);
    evidence["recorded_output"] = output(&report.recorded)?;
    evidence["edited_output"] = output(edited)?;
    Some(evidence)
}
