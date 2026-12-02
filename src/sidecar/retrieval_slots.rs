//! Find a recurring short response when a usually populated part of the request is empty.
mod shape;

use crate::Result;
use a2context::Run;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::json;
use shape::Sample;
use std::collections::BTreeSet;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS retrieval_slot_inputs(
 trace TEXT PRIMARY KEY REFERENCES traces(id) ON DELETE CASCADE,
 pattern TEXT NOT NULL, observed INTEGER NOT NULL, sample TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS retrieval_slot_window ON retrieval_slot_inputs(pattern,observed DESC,trace DESC);";

fn refresh(tx: &Transaction<'_>, pattern: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM observations WHERE kind='retrieval_slot' AND group_id=?",
        [pattern],
    )?;
    let mut query = tx.prepare_cached(
        "SELECT trace,observed,sample FROM retrieval_slot_inputs
        WHERE pattern=? ORDER BY observed DESC,trace DESC LIMIT 128",
    )?;
    let mut rows = query.query([pattern])?;
    let mut seen = BTreeSet::new();
    let mut filled = Vec::new();
    let mut empty = Vec::new();
    while let Some(row) = rows.next()? {
        let sample: Sample = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
        if seen.insert(sample.query.clone()) {
            let entry = (row.get::<_, String>(0)?, row.get::<_, i64>(1)?, sample);
            if entry.2.slot.is_some() {
                filled.push(entry);
            } else {
                empty.push(entry);
            }
        }
    }
    if filled.len() < 5 || empty.len() < 3 {
        return Ok(());
    }
    let (peer, _, example) = &filled[0];
    let Some((after_query, offset)) = example.slot else {
        return Ok(());
    };
    let Some(reply) = empty[0].2.short_answer.as_deref() else {
        return Ok(());
    };
    let filled_same = filled
        .iter()
        .filter(|e| e.2.answer_hash == empty[0].2.answer_hash)
        .count();
    if filled.iter().any(|e| e.2.slot != example.slot)
        || empty
            .iter()
            .any(|e| e.2.short_answer.as_deref() != Some(reply))
        || 2 * filled_same > filled.len()
    {
        return Ok(());
    }
    let mut insert =
        tx.prepare_cached("INSERT INTO observations VALUES(?1,-3,?2,'retrieval_slot',?3,?4,?5)")?;
    for (trace, observed, sample) in &empty {
        let byte = if after_query {
            sample.query_end + offset
        } else {
            offset
        };
        let detail = json!({"sources":[],"factor":pattern,"question":sample.query,"reply":reply,
            "pointer":sample.pointer,"byte":byte,"decision":sample.decision,"retrieval":sample.retrieval,
            "blank":empty.len(),"filled":filled.len(),"filled_same":filled_same,
            "peer":{"trace":peer,"call":example.call,"retrieval":example.retrieval,"pointer":example.pointer,
                    "bytes":example.document_bytes,"documents":example.documents,"excerpt":example.passage_preview}});
        insert.execute(params![
            trace,
            sample.call,
            pattern,
            observed,
            detail.to_string()
        ])?;
    }
    Ok(())
}

pub(super) fn update(
    tx: &Transaction<'_>,
    trace: &str,
    run: Option<&Run>,
    scope: &str,
    workflow: Option<&str>,
) -> Result<()> {
    let old: Option<(String, i64, String)> = tx
        .query_row(
            "SELECT pattern,observed,sample FROM retrieval_slot_inputs WHERE trace=?",
            [trace],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let sample = run
        .zip(workflow)
        .and_then(|(r, w)| shape::extract(r, scope, w));
    let new = match sample {
        Some((key, observed, s)) => Some((key, observed, serde_json::to_string(&s)?)),
        None => None,
    };
    if old == new {
        return Ok(());
    }
    let mut affected = BTreeSet::new();
    if let Some((key, _, _)) = old {
        tx.execute("DELETE FROM retrieval_slot_inputs WHERE trace=?", [trace])?;
        affected.insert(key);
    }
    if let Some((key, observed, data)) = new {
        tx.execute(
            "INSERT INTO retrieval_slot_inputs VALUES(?,?,?,?)",
            params![trace, key, observed, data],
        )?;
        affected.insert(key);
    }
    for key in affected {
        refresh(tx, &key)?;
    }
    Ok(())
}

pub(super) fn expiring(tx: &Transaction<'_>, cutoff: i64) -> Result<Vec<String>> {
    let mut q = tx.prepare_cached("SELECT DISTINCT s.pattern FROM traces t JOIN retrieval_slot_inputs s ON s.trace=t.id WHERE t.seen<?")?;
    let rows = q.query_map([cutoff], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn after_purge(tx: &Transaction<'_>, patterns: &[String]) -> Result<()> {
    for key in patterns {
        refresh(tx, key)?;
    }
    Ok(())
}
