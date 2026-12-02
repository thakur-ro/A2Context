//! Stop sampling as soon as the evidence can no longer support a recommendation.
use super::retrieval_review::{sample_at, Reviewer};
use crate::Result;
use a2context::{
    replay::{self, batch, retrieval_expansion::Plan, Trial},
    Run,
};
use serde_json::Value;

pub(super) struct Measurement {
    pub status: &'static str,
    pub proposals: usize,
    pub report: Option<replay::Replay>,
    pub controls: Vec<replay::Choice>,
}

pub(super) fn measure(reviewer: &Reviewer<'_>, run: &Run, plan: &Plan) -> Result<Measurement> {
    let prepared = batch::prepare(&plan.case, [run])?;
    let original = &prepared.conditions[0];
    let expanded = &prepared.conditions[1];
    let expanded_request: Value = serde_json::from_str(&expanded.body)?;
    let mut outcome = Measurement {
        status: "incomplete",
        proposals: 0,
        report: None,
        controls: Vec::new(),
    };
    let mut sample = |body: &Value, index: usize| {
        outcome.proposals += 1;
        sample_at(reviewer, body, index)
    };
    let mut edited_trials = Vec::new();
    for index in 0..plan.case.samples {
        let Some(choice) = sample(&expanded_request, index) else {
            return Ok(outcome);
        };
        if plan.changed_cell(&choice).is_none()
            || edited_trials.first().is_some_and(|t| t != &choice)
        {
            outcome.status = "screened_out";
            return Ok(outcome);
        }
        edited_trials.push(choice);
    }
    let mut baseline = Vec::new();
    let mut controls = Vec::new();
    for (request, trials) in [
        (&plan.case.request, &mut baseline),
        (&plan.reversed, &mut controls),
    ] {
        for index in 0..plan.case.samples {
            let Some(choice) = sample(request, index) else {
                return Ok(outcome);
            };
            if choice != plan.recorded {
                outcome.status = "inconclusive";
                return Ok(outcome);
            }
            trials.push(choice);
        }
    }
    outcome.controls = controls;
    let conditions = [(original, baseline), (expanded, edited_trials)]
        .into_iter()
        .map(|(condition, choices)| batch::ConditionTrials {
            context_ids: condition
                .context_ids
                .iter()
                .map(|s| s.to_string())
                .collect(),
            request_sha256: condition.request_sha256.clone(),
            trials: choices
                .into_iter()
                .map(|choice| Trial::Completed { choice })
                .collect(),
        })
        .collect();
    let report = batch::score(
        &plan.case,
        [run],
        batch::Batch {
            version: 1,
            plan_id: prepared.plan_id,
            conditions,
        },
    )?;
    outcome.status = "finding";
    outcome.report = Some(report);
    Ok(outcome)
}
