//! Prepare a proposal-only replay for an explicit reference to an unlisted function.

use super::{Case, Intervention, Location, MatchRule, Operation, SamplingDesign};
use crate::{tool_contract::declaration, Availability, Run, TextRange};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeSet, sync::LazyLock};

static DIRECTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?P<sentence>(?:Use|Call|Invoke) `?(?P<name>[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)+)`?(?:\(\))? to [^.!?\n]{1,180}[.!?])").unwrap()
});

/// The byte range is relative to the decoded description at `description_pointer`.
#[derive(Debug, Serialize)]
pub struct Reference {
    pub function: String,
    pub referenced_function: String,
    pub description_pointer: String,
    pub sentence: String,
    pub text_range: TextRange,
}

/// An exact source reference paired with the replay case for removing its instruction.
#[derive(Debug, Serialize)]
pub struct Plan {
    #[serde(flatten)]
    pub reference: Reference,
    pub case: Case,
}

/// Return one unambiguous edit on a recorded text response. Keep dynamic or incomplete catalogs unassessed.
pub fn plan(run: &Run, call_id: &str) -> Option<Plan> {
    let call = run.calls.iter().find(|c| c.id == call_id)?;
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    if decision.kind != "model_output" || !decision.outcome.is_string() {
        return None;
    }
    let request = call.recorded_request.as_ref()?.parse().ok()?;
    if request.get("tool_choice").is_some_and(|v| v != "auto")
        || request.get("n").is_some_and(|v| v != 1)
        || request
            .get("previous_response_id")
            .is_some_and(|v| !v.is_null())
        || request["messages"].as_array()?.last()?["role"] != "user"
    {
        return None;
    }
    let tools = request["tools"].as_array()?;
    let mut names = BTreeSet::new();
    for tool in tools {
        let name = declaration(tool)?.0["name"].as_str()?;
        if name.is_empty() || !names.insert(name) {
            return None;
        }
    }
    let mut selected = None;
    for (index, tool) in tools.iter().enumerate() {
        let (function, _, prefix) = declaration(tool)?;
        let suffix = format!("{prefix}/description");
        let Some(description) = function["description"].as_str() else {
            continue;
        };
        for captures in DIRECTIVE.captures_iter(description) {
            let name = captures.name("name")?.as_str();
            if names.contains(name) {
                continue;
            }
            let sentence = captures.name("sentence")?;
            let before = description[..sentence.start()].trim_end_matches([' ', '\t']);
            if !(before.is_empty() || before.ends_with(['.', '!', '?', '\n']))
                || description[sentence.end()..].starts_with(|c: char| !c.is_whitespace())
            {
                continue;
            }
            if selected.is_some() {
                return None;
            }
            let range = TextRange {
                start_byte: sentence.start(),
                end_byte: sentence.end(),
            };
            let mut replacement = tool.clone();
            // Remove a preceding horizontal separator while preserving line boundaries.
            let mut edited = description.to_owned();
            let start = before.len();
            edited.replace_range(start..range.end_byte, "");
            *replacement.pointer_mut(&suffix)? = Value::String(edited);
            let mut sources = call.context.iter().filter(|item| {
                item.kind == "tool_definition"
                    && item.availability == Availability::Included
                    && item
                        .text
                        .as_ref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .as_ref()
                        == Some(tool)
            });
            let source = sources.next()?;
            if sources.next().is_some() {
                return None;
            }
            selected = Some((
                Reference {
                    function: function["name"].as_str()?.to_owned(),
                    referenced_function: name.to_owned(),
                    description_pointer: format!("/tools/{index}{suffix}"),
                    sentence: sentence.as_str().to_owned(),
                    text_range: range,
                },
                Intervention {
                    context_id: source.id.clone(),
                    pointer: format!("/tools/{index}"),
                    operation: Operation::ReplaceJson,
                    text_range: None,
                    replacement: replacement.to_string(),
                },
            ));
        }
    }
    let (reference, edit) = selected?;
    let id = super::sha256(
        serde_json::to_vec(&(
            "catalog-reference-v1",
            &run.id,
            &call.id,
            &decision.id,
            &edit,
        ))
        .ok()?
        .as_slice(),
    );
    let case = Case {
        version: 1,
        id,
        runner_id: "local-proposal-runner".into(),
        location: Location {
            run_id: run.id.clone(),
            call_id: call.id.clone(),
            decision_id: decision.id.clone(),
        },
        request,
        samples: 3,
        interventions: vec![edit],
        match_rule: MatchRule::KindAndLabel,
        test_pair: false,
        negative_control_context_id: None,
        sampling_design: SamplingDesign::Unspecified,
    };
    super::validate_case(&case, [run]).ok()?;
    Some(Plan { reference, case })
}
