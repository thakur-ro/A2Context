//! Check whether a stated minimum or maximum occurs in the numeric field the model received.
use super::{capture, record_fields::Fields};
use crate::Call;
use regex::Regex;
use serde_json::{json, value::RawValue, Value};
use std::{collections::BTreeMap, sync::LazyLock};

static DIRECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(minimum|lowest|smallest|shortest|least|maximum|highest|largest|longest|greatest)\b").unwrap()
});
static EXCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(average|mean|median|sum|total|difference|estimate|approximately|approximate|roughly|around|about|rounded|nearly|not|never|between|up to|at most|at least|less than|greater than|more than|under|over|below|above|per)\b").unwrap()
});
static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(smaller|larger|longer|shorter|under|over|before|after|than|below|above|at least|at most)\b").unwrap()
});
static CLAUSE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(|[.!?]\s").unwrap());
static QUANTITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\*\*)?\s+([a-z]+)\b").unwrap()
});
static CAMEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([a-z])([A-Z])").unwrap());

fn direction(s: &str) -> Option<&'static str> {
    let mut dirs = DIRECTION
        .find_iter(s)
        .map(|m| match m.as_str().to_ascii_lowercase().as_str() {
            "minimum" | "lowest" | "smallest" | "shortest" | "least" => "minimum",
            _ => "maximum",
        });
    let d = dirs.next()?;
    dirs.all(|x| x == d).then_some(d)
}

fn quantities(text: &str) -> impl Iterator<Item = (u64, String, [usize; 2])> + '_ {
    QUANTITY.captures_iter(text).filter_map(|m| {
        let n = m.get(1)?;
        if text[..n.start()]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || ".,+-–−$~≈<>/".contains(c))
        {
            return None;
        }
        Some((
            n.as_str().replace(',', "").parse().ok()?,
            m[2].to_ascii_lowercase(),
            [n.start(), n.end()],
        ))
    })
}

fn columns(payload: &str) -> Option<(usize, BTreeMap<String, Vec<u64>>)> {
    if payload.len() > 32_768 {
        return None;
    }
    let rows: Vec<&RawValue> = serde_json::from_str(payload).ok()?;
    if !(1..=32).contains(&rows.len()) {
        return None;
    }
    let mut columns = BTreeMap::<String, Vec<u64>>::new();
    for row in &rows {
        let mut pending = vec![(String::new(), *row, 0)];
        while let Some((prefix, raw, depth)) = pending.pop() {
            if depth > 8 {
                return None;
            }
            let Fields(fields) = serde_json::from_str(raw.get()).ok()?;
            for (key, value) in fields {
                let path = format!("{prefix}/{}", key.replace('~', "~0").replace('/', "~1"));
                let literal = value.get();
                if literal.starts_with('{') {
                    pending.push((path, value, depth + 1));
                } else if literal.starts_with('[') {
                    return None;
                } else if let Ok(number) = literal.parse::<u64>() {
                    columns.entry(path).or_default().push(number);
                }
            }
        }
    }
    Some((rows.len(), columns))
}

fn word_in(s: &str, word: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic())
        .any(|w| w.eq_ignore_ascii_case(word))
}

/// Return evidence for an assessable claim, including a positive membership match.
pub fn assess(call: &Call) -> Option<Value> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    if decision.kind != "model_output" || call.tool_results.len() != 1 {
        return None;
    }
    let reply = decision.outcome.as_str()?;
    if reply.len() > 8192 {
        return None;
    }
    let first = &reply[..CLAUSE_END.find(reply).map_or(reply.len(), |m| m.start())];
    let operation = direction(first)?;
    if direction(reply) != Some(operation) || EXCLUDE.is_match(first) {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    let msg = capture::received_tool_message(call, &request)?;
    let q = msg.question;
    if q.len() > 8192 || direction(q) != Some(operation) || EXCLUDE.is_match(q) {
        return None;
    }
    let input_numbers: Vec<_> = quantities(q).collect();
    if !input_numbers.is_empty() && LIMIT.is_match(q) {
        return None;
    }
    let (count, cols) = columns(msg.payload)?;
    let mut claim = None;
    for (number, unit, bytes) in quantities(first) {
        if !word_in(q, &unit) {
            continue;
        }
        let mut possible = cols.iter().filter(|(path, _)| {
            let field = path.rsplit('/').next().unwrap_or_default();
            word_in(&CAMEL.replace_all(field, "$1 $2"), &unit)
        });
        let Some((path, values)) = possible.next() else {
            continue;
        };
        if possible.next().is_some()
            || values.len() != count
            || claim.is_some()
            || input_numbers
                .iter()
                .any(|(n, u, _)| *n == number && *u == unit)
        {
            return None;
        }
        claim = Some(
            json!({"present":values.contains(&number),"operation":operation,"claimed":number,"unit":unit,
            "reply":reply,"bytes":bytes,"decision":decision.id,"question":q,"tool":msg.tool,"invocation":msg.received.tool_call_id,
            "pointer":msg.pointer,"context":msg.item.id,"field":path,"values":values,"records":count}),
        );
    }
    claim
}
