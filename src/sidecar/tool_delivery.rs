//! Count exact evidence that tool output reached the first later captured model request.
use super::{
    store::{append_scope, append_window, is_inference},
    tool_handoffs::{timestamp, witnessed_executions},
};
use crate::Result;
use a2context::{otlp::StoredTrace, Run};
use rusqlite::{params, params_from_iter, Connection, Transaction};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MAX_CALLS: usize = 64;

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS tool_delivery_coverage (
    trace_id TEXT PRIMARY KEY REFERENCES traces(id) ON DELETE CASCADE,
    paired INTEGER NOT NULL, witnessed INTEGER NOT NULL, no_later INTEGER NOT NULL,
    unordered INTEGER NOT NULL, over_limit INTEGER NOT NULL,
    example_call TEXT
) WITHOUT ROWID;";

fn is_execution(run: &a2context::Call, raw: Option<&StoredTrace>) -> bool {
    if let Some(raw) = raw {
        return run.span_id.as_deref().is_some_and(|id| raw.tool_span(id));
    }
    run.tool_ok.is_some()
        || run.tool_error.is_some()
        || run.decisions.iter().any(|d| d.kind == "tool_execution")
}

pub(super) fn index(
    tx: &Transaction<'_>,
    run: &Run,
    raw: Option<&StoredTrace>,
) -> rusqlite::Result<()> {
    if !run.calls.iter().any(|c| is_execution(c, raw)) {
        tx.execute(
            "DELETE FROM tool_delivery_coverage WHERE trace_id=?1",
            [&run.id],
        )?;
        return Ok(());
    }
    let over_limit = run.calls.len() > MAX_CALLS;
    let mut paired = 0;
    let mut witnessed = 0;
    let mut no_later = 0;
    let mut unordered = 0;
    let mut example = None;
    if !over_limit {
        let mut requests: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for call in run
            .calls
            .iter()
            .filter(|c| is_inference(c, raw) && !is_execution(c, raw))
        {
            requests
                .entry(run.conversation_scope(&call.id))
                .or_default()
                .push((timestamp(call.started_at.as_deref()), call));
        }
        for requests in requests.values_mut() {
            requests.sort_by_key(|(start, _)| *start);
        }
        let mut evidence = BTreeMap::new();
        for tool in run.calls.iter().filter(|c| is_execution(c, raw)) {
            let scope = run.conversation_scope(&tool.id);
            let Some(requests) = requests.get(&scope) else {
                no_later += 1;
                continue;
            };
            let Some((_, end)) = timestamp(tool.started_at.as_deref())
                .zip(timestamp(tool.ended_at.as_deref()))
                .filter(|(begin, end)| begin <= end)
            else {
                unordered += 1;
                continue;
            };
            if requests.first().is_some_and(|(start, _)| start.is_none()) {
                unordered += 1;
                continue;
            }
            let mut later = requests
                .iter()
                .filter(|(start, _)| start.is_some_and(|s| s >= end));
            let Some((first, request)) = later.next() else {
                no_later += 1;
                continue;
            };
            if later.next().is_some_and(|(start, _)| start == first) {
                unordered += 1;
                continue;
            }
            paired += 1;
            let found = evidence
                .entry(request.id.as_str())
                .or_insert_with(|| witnessed_executions(run, request));
            if found.contains(tool.id.as_str()) {
                witnessed += 1;
                example.get_or_insert(request.id.as_str());
            }
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO tool_delivery_coverage
         (trace_id,paired,witnessed,no_later,unordered,over_limit,example_call)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![run.id, paired, witnessed, no_later, unordered, over_limit, example],
    )?;
    Ok(())
}

pub(super) fn backfill(db: &mut Connection) -> Result<()> {
    let mut after = String::new();
    loop {
        let tx = db.transaction()?;
        let mut select = tx.prepare(
            "SELECT id,run,raw FROM traces WHERE id>?1 AND run IS NOT NULL ORDER BY id LIMIT 16",
        )?;
        let mut rows = select.query([&after])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            after = row.get(0)?;
            let run: Run = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
            let raw = row
                .get_ref(2)?
                .as_str_or_null()?
                .map(serde_json::from_str)
                .transpose()?;
            index(&tx, &run, raw.as_ref())?;
            advanced = true;
        }
        drop(rows);
        drop(select);
        tx.commit()?;
        if !advanced {
            return Ok(());
        }
    }
}

pub(super) fn coverage(db: &Connection, filters: &BTreeMap<String, String>) -> Result<Value> {
    let snapshot = db.unchecked_transaction()?;
    let mut from =
        " FROM traces t LEFT JOIN tool_delivery_coverage d ON t.id=d.trace_id WHERE 1".to_owned();
    let mut args = Vec::new();
    append_scope(&mut from, &mut args, filters)?;
    append_window(&mut from, &mut args, "t.start", filters)?;
    let query = format!("SELECT count(*),count(*) FILTER(WHERE d.paired>0),
        count(*) FILTER(WHERE d.paired>0 AND d.paired=d.witnessed AND d.unordered=0),
        COALESCE(SUM(d.paired),0),COALESCE(SUM(d.witnessed),0),
        COALESCE(SUM(d.no_later),0),COALESCE(SUM(d.unordered),0),COALESCE(SUM(d.over_limit),0){from}");
    let (traces, eligible, complete, paired, witnessed, no_later, unordered, over_limit): (
        u64,
        u64,
        u64,
        u64,
        u64,
        u64,
        u64,
        u64,
    ) = snapshot.query_row(&query, params_from_iter(&args), |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
        ))
    })?;
    let mut statement = snapshot.prepare(&format!(
        "SELECT t.id,d.example_call{from}
        AND d.example_call IS NOT NULL ORDER BY t.start DESC,t.id LIMIT 5"
    ))?;
    let examples = statement
        .query_map(params_from_iter(&args), |r| {
            Ok(json!({"trace":r.get::<_,String>(0)?,"call":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let share = |numerator, denominator| {
        (denominator != 0).then(|| 100.0 * numerator as f64 / denominator as f64)
    };
    Ok(json!({
        "check":"first-recorded-post-tool-request-v1",
        "captured_traces":traces,"eligible_traces":eligible,"fully_witnessed_traces":complete,
        "trace_coverage_pct":share(complete,eligible),
        "paired_executions":paired,"witnessed_executions":witnessed,"unresolved_executions":paired-witnessed,
        "execution_coverage_pct":share(witnessed,paired),
        "executions_without_later_request":no_later,"unordered_executions":unordered,"over_limit_traces":over_limit,
        "examples":examples
    }))
}
