//! Report source-list counts separately from captured document details.
use super::store::{append_scope, append_window};
use crate::Result;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS search_results(
    trace_id TEXT NOT NULL, call_id TEXT NOT NULL, reported INTEGER, field TEXT,
    PRIMARY KEY(trace_id, call_id), FOREIGN KEY(trace_id,call_id)
        REFERENCES captured_calls(trace_id,call_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS empty_search_results ON search_results(trace_id,call_id) WHERE reported=0;";

pub(super) fn summary(
    db: &Connection,
    filters: &BTreeMap<String, String>,
    include_examples: bool,
) -> Result<Value> {
    let snapshot = db.unchecked_transaction()?;
    let mut from = " FROM search_results s JOIN traces t ON t.id=s.trace_id JOIN captured_calls c
        ON c.trace_id=s.trace_id AND c.call_id=s.call_id WHERE 1"
        .to_owned();
    let mut args = vec![];
    append_scope(&mut from, &mut args, filters)?;
    append_window(&mut from, &mut args, "c.started", filters)?;
    for (key, column) in [("trace", "s.trace_id"), ("call", "s.call_id")] {
        if let Some(value) = filters.get(key).filter(|s| !s.is_empty()) {
            from.push_str(&format!(" AND {column}=?"));
            args.push(value.clone());
        }
    }
    let totals = format!(
        "SELECT count(*) FILTER(WHERE reported=0),count(*) FILTER(WHERE reported>0),
        count(*) FILTER(WHERE reported IS NULL){from}"
    );
    let mut result = snapshot.query_row(&totals,params_from_iter(&args),|row| Ok(json!({
        "empty":row.get::<_,usize>(0)?, "nonempty":row.get::<_,usize>(1)?, "unknown":row.get::<_,usize>(2)?,
    })))?;
    if include_examples {
        let mut query = snapshot.prepare(&format!(
            "SELECT s.trace_id,s.call_id,s.field{from}
            AND reported=0 ORDER BY c.started DESC,s.trace_id,s.call_id LIMIT 5"
        ))?;
        let examples = query.query_map(params_from_iter(&args),|r| Ok(json!({
            "trace":r.get::<_,String>(0)?, "call":r.get::<_,String>(1)?, "field":r.get::<_,String>(2)?,
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        result["examples"] = json!(examples);
    }
    Ok(result)
}
