//! Find an earlier conversation that already received a newer observation for the same series.
mod intent;
use super::{findings::digest, shared_identifiers::nanos};
use crate::Result;
use a2context::{dated_record, Run};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS dated_inputs(
 trace TEXT PRIMARY KEY REFERENCES traces(id) ON DELETE CASCADE, series TEXT NOT NULL,
 started INTEGER NOT NULL, ended INTEGER NOT NULL, thread TEXT NOT NULL, day TEXT NOT NULL,
 ceiling TEXT, receipt TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS dated_neighbors ON dated_inputs(series,started,trace);";
const NEIGHBORS: usize = 32;
type Slot = (String, i64, i64, String, String, Option<String>, String);

fn extract(run: &Run, meta: &str, workflow: &str) -> Option<Slot> {
    let mut calls = run.calls.iter().filter(|c| c.recorded_request.is_some());
    let call = calls.next()?;
    if calls.next().is_some() {
        return None;
    }
    let record = dated_record::received(run, call)?;
    let start = nanos(call.started_at.as_deref()?)?;
    let end = nanos(call.ended_at.as_deref()?)?;
    if end < start {
        return None;
    }
    let thread = run.conversation_id.as_deref().filter(|s| !s.is_empty())?;
    let retrieval = run
        .calls
        .iter()
        .find(|c| c.id == record.retrieval)?
        .retrieval
        .as_ref()?;
    // Compare values within one series, then group confirmed pairs by their retrieval path.
    let group = digest(
        json!([
            workflow,
            meta,
            run.source,
            run.organization_id,
            run.user_id,
            call.model,
            retrieval.label,
            record.date_field,
            record.measurement,
            record.identity.keys().collect::<Vec<_>>()
        ])
        .to_string(),
    );
    let key = digest(json!([group, record.identity]).to_string());
    let intent = intent::intent(record.question);
    let data = json!({"group":group,"trace":run.id,"call":call.id,"thread":thread,"record":record,"request":intent.as_ref().map(|(q,_)|q)});
    Some((
        key,
        start,
        end,
        thread.into(),
        record.date,
        intent.map(|(_, d)| d),
        data.to_string(),
    ))
}

fn successors(
    tx: &Transaction<'_>,
    series: &str,
    start: i64,
    id: &str,
    affected: &mut BTreeSet<String>,
) -> Result<()> {
    let mut q=tx.prepare_cached("SELECT trace FROM dated_inputs WHERE series=? AND (started,trace)>(?,?) ORDER BY started,trace LIMIT ?")?;
    for r in q.query_map(params![series, start, id, NEIGHBORS], |r| r.get(0))? {
        affected.insert(r?);
    }
    Ok(())
}

fn refresh(tx: &Transaction<'_>, trace: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM observations WHERE trace_id=? AND n=-4 AND kind='newer_record'",
        [trace],
    )?;
    let target:Option<(String,i64,String,String,String,String)>=tx.query_row(
        "SELECT series,started,thread,day,ceiling,receipt FROM dated_inputs WHERE trace=? AND ceiling IS NOT NULL AND day<ceiling",
        [trace],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
    let Some((series, start, thread, day, ceiling, data)) = target else {
        return Ok(());
    };
    let current: Value = serde_json::from_str(&data)?;
    let mut q=tx.prepare_cached("SELECT receipt FROM (
        SELECT day,ended,thread,receipt,started,trace FROM dated_inputs WHERE series=? AND (started,trace)<(?,?)
        ORDER BY started DESC,trace DESC LIMIT ?) WHERE day>? AND day<=? AND ended<? AND thread!=?
        ORDER BY day DESC,started DESC,trace DESC")?;
    let mut rows = q.query(params![
        series, start, trace, NEIGHBORS, day, ceiling, start, thread
    ])?;
    let terms = json!([
        current["record"]["measurement"],
        current["record"]["identity"]
    ])
    .to_string();
    while let Some(row) = rows.next()? {
        let peer: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        if !intent::comparable(
            current["request"].as_str().unwrap_or_default(),
            peer["record"]["question"].as_str().unwrap_or_default(),
            &terms,
        ) {
            continue;
        }
        let group = current["group"]
            .as_str()
            .ok_or("Missing dated record group")?;
        let detail = json!({"sources":[],"factor":group,"current":current,"peer":peer,"ceiling":(ceiling!="9999-12-31").then_some(&ceiling)});
        tx.execute(
            "INSERT INTO observations VALUES(?,-4,?,'newer_record',?,?,?)",
            params![
                trace,
                current["call"].as_str(),
                group,
                start.div_euclid(1_000_000_000),
                detail.to_string()
            ],
        )?;
        break;
    }
    Ok(())
}

pub(super) fn update(
    tx: &Transaction<'_>,
    id: &str,
    run: Option<&Run>,
    meta: &str,
    workflow: Option<&str>,
) -> Result<()> {
    let old:Option<Slot>=tx.query_row("SELECT series,started,ended,thread,day,ceiling,receipt FROM dated_inputs WHERE trace=?",[id],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
    let new = run.zip(workflow).and_then(|(r, w)| extract(r, meta, w));
    if old == new {
        return Ok(());
    }
    let mut affected = BTreeSet::from([id.to_owned()]);
    if let Some((series, start, ..)) = old {
        successors(tx, &series, start, id, &mut affected)?;
        tx.execute("DELETE FROM dated_inputs WHERE trace=?", [id])?;
    }
    if let Some((series, start, end, thread, day, ceiling, data)) = new {
        tx.execute(
            "INSERT INTO dated_inputs VALUES(?,?,?,?,?,?,?,?)",
            params![id, series, start, end, thread, day, ceiling, data],
        )?;
        successors(tx, &series, start, id, &mut affected)?;
    }
    refresh_all(tx, affected)
}

pub(super) fn expiring(tx: &Transaction<'_>, cutoff: i64) -> Result<BTreeSet<String>> {
    let mut q=tx.prepare_cached("SELECT d.trace,d.series,d.started FROM dated_inputs d JOIN traces t ON t.id=d.trace WHERE t.seen<?")?;
    let mut rows = q.query([cutoff])?;
    let mut affected = BTreeSet::new();
    while let Some(r) = rows.next()? {
        successors(
            tx,
            r.get_ref(1)?.as_str()?,
            r.get(2)?,
            r.get_ref(0)?.as_str()?,
            &mut affected,
        )?;
    }
    Ok(affected)
}
pub(super) fn refresh_all(tx: &Transaction<'_>, ids: BTreeSet<String>) -> Result<()> {
    for id in ids {
        refresh(tx, &id)?;
    }
    Ok(())
}
