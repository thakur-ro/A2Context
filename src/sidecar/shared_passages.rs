//! Find reply wording shared with a different request outside both requests' retrieved material.
pub(super) mod experiment;
use super::findings::digest;
use super::words::Words;
use crate::Result;
use a2context::{Call, Run};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_TEXT: usize = 24_576;
const WIDTH: usize = 8;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS passage_inputs (
    trace TEXT PRIMARY KEY REFERENCES identifier_inputs(trace) ON DELETE CASCADE, exclusions TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS passage_witness ON observations(json_extract(detail,'$.peer.trace')) WHERE kind='shared_passage';
CREATE TRIGGER IF NOT EXISTS expire_passage_witness AFTER DELETE ON passage_inputs BEGIN
    DELETE FROM observations WHERE kind='shared_passage' AND json_extract(detail,'$.peer.trace')=OLD.trace;
END;";

#[derive(Serialize, Deserialize)]
struct Exclusions {
    question_hash: String,
    ranges: Vec<[usize; 2]>,
    documents: usize,
}

fn exclusions(run: &Run, model: &Call) -> Option<Exclusions> {
    if run
        .calls
        .iter()
        .filter(|c| c.recorded_request.is_some())
        .count()
        != 1
    {
        return None;
    }
    if model.decisions.first()?.outcome.as_str()?.len() > MAX_TEXT {
        return None;
    }
    let start = super::shared_identifiers::nanos(model.started_at.as_deref()?)?;
    let body: Value = serde_json::from_str(&model.recorded_request.as_ref()?.body).ok()?;
    let [msg] = body["messages"].as_array()?.as_slice() else {
        return None;
    };
    let prompt = msg["content"].as_str()?;
    if msg["role"] != "user" || prompt.len() > MAX_TEXT {
        return None;
    }
    let mut questions = BTreeSet::new();
    let mut docs = BTreeSet::new();
    for (call, retrieval) in run
        .calls
        .iter()
        .filter_map(|c| Some((c, c.retrieval.as_ref()?)))
    {
        if super::shared_identifiers::nanos(call.ended_at.as_deref()?)? > start
            || retrieval.documents.is_empty()
        {
            return None;
        }
        let mut queries = call.context.iter().filter(|c| c.kind == "retrieval_query");
        questions.insert(queries.next()?.text.as_deref()?.trim());
        if queries.next().is_some() {
            return None;
        }
        for doc in &retrieval.documents {
            docs.insert(doc.text.as_deref()?.trim());
            if docs.len() > 32 {
                return None;
            }
        }
    }
    if docs.is_empty() || questions.len() != 1 {
        return None;
    }
    let question = questions.first()?;
    let mut ranges = Vec::new();
    for s in docs.iter().chain([question]) {
        if s.is_empty() {
            return None;
        }
        let mut locations = prompt.match_indices(*s).peekable();
        locations.peek()?;
        for (at, _) in locations {
            if ranges.len() >= 128 {
                return None;
            }
            ranges.push([at, at + s.len()]);
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<[usize; 2]> = Vec::new();
    for [a, b] in ranges {
        if let Some(last) = merged.last_mut().filter(|r| a <= r[1]) {
            last[1] = last[1].max(b);
        } else {
            merged.push([a, b]);
        }
    }
    Some(Exclusions {
        question_hash: digest(question),
        ranges: merged,
        documents: docs.len(),
    })
}

pub(super) fn index(tx: &Transaction<'_>, run: &Run, model: &Call) -> Result<()> {
    if run.calls.iter().any(|c| c.retrieval.is_some()) {
        if let Some(entry) = exclusions(run, model) {
            tx.execute(
                "INSERT INTO passage_inputs VALUES(?,?)",
                params![run.id, serde_json::to_string(&entry)?],
            )?;
        }
    }
    Ok(())
}

impl Words {
    fn unique(&self, ranges: &[[usize; 2]]) -> HashMap<&[String], usize> {
        let mut map = HashMap::new();
        for (i, key) in self.keys.windows(WIDTH).enumerate() {
            let [a, b] = self.span(i, WIDTH);
            let pos = ranges.partition_point(|r| r[1] <= a);
            let allowed = ranges.get(pos).is_none_or(|r| r[0] >= b);
            // A second occurrence in a source or instruction makes the location ambiguous.
            map.entry(key)
                .and_modify(|v| *v = usize::MAX)
                .or_insert(if allowed { i } else { usize::MAX });
        }
        map.retain(|_, i| *i != usize::MAX);
        map
    }
}

pub(super) fn compare(
    tx: &Transaction<'_>,
    trace: &str,
    call: &Call,
    scope: &str,
    peer: &Value,
    prompt: &str,
    prior: &str,
) -> Result<()> {
    let Some((current,earlier))=tx.query_row(
        "SELECT a.exclusions,b.exclusions FROM passage_inputs a,passage_inputs b WHERE a.trace=?1 AND b.trace=?2",
        params![trace,peer["trace"].as_str()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()? else {return Ok(())};
    let current: Exclusions = serde_json::from_str(&current)?;
    let earlier: Exclusions = serde_json::from_str(&earlier)?;
    let decision = &call.decisions[0];
    let Some(answer) = decision.outcome.as_str().filter(|s| s.len() <= MAX_TEXT) else {
        return Ok(());
    };
    if current.question_hash == earlier.question_hash {
        return Ok(());
    }
    let input = Words::new(prompt);
    let old = Words::new(prior);
    let output = Words::new(answer);
    let here = input.unique(&current.ranges);
    let there = old.unique(&earlier.ranges);
    // Extend adjacent matching windows in all three texts. Prefer the earliest longest witness.
    let mut longest = None;
    let mut last = None;
    let mut length = WIDTH;
    for (j, key) in output.keys.windows(WIDTH).enumerate() {
        let Some((&i, &p)) = here.get(key).zip(there.get(key)) else {
            last = None;
            continue;
        };
        length = if last == Some((i, p)) {
            length + 1
        } else {
            WIDTH
        };
        last = Some((i + 1, p + 1));
        if longest.is_none_or(|(n, _, _, _)| length > n) {
            let back = length - WIDTH;
            longest = Some((length, i - back, p - back, j - back));
        }
    }
    let Some((length, i, p, j)) = longest else {
        return Ok(());
    };
    let length = length.min(64);
    let [a, b] = input.span(i, length);
    let [c, d] = output.span(j, length);
    let section = current.ranges.partition_point(|r| r[1] <= a);
    let left = section.checked_sub(1).map_or(0, |k| current.ranges[k][1]);
    let right = current.ranges.get(section).map_or(prompt.len(), |r| r[0]);
    let group = digest(
        json!([
            "shared-passage-v1",
            scope,
            digest(prompt[left..right].trim())
        ])
        .to_string(),
    );
    let wording = experiment::design(&prompt[left..right], left, [a, b], &answer[c..d]);
    let mut design = wording.clone();
    let mut wording_replays = None;
    if wording["section"] == "matched_text" {
        let here = experiment::shared_line(prompt, [a, b], &current.ranges);
        let there = experiment::shared_line(prior, old.span(p, length), &earlier.ranges);
        if let (Some([start, end]), Some([old_start, old_end])) = (here, there) {
            let line = &prompt[start..end];
            if line == &prior[old_start..old_end] && line.trim() != &prompt[a..b] {
                design["section"] = json!("shared_line");
                design["text_range"] = json!({"start_byte":start,"end_byte":end});
                design["removed_line"] = json!(line.trim_end());
                wording_replays = experiment::measurements(tx, trace, call, &wording)?;
            }
        }
    }
    let measurements = experiment::measurements(tx, trace, call, &design)?;
    let (question, passage): (String, String) = tx.query_row(
        "SELECT q.value->>'$.text',d.value->>'$.text' FROM traces t,json_each(t.run,'$.calls') c,
         json_each(c.value,'$.context') q,json_each(c.value,'$.retrieval.documents') d
         WHERE t.id=? AND q.value->>'$.kind'='retrieval_query' ORDER BY c.key,d.key LIMIT 1",
        [trace],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let detail = json!({"question":question,"retrieved_excerpt":passage.trim().chars().take(360).collect::<String>(),
        "experiment":design,"replays":measurements,"wording_replays":wording_replays,"factor":group,"sources":[],"peer":peer,"decision":decision.id,"documents":current.documents,
        "matches":[{"key":output.keys[j..j+length].iter().take(24).cloned().collect::<Vec<_>>().join(" "),
        "message":0,"input_excerpt":&prompt[a..b],"reply_excerpt":&answer[c..d],
        "input_bytes":[a,b],"peer_bytes":old.span(p,length),"output_bytes":[c,d]}]});
    tx.execute(
        "INSERT INTO observations VALUES(?,-2,?,'shared_passage',?,?,?)",
        params![
            trace,
            call.id,
            group,
            super::store::at(call.started_at.as_deref()),
            detail.to_string()
        ],
    )?;
    Ok(())
}

/// Count distinct traces against the same immediate predecessor used for the comparison.
pub(super) fn coverage(db: &Connection, filters: &BTreeMap<String, String>) -> Result<Value> {
    let mut selected="SELECT t.id,t.thread,i.scope,i.start_ns,p.exclusions FROM traces t LEFT JOIN passage_inputs p ON p.trace=t.id LEFT JOIN identifier_inputs i ON i.trace=p.trace WHERE t.run IS NOT NULL".to_owned();
    let mut args = Vec::new();
    super::store::append_scope(&mut selected, &mut args, filters)?;
    super::store::append_window(&mut selected, &mut args, "t.start", filters)?;
    let sql=format!("WITH scoped AS MATERIALIZED ({selected}), neighbors AS MATERIALIZED (
        SELECT s.*,(SELECT b.trace FROM identifier_inputs b WHERE b.scope=s.scope AND
        (b.start_ns,b.trace)<(s.start_ns,s.id) ORDER BY b.start_ns DESC,b.trace DESC LIMIT 1) AS peer FROM scoped s)
        SELECT count(*),count(n.exclusions),count(*) FILTER (WHERE b.end_ns<n.start_ns AND t.thread!=n.thread
        AND json_extract(p.exclusions,'$.question_hash')!=json_extract(n.exclusions,'$.question_hash')),
        count(o.trace_id) FROM neighbors n LEFT JOIN identifier_inputs b ON b.trace=n.peer
        LEFT JOIN traces t ON t.id=b.trace LEFT JOIN passage_inputs p ON p.trace=b.trace
        LEFT JOIN observations o ON o.trace_id=n.id AND o.n=-2 AND o.kind='shared_passage'");
    let (total, eligible, compared, flagged): (usize, usize, usize, usize) =
        db.query_row(&sql, params_from_iter(args), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
    Ok(
        json!({"unit":"trace","total":total,"eligible_inputs":eligible,"compared":compared,"flagged":flagged,
        "without_eligible_input":total-eligible,"without_comparable_neighbor":eligible-compared}),
    )
}
