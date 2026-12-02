//! Prepare a single source edit and associate measurements verified against that same edit.
use crate::sidecar::words::WORD;
use a2context::{replay, Availability, Call, Run};
use regex::Regex;
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use std::sync::LazyLock;

static BEGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)(?:\bfor example|^[ \t]*(?:worked |formatting )?example):[ \t]*\r?$").unwrap()
});
static END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^[ \t]*(?:now it['’]s your turn\b|end (?:of (?:the )?)?(?:worked )?example\b)",
    )
    .unwrap()
});

pub(super) fn design(section: &str, offset: usize, matched: [usize; 2], quoted: &str) -> Value {
    // Expand only inside the region already checked against retrieved sources and the live question.
    let marked = BEGIN
        .find_iter(section)
        .filter(|m| offset + m.end() <= matched[0])
        .last();
    let block = marked.and_then(|m| {
        let end = END.find_at(section, m.end())?;
        (offset + end.start() >= matched[1]).then_some([offset + m.start(), offset + end.start()])
    });
    let [a, b] = block.unwrap_or(matched);
    let terms: Vec<_> = WORD
        .find_iter(quoted)
        .take(8)
        .map(|w| regex::escape(w.as_str()))
        .collect();
    json!({"section":if block.is_some(){"marked_example"}else{"matched_text"},
        "text_range":{"start_byte":a,"end_byte":b},
        "match_rule":{"kind":"text_presence","pattern":format!(r"(?i)\b{}\b",terms.join(r"\W+"))},
        "target":&quoted[..WORD.find_iter(quoted).take(8).last().expect("matched eight words").end()]})
}

/// A complete shared line is a reproducible source edit. Both copies must be outside
/// the captured question and retrieved passages. Keep byte offsets relative to each request.
pub(super) fn shared_line(
    prompt: &str,
    matched: [usize; 2],
    excluded: &[[usize; 2]],
) -> Option<[usize; 2]> {
    let [a, b] = matched;
    if prompt.get(a..b)?.contains('\n') {
        return None;
    }
    let start = prompt[..a].rfind('\n').map_or(0, |i| i + 1);
    let end = prompt[b..].find('\n').map_or(prompt.len(), |i| b + i + 1);
    let range = [start, end];
    (end - start <= 512 && range != matched && !excluded.iter().any(|&[x, y]| x < end && start < y))
        .then_some(range)
}

fn edit(call: &Call, design: &Value) -> Option<replay::Intervention> {
    let body: Value = serde_json::from_str(&call.recorded_request.as_ref()?.body).ok()?;
    let prompt = body.pointer("/messages/0/content")?.as_str()?;
    let mut items = call.context.iter().filter(|i| {
        i.availability == Availability::Included
            && i.request_fragment.is_none()
            && i.text.as_deref() == Some(prompt)
    });
    let item = items.next()?;
    if items.next().is_some() {
        return None;
    }
    let range = &design["text_range"];
    let a = range["start_byte"].as_u64()? as usize;
    let b = range["end_byte"].as_u64()? as usize;
    Some(replay::Intervention {
        context_id: item.id.clone(),
        pointer: "/messages/0/content".into(),
        operation: replay::Operation::ReplaceText,
        text_range: None,
        replacement: format!("{}{}", prompt.get(..a)?, prompt.get(b..)?),
    })
}

pub(in crate::sidecar) fn plan(run: &Run, call: &Call, detail: &Value) -> Option<Value> {
    let design = &detail["experiment"];
    let request: Value = serde_json::from_str(&call.recorded_request.as_ref()?.body).ok()?;
    let case = replay::Case {
        version: 1,
        id: super::digest(json!([run.id, call.id, design]).to_string()),
        runner_id: "local-passage-runner".into(),
        samples: 3,
        location: replay::Location {
            run_id: run.id.clone(),
            call_id: call.id.clone(),
            decision_id: detail["decision"].as_str()?.to_owned(),
        },
        request,
        interventions: vec![edit(call, design)?],
        match_rule: serde_json::from_value(design["match_rule"].clone()).ok()?,
        test_pair: false,
        negative_control_context_id: None,
        sampling_design: replay::SamplingDesign::Unspecified,
    };
    replay::validate_case(&case, [run]).ok()?;
    Some(json!({"evidence":[run],"case":case}))
}

pub(super) fn measurements(
    tx: &Transaction<'_>,
    trace: &str,
    call: &Call,
    design: &Value,
) -> crate::Result<Option<Vec<Value>>> {
    let Some(wanted) = edit(call, design) else {
        return Ok(None);
    };
    let mut stmt=tx.prepare_cached("SELECT body FROM reports WHERE trace_id=? AND kind='replay-reports' AND call_id=? AND decision_id=? ORDER BY id")?;
    let mut stored = stmt.query(params![trace, call.id, call.decisions[0].id])?;
    let mut result = Vec::new();
    while let Some(row) = stored.next()? {
        let report: replay::Replay = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        // Reports are validated on attachment. Recheck the identity against the current capture.
        let body = call.recorded_request.as_ref().expect("eligible request");
        let request: Value = serde_json::from_str(&body.body)?;
        if super::digest(request.to_string()) != report.baseline_request_sha256
            || serde_json::to_value(&report.match_rule)? != design["match_rule"]
            || report.recorded.outcome != call.decisions[0].outcome
            || report.recorded.label != call.decisions[0].label
        {
            continue;
        }
        if let [arm] = report.variants.as_slice() {
            if arm.intervention == wanted {
                result.push(json!({"runner":report.runner_id,"report":report.id,"baseline":report.baseline_summary,"edited":arm.summary}));
            }
        }
    }
    Ok(Some(result))
}
