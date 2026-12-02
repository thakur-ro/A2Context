//! Opt-in proposal worker. Reserve its lifetime budget before starting an external runner.
use super::{params, Store};
use crate::Result;
use a2context::{
    replay::{self, retrieval_order},
    Call, Run,
};
use rusqlite::TransactionBehavior;
use serde_json::json;
use std::{path::Path, process::Stdio, time::Duration};

#[derive(Clone, Copy)]
pub enum Review {
    CatalogOrder,
    RetrievedOrder,
    ToolOrder,
    Expansion,
    RenderText,
    FollowThrough,
}

impl Review {
    fn reservation(self) -> u64 {
        match self {
            Self::CatalogOrder => 3 * replay::catalog_order::SAMPLES as u64,
            Self::RenderText => 4,
            Self::FollowThrough => 2 * replay::follow_through::SAMPLES as u64,
            Self::Expansion => 3 * replay::retrieval_expansion::SAMPLES as u64,
            Self::RetrievedOrder | Self::ToolOrder => 2 * retrieval_order::TRIALS_PER_ORDER as u64,
        }
    }

    fn case(self, run: &Run, call: &Call) -> Option<replay::Case> {
        match self {
            Self::CatalogOrder => replay::catalog_order::plan(run, &call.id, None),
            Self::ToolOrder => replay::tool_order::plan(run, call),
            Self::FollowThrough => replay::follow_through::plan(run, call),
            Self::RetrievedOrder => retrieval_order::plan(run, call).map(|plan| plan.case),
            Self::RenderText | Self::Expansion => None,
        }
    }
}

pub(in crate::sidecar) fn proposal_experiments(run: &Run, call: &Call) -> serde_json::Value {
    let experiments: Vec<_> = [
        (Review::CatalogOrder, "catalog_order"),
        (Review::RetrievedOrder, "retrieval_order"),
        (Review::ToolOrder, "tool_order"),
        (Review::FollowThrough, "follow_through"),
    ]
    .into_iter()
    .filter_map(|(mode, kind)| {
        let case = mode.case(run, call)?;
        replay::batch::prepare(&case, std::slice::from_ref(run)).ok()?;
        Some(json!({"kind":kind,"case":case,"proposal_limit":mode.reservation()}))
    })
    .collect();
    if experiments.is_empty() {
        return json!({"experiments":[]});
    }
    json!({"experiments":experiments,"evidence":[run]})
}

pub fn review(args: &[&str], mode: Review) -> Result<()> {
    let (options, command) = args.split_at(
        args.iter()
            .position(|a| *a == "--")
            .ok_or("Specify a proposal runner after --")?,
    );
    let [_, program, runner_args @ ..] = command else {
        return Err("Missing proposal runner".into());
    };
    let [path, workflow, runner, budget, flags @ ..] = options else {
        return Err("Expected database, workflow, runner ID and proposal budget".into());
    };
    let follow = match flags {
        [] => false,
        ["--follow"] => true,
        _ => return Err("Unknown retrieval review option".into()),
    };
    let budget: u32 = budget.parse()?;
    if !Path::new(path).is_file() || workflow.trim().is_empty() || runner.trim().is_empty() {
        return Err(
            "Specify an existing sidecar database and nonempty workflow and runner IDs".into(),
        );
    }
    let mut store = Store::open(Path::new(path))?;
    let enabled: bool = store.0.query_row(
        "SELECT json_extract(value,'$[0]') FROM policy WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    if !enabled {
        return Err("This workflow needs captured request content to prepare a replay".into());
    }
    store.upgrade_observations()?;
    store.0.execute_batch("CREATE TABLE IF NOT EXISTS retrieval_review_budget (
        workflow TEXT, runner TEXT, reserved INTEGER NOT NULL, PRIMARY KEY(workflow,runner)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS retrieval_review_jobs (
        workflow TEXT, runner TEXT, plan TEXT, trace TEXT NOT NULL REFERENCES traces(id) ON DELETE CASCADE,
        status TEXT NOT NULL, PRIMARY KEY(workflow,runner,plan)) WITHOUT ROWID;")?;
    let reviewer = Reviewer {
        workflow,
        runner,
        mode,
        budget,
        program,
        args: runner_args,
    };
    let key = reviewer.budget_key();
    store.0.execute(
        "INSERT OR IGNORE INTO retrieval_review_budget VALUES(?,?,0)",
        params![workflow, key],
    )?;
    let mut since = 0;
    loop {
        let next_scan = crate::sidecar::now().saturating_sub(1);
        let mut after = String::new();
        while store.reserved(workflow, &key)? + mode.reservation() <= u64::from(budget) {
            let mut stmt = store.0.prepare("SELECT id FROM traces WHERE workflow=? AND seen>=? AND id>? AND with_request>0 ORDER BY id LIMIT 16")?;
            let ids = stmt
                .query_map(params![workflow, since, after], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            let Some(last) = ids.last() else {
                break;
            };
            after.clone_from(last);
            for id in ids {
                let Some(run) = store.trace(&id)? else {
                    continue;
                };
                for call in &run.calls {
                    match mode {
                        Review::RenderText => {
                            super::render_review::measure(&reviewer, &mut store, &run, call)?;
                            continue;
                        }
                        Review::Expansion => {
                            if let Some(plan) = replay::retrieval_expansion::plan(&run, call) {
                                reviewer.expand(&mut store, &run, plan)?;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    let Some(plan) = mode.case(&run, call) else {
                        continue;
                    };
                    reviewer.measure(&mut store, &run, call, plan)?;
                }
            }
        }
        let used = store.reserved(workflow, &key)?;
        if !follow || used + mode.reservation() > u64::from(budget) {
            println!(
                "{}",
                if matches!(mode, Review::RenderText) {
                    json!({"reserved_renders":used,"budget":budget})
                } else {
                    json!({"reserved_proposals":used,"budget":budget})
                }
            );
            return Ok(());
        }
        since = next_scan;
        std::thread::sleep(Duration::from_secs(5));
    }
}

pub(super) struct Reviewer<'a> {
    pub(super) workflow: &'a str,
    pub(super) runner: &'a str,
    pub(super) budget: u32,
    mode: Review,
    pub(super) program: &'a str,
    pub(super) args: &'a [&'a str],
}

pub(super) fn sample_at(
    reviewer: &Reviewer<'_>,
    body: &serde_json::Value,
    index: usize,
) -> Option<replay::Choice> {
    crate::sample_round(
        reviewer.program,
        reviewer.args,
        body,
        index,
        Stdio::inherit(),
    )
    .ok()
}

impl Reviewer<'_> {
    pub(super) fn budget_key(&self) -> String {
        if matches!(self.mode, Review::RenderText) {
            format!("render\0{}", self.runner)
        } else {
            self.runner.into()
        }
    }

    fn expand(
        &self,
        store: &mut Store,
        run: &Run,
        mut plan: replay::retrieval_expansion::Plan,
    ) -> Result<()> {
        plan.case.runner_id = self.runner.to_owned();
        plan.case.id =
            super::super::findings::digest(json!([plan.case.id, self.runner]).to_string());
        if !store.reserve(
            self.workflow,
            self.runner,
            self.budget,
            &plan.case.id,
            &run.id,
            self.mode.reservation(),
        )? {
            return Ok(());
        }
        let outcome = super::expansion_review::measure(self, run, &plan)?;
        if let Some(report) = outcome.report {
            store
                .attach(&report, crate::sidecar::now())
                .map_err(|(_, msg)| msg)?;
        }
        // Keep the full reservation if a worker exits before committing its actual usage.
        let tx = store
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE retrieval_review_jobs SET status=? WHERE workflow=? AND runner=? AND plan=?",
            params![outcome.status, self.workflow, self.runner, plan.case.id],
        )?;
        tx.execute(
            "UPDATE retrieval_review_budget SET reserved=reserved-? WHERE workflow=? AND runner=?",
            params![
                self.mode.reservation() - outcome.proposals as u64,
                self.workflow,
                self.runner
            ],
        )?;
        tx.commit()?;
        println!(
            "{}",
            json!({"trace":run.id,"call":plan.case.location.call_id,"status":outcome.status,"proposals":outcome.proposals,"reversed":outcome.controls})
        );
        Ok(())
    }

    fn measure(
        &self,
        store: &mut Store,
        run: &Run,
        call: &Call,
        mut case: replay::Case,
    ) -> Result<()> {
        case.runner_id = self.runner.to_owned();
        case.id = super::super::findings::digest(json!([case.id, self.runner]).to_string());
        let key = &case.id;
        if !store.reserve(
            self.workflow,
            self.runner,
            self.budget,
            key,
            &run.id,
            self.mode.reservation(),
        )? {
            return Ok(());
        }
        let mut attempts = 0;
        let result = replay::execute_rounds(&case, std::slice::from_ref(run), |body, round| {
            attempts += 1;
            sample_at(self, body, round)
        })?;
        let (change, unchanged) = match self.mode {
            Review::FollowThrough => (replay::follow_through::effect(run, call, &result), false),
            Review::ToolOrder => (
                replay::tool_order::effect(run, call, &result),
                replay::tool_order::stable_answers(&result).is_some_and(|(a, b)| a == b),
            ),
            Review::RetrievedOrder => (
                retrieval_order::effect(run, call, &result),
                retrieval_order::stable_answers(&result).is_some_and(|(a, b)| a == b),
            ),
            Review::CatalogOrder => (
                replay::catalog_order::effect(run, call, &result),
                std::iter::once(&result.baseline_summary)
                    .chain(result.variants.iter().map(|v| &v.summary))
                    .all(|s| s.target_status() == replay::TargetStatus::Met),
            ),
            Review::Expansion | Review::RenderText => {
                unreachable!("this review uses a separate runner")
            }
        };
        let status = if change.is_some() {
            store
                .attach(&result, crate::sidecar::now())
                .map_err(|(_, msg)| msg)?;
            "finding"
        } else if result.baseline_summary.completed < case.samples
            || result
                .variants
                .iter()
                .any(|v| v.summary.completed < case.samples)
        {
            "incomplete"
        } else if unchanged {
            "unchanged"
        } else {
            "inconclusive"
        };
        store.0.execute(
            "UPDATE retrieval_review_jobs SET status=? WHERE workflow=? AND runner=? AND plan=?",
            params![status, self.workflow, self.runner, key],
        )?;
        println!(
            "{}",
            json!({"trace":run.id,"call":call.id,"status":status,"proposals":attempts})
        );
        Ok(())
    }
}

impl Store {
    fn reserved(&self, workflow: &str, runner: &str) -> Result<u64> {
        Ok(self.0.query_row(
            "SELECT reserved FROM retrieval_review_budget WHERE workflow=? AND runner=?",
            params![workflow, runner],
            |row| row.get(0),
        )?)
    }

    pub(super) fn reserve(
        &mut self,
        workflow: &str,
        runner: &str,
        budget: u32,
        plan: &str,
        trace: &str,
        cost: u64,
    ) -> Result<bool> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO retrieval_review_jobs
            SELECT ?1,?2,?3,id,'reserved' FROM traces WHERE id=?4 AND workflow=?1",
            params![workflow, runner, plan, trace],
        )?;
        if inserted == 0 {
            return Ok(false);
        }
        let charged = tx.execute(
            "UPDATE retrieval_review_budget SET reserved=reserved+?3
            WHERE workflow=?1 AND runner=?2 AND reserved+?3<=?4",
            params![workflow, runner, cost, budget],
        )?;
        if charged == 0 {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }
}
