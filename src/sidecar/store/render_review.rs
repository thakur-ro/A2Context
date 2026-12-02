//! Optional renderer measurements made after the request has left the inference path.
use super::{load_run, params, refresh_findings, retrieval_review::Reviewer, Store};
use crate::Result;
use a2context::{
    pending::rendering::{
        self,
        text::{self, Captured, Selection},
    },
    preflight, Call, Evidence, Run,
};
use rusqlite::{Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::process::Stdio;

pub(super) const SCHEMA:&str="CREATE TABLE IF NOT EXISTS render_measurements(
    trace_id TEXT NOT NULL REFERENCES traces(id) ON DELETE CASCADE,call_id TEXT NOT NULL,job TEXT NOT NULL,
    receipt TEXT NOT NULL, PRIMARY KEY(trace_id,call_id,job)) WITHOUT ROWID;";

pub(super) fn observations(
    tx: &Transaction<'_>,
    run: &Run,
    rows: &mut Vec<super::findings::Observation>,
) -> Result<()> {
    let mut stmt =
        tx.prepare_cached("SELECT call_id,receipt FROM render_measurements WHERE trace_id=?")?;
    let mut records = stmt.query([&run.id])?;
    while let Some(row) = records.next()? {
        let id = row.get_ref(0)?.as_str()?;
        let Some(call) = run.calls.iter().find(|c| c.id == id) else {
            continue;
        };
        let captured: Captured = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
        super::findings::render_findings(run, call, &captured, rows);
    }
    Ok(())
}

pub(super) fn measure(
    reviewer: &Reviewer<'_>,
    store: &mut Store,
    run: &Run,
    call: &Call,
) -> Result<()> {
    let Some(request) = &call.recorded_request else {
        return Ok(());
    };
    let body: Value = serde_json::from_str(&request.body)?;
    let Ok(selection) = text::inferred(&body) else {
        return Ok(());
    };
    let key = reviewer.budget_key();
    for pointer in selection.fields {
        if body
            .pointer(&pointer)
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty() || s.contains("__REDACTED__"))
        {
            continue;
        }
        let job = super::findings::digest(
            json!([
                "render-text-v2",
                run.id,
                call.id,
                super::findings::digest(&request.body),
                pointer,
                reviewer.runner
            ])
            .to_string(),
        );
        if !store.reserve(reviewer.workflow, &key, reviewer.budget, &job, &run.id, 4)? {
            continue;
        }
        let input = preflight::Request {
            version: 1,
            scope: None,
            attributes: serde_json::Map::from_iter([(
                "a2context.request.body".into(),
                json!(request.body),
            )]),
        };
        let attempt = text::measure(
            input,
            Some(Selection {
                fields: vec![pointer],
                control: selection.control.clone(),
            }),
            |batch| {
                crate::run_json(reviewer.program, reviewer.args, batch, Stdio::inherit())
                    .map_err(|e| e.to_string())
            },
        );
        let tx = store
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut status = "unavailable";
        if let Ok(mut input) = attempt {
            let report = serde_json::from_value(
                input
                    .attributes
                    .remove(rendering::ATTRIBUTE)
                    .ok_or("Missing render receipt")?,
            )?;
            let receipt = Captured {
                evidence: Evidence {
                    span_id: call.span_id.clone(),
                    field: "local.render_check".into(),
                    message_index: None,
                    part_index: None,
                },
                report,
            };
            if let Some(current) = load_run(&tx, &run.id)? {
                if let Some(view) = current
                    .calls
                    .iter()
                    .find(|c| c.id == call.id)
                    .and_then(|c| receipt.verified(c))
                {
                    tx.execute(
                        "INSERT INTO render_measurements VALUES(?,?,?,?)",
                        params![run.id, call.id, job, serde_json::to_string(&receipt)?],
                    )?;
                    refresh_findings(&tx, &current)?;
                    status = if view["unchanged"] == 1 {
                        "finding"
                    } else if view["controls_passed"] == true && view["unrenderable"] == 0 {
                        "changed"
                    } else {
                        "inconclusive"
                    };
                }
            }
        }
        tx.execute(
            "UPDATE retrieval_review_jobs SET status=? WHERE workflow=? AND runner=? AND plan=?",
            params![status, reviewer.workflow, key, job],
        )?;
        tx.commit()?;
        println!(
            "{}",
            json!({"trace":run.id,"call":call.id,"status":status,"reserved_renders":4})
        );
    }
    Ok(())
}
