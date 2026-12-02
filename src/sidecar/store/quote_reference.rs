//! Optional reference checks for the quoted amount in a specific recorded reply.
use super::{load_run, params, refresh_findings, Store};
use crate::Result;
use rusqlite::{OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS quote_references (
    trace TEXT NOT NULL REFERENCES traces(id) ON DELETE CASCADE, call TEXT NOT NULL,
    witness TEXT NOT NULL, reference TEXT NOT NULL, PRIMARY KEY(trace,call,witness)) WITHOUT ROWID";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    trace: String,
    call: String,
    replay: String,
    expected: u64,
    pointer: String,
    basis: String,
}

pub fn record(database: &str) -> Result<()> {
    let r: Reference = serde_json::from_reader(std::io::stdin().lock())?;
    if !Path::new(database).is_file()
        || r.basis.trim().is_empty()
        || r.basis.len() > 1024
        || r.pointer.len() > 1024
    {
        return Err("Specify an existing database, a tool-result JSON pointer, and a short reference source.".into());
    }
    let mut store = Store::open(Path::new(database))?;
    store.upgrade_observations()?;
    let tx = store
        .0
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let detail: String = tx.query_row("SELECT json_extract(detail,'$.tool_record_order') FROM observations
        WHERE trace_id=? AND call_id=? AND kind='replay' AND json_extract(detail,'$.measurement.replay_id')=?
        AND json_type(detail,'$.tool_record_order')='object'",params![r.trace,r.call,r.replay],|row|row.get(0))
        .optional()?.ok_or("No tool-order finding matches the trace, call and replay.")?;
    let order: Value = serde_json::from_str(&detail)?;
    let witness = order["answer_witness"]
        .as_str()
        .ok_or("Missing recorded reply identity")?;
    let run = load_run(&tx, &r.trace)?.ok_or("Missing source trace")?;
    let call = run
        .calls
        .iter()
        .find(|c| c.id == r.call)
        .ok_or("Missing model call")?;
    let [received] = call.tool_results.as_slice() else {
        return Err("Expected one received result".into());
    };
    let payload = received
        .outcome
        .as_ref()
        .and_then(Value::as_str)
        .ok_or("Missing received records")?;
    if a2context::replay::tool_order::record_integer(payload, &r.pointer) != Some(r.expected) {
        return Err(
            "The referenced integer must match that JSON pointer in the received tool result."
                .into(),
        );
    }
    let reference = json!({"expected":r.expected,"pointer":r.pointer,"basis":r.basis,"matches":order["original"]==r.expected});
    tx.execute(
        "INSERT INTO quote_references VALUES(?,?,?,?) ON CONFLICT(trace,call,witness)
        DO UPDATE SET reference=excluded.reference",
        params![r.trace, r.call, witness, reference.to_string()],
    )?;
    refresh_findings(&tx, &run)?;
    tx.commit()?;
    println!("{reference}");
    Ok(())
}
