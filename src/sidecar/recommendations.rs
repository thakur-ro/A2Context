use super::findings::{self, Observation};
use a2context::{activation, pending, replay, Availability, Call, Run};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
pub struct Action {
    title: &'static str,
    next: &'static str,
    basis: &'static str,
}

fn checked_source_fragments(
    call: &Call,
    coverage: &a2context::preflight::SourceCoverage,
) -> Vec<Value> {
    call.context
        .iter()
        .filter(|item| item.availability == Availability::Included)
        .filter_map(|item| {
            let source = item.source_id.as_ref()?;
            let range = item.request_fragment.as_ref()?;
            let expected = coverage.expected_text_sha256.get(source)?;
            let captured = findings::digest(item.text.as_ref()?);
            Some(json!({
                "id": item.id, "source": source, "version": item.source_version,
                "request_fragment": range, "captured_text_sha256": captured, "matches": captured == *expected,
            }))
        })
        .collect()
}

/// Recommend a follow-up only from the eligible trials on this occurrence.
pub(super) fn conflict_action(test: &Value) -> Action {
    let mut outcomes = test["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|source| source["comparisons"].as_array().into_iter().flatten())
        .filter_map(|comparison| comparison["changed"].as_bool());
    if outcomes.clone().any(|changed| changed) {
        Action {
            title: "Repeat the edit that changed the proposal",
            next: "Open a changed comparison to check its replacement and outcome. Repeat that edit on a fresh request with the same rule scope before updating the workflow.",
            basis: "Declared disagreement with a measured change on this call",
        }
    } else if outcomes.next().is_some() {
        Action {
            title: "Review which edits preserved the proposal",
            next: "Check the tested replacements and try the other declaration or a different wording. A matching proposal applies to that comparison.",
            basis: "Declared disagreement with matching replayed proposals",
        }
    } else {
        action("conflict", &Value::Null)
    }
}

pub fn action(kind: &str, detail: &Value) -> Action {
    let (title, next, basis) = match kind {
        "render_omission" => ("Check how the renderer handles this field","Inspect the measured field in the request builder. Repeat the check after moving its text to the provider’s documented input location.","Removing the field preserved the rendered prompt. The unchanged repeat matched and the control edit changed the prompt."),
        "replay" if detail["follow_through"].is_object() => (
            "Check whether the proposed call advances the task",
            "Compare the proposed arguments with the user request and tool result. Try the edit on fresh requests before changing the workflow.",
            "Both original replays returned text. Both edited replays proposed the same named tool. These trials did not execute the tool.",
        ),
        "replay" if detail["tool_record_order"].is_object() => (
            "Check the quoted price against the tool result",
            "Compare the quote with the eligible records. Check whether their order should affect this answer.",
            "The same tool result in reverse order consistently produced a different price.",
        ),
        "replay" if detail["value_edit"]["appended_record"].is_object() => (
            "Compare the added record with the subject of the answer",
            "Check whose record supplied the matching value and whom the output names.",
            "The new output value appeared in a record added during replay",
        ),
        "replay" if detail["value_edit"].is_object() => (
            "Inspect the value that followed the source edit",
            "Compare the source and output excerpts. Check that the value describes the intended subject.",
            "The measured output field followed a single substitution in every tested replay",
        ),
        "replay" if detail["retrieval_expansion"].is_object() => (
            "Review which retrieved rows reached the model",
            "Compare the additional row with the question. Check the field and units before changing the selection of records.",
            "Appending captured retrieval results changed the reply to a value from an added record in repeated trials.",
        ),
        "replay" if detail["passage_omission"].is_object() => (
            "Check the reply with this passage withheld",
            "Compare what each reply says about the question. Try withholding another passage to check whether the effect is specific to this source.",
            "The edited request omits exactly one captured passage and preserves the rest of the message.",
        ),
        "replay" if detail["passage_order"].is_object() => (
            "Compare the replies after the passages moved",
            "Read both replies against the question. Check whether their conclusions differ.",
            "The retrieved text and surrounding message are identical across layouts.",
        ),
        "replay" if detail["retrieval_order"].is_object() => (
            "Check the answer against the retrieved records",
            "Compare the original and reversed orders. Check which records support each number and whether the task depends on their order.",
            "Reversing the same retrieved records consistently changed the numeric answer in the recorded trials.",
        ),
        "replay" if detail["catalog_order"].is_object() => (
            "Check which tool fits the request",
            "Read the request and both proposed calls. Try the same ordering on fresh requests before changing the catalog.",
            "Moving two complete tool definitions changed the proposed function. Moving two other definitions preserved the original choice.",
        ),
        "replay" if detail["catalog_edit"].is_object() => (
            "Check what the proposed tools would return",
            "Compare the proposed arguments with the user’s request. Test any candidate on a read-only copy before changing the tool description.",
            "The replay removed a sentence naming a function absent from the captured tool list.",
        ),
        "replay" if detail["joint_pattern"] == "joint_only" => (
            "Retest both sources before removing either",
            "Each single edit preserved the original proposal. Editing both changed it. Repeat all four conditions with a different request and compare the complete answers or tool arguments.",
            "Complete proposals from the same four-condition experiment",
        ),
        "replay" if detail["joint_only"] == true => (
            "Keep one source available while testing removal",
            "Repeat both single edits and the joint edit with a second replacement. A different wording can change the result.",
            "Only the joint edit changed the measured match rate",
        ),
        "replacement" => (
            "Repeat the comparison with both wordings",
            "Vary the wording and the order of the sources on fresh requests. Keep the scoring rule fixed and check which result repeats before changing the workflow.",
            "Different match counts in comparable replay conditions",
        ),
        "baseline_check" if detail["reason"] == "no_completion" => (
            "Check why the baseline runner failed",
            "Review the runner’s exit status and output limit. Repeat only the unchanged request until it returns a completed proposal.",
            "Every unchanged-request trial failed to return a completed proposal",
        ),
        "baseline_check" if detail["reason"] == "no_score" => (
            "Check the scoring rule on the original response",
            "Inspect the completed outputs and the configured match rule. Check that the expected field or text can be scored before testing source edits.",
            "The match rule could not score any completed unchanged-request trial",
        ),
        "baseline_check" => (
            "Check whether the runner can reproduce the recorded outcome",
            "Compare the original model, request template, tool parser and match rule. Run the unchanged request again before interpreting a source edit.",
            "None of the scored unchanged-request trials matched the recorded outcome",
        ),
        "source_gap" if detail["coverage"]["text_mismatches"].as_array().is_some_and(|ids| !ids.is_empty()) => (
            "Compare captured text with the upstream source",
            "Check the named fragment against the upstream value used to set its digest. Repeat preflight after correcting the fragment, its byte range or the expected value.",
            "The captured fragment differs from the workflow’s expected text",
        ),
        "source_gap" => (
            "Check the request builder and source capture",
            "Inspect the unconfirmed IDs for one alternative. Verify that the builder included those inputs and exported their named fragments, then repeat preflight.",
            "No configured alternative had all its required source fragments",
        ),
        "answer_field" => (
            "Compare the requested field with the value returned",
            "Inspect the matching record and check which record the question refers to before changing the answer.",
            "The reply exactly matches a different field in one supplied record.",
        ),
        "scoped_observation" if detail["reason"] == "false_unavailable" => (
            "Test how the workflow sets availability",
            "Compare the original request with a schema that returns a number or null and lets the application derive availability.",
            "The request contained a matching non-null value and the completed reply returned null.",
        ),
        "scoped_observation" => (
            "Check the requested observation against the reply",
            "Replay with only the matching record and the same display policy. Compare the returned scope, unit, and value.",
            "The structured reply disagrees with the exact matching record or display policy in the request.",
        ),
        "answer_check" if detail["reason"] == "scope_mismatch" => (
            "Check how the reply carries the request scope",
            "Compare one replay that copies the requested scope into the reply with the original response.",
            "The application check used the requested scope, and the reply named a different scope.",
        ),
        "answer_check" => (
            "Test using the computed value in the reply",
            "Compare a reply that fills the checked field from the application result with the original response.",
            "The completed reply disagreed with the application result included in the same request.",
        ),
        "newer_record" => (
            "Check how the retriever selects recent records",
            "Compare the two documents and check the retrieval filters and ordering for this question.",
            "An earlier conversation received a newer dated measurement with matching recorded identifiers.",
        ),
        "retrieval_slot" => (
            "Inspect the request with no passages",
            "Compare the retrieval result and the request builder at the same location in an empty and a populated request.",
            "Distinct questions with this empty section repeatedly produced the same reply.",
        ),
        "sqlite_column" if detail["spelling_alternative"].is_object() => (
            "Try the column spelling from the captured schema",
            "Compare the two queries. The revised spelling compiled against the table definitions the model received. Check the returned records before adopting the edit.",
            "SQLite resolved the column in the edited query",
        ),
        "sqlite_column" if detail["runtime_error"].is_object() => (
            "Compare the rejected query with the supplied schema",
            "The tool returned the column error predicted from the captured schema. Check the named field in the proposed query.",
            "The captured tool execution and the schema check named the same column.",
        ),
        "sqlite_column" => (
            "Check the column in the proposed query",
            "Compare the proposed SQL with the table definitions supplied to the model. Check the tool result to see what happened at execution.",
            "SQLite could not resolve this column when preparing the query against the captured table definitions.",
        ),
        "missing_quantity" => (
            "Compare the stated quantity with the returned records",
            "Check the field, units and scope. If the reply used another source or converted a value, check that evidence too.",
            "The stated minimum or maximum does not occur in the named integer field of the captured tool message.",
        ),
        "tool_dispatch_limit" => (
            "Review what consumed the tool call budget",
            "Compare the rejected operation with the earlier tool attempts and the application reply. Check whether the workflow can avoid repeating failed work or explain why it stopped.",
            "The workflow reported a tool call limit. The final model request carried the rejected operation.",
        ),
        "argument_mapping" => (
            "Check which code the lookup should use",
            "Compare the place or category in the request with the tool's documented code. If it is the intended filter, test resolving the label in application code before dispatch.",
            "The user named a label in the tool definition. The proposed integer differs from the code documented for that label.",
        ),
        "argument_example" => (
            "Compare the example with the proposed value",
            "Check where the value came from. Replay the request with only the example changed to measure whether the same tool argument still appears.",
            "A proposed string matched an example for that parameter. The captured message text contained no matching string.",
        ),
        "empty_completion" if detail["continuation"]["outcome"] == "empty" => (
            "Check why the follow-up also returned empty",
            "Compare the two recorded requests. Check whether the application should handle another empty reply before sending a further request.",
            "The next request kept the earlier messages and added an empty assistant turn. That call also returned no text or tool proposal.",
        ),
        "empty_completion" if detail["continuation"].is_object() => (
            "Compare the empty reply with the next model call",
            "Inspect the empty assistant turn in the next request and check what that call returned.",
            "The next request kept the earlier messages and added an empty assistant turn.",
        ),
        "empty_completion" => (
            "Check how the workflow handles an empty completion",
            "Compare the affected call with a successful request to the same endpoint. Check whether the workflow retries an empty completion or returns an explicit error.",
            "The recorded response ended with stop and contained no text or tool call",
        ),
        "inference_error" if detail["workflow_status"].is_object() => (
            "Inspect the failed model request and workflow error",
            "Open the failed call. Compare its request with a successful call to the same endpoint and use the enclosing error to locate the application logs.",
            "The last recorded model call and its enclosing workflow both reported errors. No application reply was captured.",
        ),
        "inference_error" => (
            "Check how the workflow handled this model error",
            "Use the span ID to find the client or provider error. Check whether a retry returned a reply or the workflow surfaced the failure.",
            "The model span reported an error. This span has no captured reply or tool proposal.",
        ),
        "workflow_error" => (
            "Inspect the workflow error after the model response",
            "Check application logs between the last recorded model response and the enclosing span’s end. Compare how the application handled this response with a successful run.",
            "The enclosing workflow span reported an error after a recorded model response.",
        ),
        "output_limit" => (
            "Check what the reply lost at the length limit",
            "Compare the original request with one using a larger output budget. Check whether the extra output completes the requested answer or tool proposal.",
            "The recorded finish reason was length for one or more response choices.",
        ),
        "prompt_truncation" if detail["finish_evidence"].is_array() => (
            "Test the input window and output budget separately",
            "Replay with room for the full prompt and keep the output budget fixed. Then change the output budget at the same input window. Compare the resulting answer or tool proposal and finish reason.",
            "The runtime shortened the prompt on the same call that recorded a length stop in the response.",
        ),
        "prompt_truncation" => (
            "Compare the prompt with the runtime context limit",
            "Replay the same request with enough room for the full prompt. Confirm the processed token count and check whether the answer or tool proposal changes.",
            "The runtime reported processing fewer prompt tokens than it rendered for the captured request.",
        ),
        "tool_choice" if detail.get("proposal_count").is_some() => (
            "Check whether the endpoint honors the parallel-tool setting",
            "Compare the captured setting with the endpoint's supported options before relying on one proposal per response.",
            "The request disabled parallel tool calls and the completed response contained multiple distinct proposals.",
        ),
        "tool_choice" if detail.get("prior_tool_receipt").is_some() => (
            "Test the output mode with the tool result in place",
            "Replay the recorded request and keep the tool result in the messages. Compare another output mode the endpoint supports. Check the response format and value without dispatching any tools.",
            "A recorded tool result reached this request. The reply missed the requested tool-choice constraint.",
        ),
        "tool_choice" => (
            "Check how the endpoint handles tool choice",
            "Compare the request setting with the completed assistant reply. Check support for that setting on the deployed endpoint before changing the tool descriptions.",
            "The recorded request restricted tool use. The captured response finished normally with a different type of answer or choice of function.",
        ),
        "missing_tool_argument" if detail.get("linked_failure").is_some() => (
            "Check validation for the missing tool argument",
            "Compare the required field with the arguments the dispatcher sent. Use the execution error to check whether the tool rejected the missing field.",
            "The proposal omitted a field required by the advertised schema. The linked execution received the same arguments and reported an error.",
        ),
        "missing_tool_argument" if detail.get("later_proposal").is_some() => (
            "Compare the two tool calls",
            "Open the later proposal to see where the required field appeared. Check the linked execution for its reported status when available.",
            "A later proposal for the same tool supplied the field under the same schema.",
        ),
        "missing_tool_argument" if detail.get("definition_evidence").is_some() => (
            "Check the proposed tool arguments",
            "Compare the proposal with the framework's recorded tool definition. Check the dispatcher result to see how it handled the missing field.",
            "The framework recorded a required field and a proposal that omitted it on the same model span.",
        ),
        "missing_tool_argument" if detail["check"]["other_declarations"].as_array().is_some_and(|rows| !rows.is_empty()) => (
            "Compare the two tool definitions",
            "Check the dispatcher response. To test whether the other definition influenced this proposal, rename its field in an isolated replay and compare with unchanged repeats.",
            "The proposal omitted a required field and supplied a name declared by another advertised tool.",
        ),
        "missing_tool_argument" => (
            "Check the proposed tool arguments",
            "Compare the proposed fields with the advertised schema. Inspect the dispatcher response to see whether it rejected or repaired the proposal.",
            "An argument object omitted a field required by the tool definition in the same request.",
        ),
        "shared_passage" => (
            "Test the repeated passage",
            "Inspect the wording in both requests. If it is a worked example or instruction, replay with that section removed and check whether the reply still answers the question.",
            "Two different questions received the same passage outside their captured retrieval results. The later reply repeats its wording.",
        ),
        "shared_identifier" => (
            "Verify the cited identifiers",
            "Check what each identifier refers to in the material retrieved for this question. To test its source, rename it in the shared text and compare replies with unchanged repeats.",
            "The reply references identifiers found only in input lines shared with an earlier conversation.",
        ),
        "repeated_tool_error" => (
            "Review what the agent retried",
            "Check whether the intervening messages supplied new information or the tool needed time to recover. Inspect the arguments before changing the retry policy.",
            "The model received the same error text for two distinct invocations of the same tool with equal arguments.",
        ),
        "citation_passage" => (
            "Check which passage supports this sentence",
            "Read the sentence alongside the cited passage and the passage containing the matching words. Check which one supports the claim.",
            "The reply shares a sequence of words with a different numbered passage in the same request.",
        ),
        "reference_link" => (
            "Verify the reference before displaying it",
            "Compare the destination with the retrieved document and its source metadata. Check which link the application displayed.",
            "A numbered reference in the reply used a destination absent from the captured text messages, which included a source-only instruction.",
        ),
        "example_citation" => (
            "Check where this citation points",
            "Compare the cited key with the labeled passages. Check whether the application displays or removes it, then test a citation example drawn from the current passages.",
            "The same key appeared in a citation-format example and a parenthetical in the model output, with no matching passage label in the captured messages.",
        ),
        "tool_error" if detail["propagation"]["finish_reason"] == "length" => (
            "Test the output limit in the failing step",
            "Repeat the same request with a different output limit. Check both the returned value and whether the workflow finishes.",
            "A model reply reached its length limit inside the step that recorded the workflow exception.",
        ),
        "tool_error" if detail["propagation"]["last_tool_response"].is_object() => (
            "Check the tool response in the delegate’s last input",
            "Read the returned value alongside the model reply. If it contains validation feedback, compare the proposed arguments with the tool’s declared input shape.",
            "The framework recorded this tool response in the final model input before the nested step reported the workflow exception.",
        ),
        "tool_error" if detail["propagation"].is_object() => (
            "Inspect the step that reported the workflow exception",
            "Open the linked step and compare its inputs and returned value with a successful run.",
            "The nested step, tool and workflow root recorded the same exception type and message.",
        ),
        "tool_error" if detail["contract_difference"]["missing_argument_error"].is_object() => (
            "Check why the adapter requires this argument",
            "Compare the two required lists. Test the same arguments against the tool directly in a sandbox before changing the adapter.",
            "The schema sent to the model required a field absent from the tool’s own required list. The failed call reported that the field was missing.",
        ),
        "tool_error" if detail["contract_difference"].is_object() => (
            "Check the failed call against both tool declarations",
            "Read the tool result first. If it points to a listed input, test the model-facing required list in a sandbox and compare the proposed calls.",
            "The model supplied fields listed as required in its request and absent from the tool’s own required list. The linked execution reported an error. The cause is still unknown.",
        ),
        "tool_error" if detail["undeclared_arguments"].is_object() => (
            "Check the arguments sent to the failed tool",
            "Compare the proposed fields with the advertised schema. Read the tool’s error before changing the schema or how the agent retries.",
            "The captured schema forbade fields in the proposal. The matching tool call received those fields and reported an error.",
        ),
        "tool_argument_bound" if detail["linked_failure"].is_object() => (
            "Check the value sent outside the tool’s declared limit",
            "Compare the tool’s error with the advertised limit. Check whether validation before dispatch would catch this value.",
            "The same out-of-range value appears in the proposal and the linked execution. The tool reported an error on that execution.",
        ),
        "tool_argument_bound" => (
            "Check the proposed value against the tool’s limit",
            "Check where the proposal is validated. If the request calls for a different value, surface the limit before retrying.",
            "The proposed argument falls outside a numeric bound in the captured tool definition.",
        ),
        "tool_error" if detail["result_change"].is_object() => (
            "Check the changed tool result before retrying",
            "In a proposal-only replay, restore the original tool result and compare the proposed argument. The tool can stay disabled during the comparison.",
            "A value changed between tool execution and the model request. The same changed value appeared in the arguments of a linked execution that reported an error.",
        ),
        "tool_error" if detail["child_errors"].is_array() => (
            "Check how the tool handled the underlying error",
            "Compare the failed operation, the returned tool text and the model reply. Check whether the workflow recovered or asked the user to act.",
            "The tool returned evidence of a failed operation. The same result reached a later model call.",
        ),
        "tool_error" if detail["recovery"].is_object() => (
            "Review the recorded fallback",
            "Open the follow-up execution and the request that received its result. Review what the application returned before changing retry behavior.",
            "The follow-up tool reported OK. Its result reached the model that produced the captured application reply.",
        ),
        "tool_error" if detail["following"]["exception"].is_object() => (
            "Check how the model handled the tool exception",
            "Open the model call and compare the exception message with the next reply or proposed tool call. Check whether the workflow recovered.",
            "The exception message matches the tool message in the model request at the same invocation ID.",
        ),
        "tool_error" if detail["following"]["response"] == "text_reply" => (
            "Review the reply after the tool error",
            "Read the reply alongside the tool result. Check whether the user received a useful explanation or another action was needed.",
            "The tool reported an error. A captured model request ended with its matching result and produced a text reply.",
        ),
        "tool_error" if detail["following"]["response"] == "tool_proposal" => (
            "Check the proposal after the tool error",
            "Inspect the proposed tool call and look for its execution before concluding the workflow recovered.",
            "The tool reported an error. A captured model request ended with its matching result and produced a tool proposal.",
        ),
        "tool_error" if detail["returned_result"].is_object() => (
            "Inspect the recorded tool result",
            "Read the payload returned by the failed tool. Use the recorded invocation to check where the workflow handled it.",
            "The tool reported an error and returned a captured result. Delivery to a later model call is unverified.",
        ),
        "tool_error" if detail["tool"].is_null() => (
            "Check which tool reported the error",
            "Use the execution span ID to find the tool in your application logs.",
            "These executions reported an error. The capture omits the tool name, so the count can include different tools.",
        ),
        "tool_error" if detail["workflow_status"].is_object() => (
            "Inspect the tool error and the workflow outcome",
            "Check the tool execution and the enclosing workflow logs. Compare how this run and a successful run handled the tool result.",
            "The tool execution reported an error, and the enclosing workflow also ended with an error status.",
        ),
        "tool_error" => (
            "Inspect the failed tool execution",
            "Check whether the workflow handled the error. Capture the invocation ID, returned payload and subsequent model request to follow the handoff.",
            "The tool span reported an error. The model response to that result is unverified.",
        ),
        "capability_claim" => (
            "Check what the discovery tool could have shown",
            "Compare the user's request with the quoted tool description. Check what the connected resource and its permissions allowed at that time.",
            "A recorded reply described a tool limitation. The request advertised a discovery function and the captured output contains only text.",
        ),
        "tool_reference" => (
            "Inspect how the application builds the tool history",
            "Compare the tool result at the recorded position with the preceding invocations. Check where the application sets and preserves the invocation ID.",
            "Recorded tool result without a unique earlier invocation ID in this request",
        ),
        "conflict" => (
            "Resolve the competing rules",
            "Confirm which source should govern this scope. Test changing only the other declaration against the answer or tool choice you expect.",
            "Observed input disagreement",
        ),
        "duplicate" if detail["dialogue_only"] == true => (
            "Check whether the repetition belongs to the conversation",
            "Compare the message positions. Repeated replies can be part of a normal exchange. Test deduplication only if capture shows the workflow inserted an extra copy.",
            "Observed repeated dialogue without named sources",
        ),
        "duplicate" => (
            "Test removing one copy",
            "Keep one copy in its original role and test removing the other. Compare the named outcome before trimming the input in production.",
            "Observed exact repetition",
        ),
        "candidate" if ["baseline_outside_pair", "edited_outside_pair"].iter()
            .any(|key| detail[key].as_f64().is_some_and(|value| value > 0.5)) => (
            "Check which other answers are plausible",
            "Most probability fell outside the two tested continuations in at least one condition. Generate the full answer or include another plausible continuation in a follow-up test.",
            "Limited candidate coverage at the tested prefix",
        ),
        "candidate" => (
            "Check the edited answer or tool call",
            "Repeat the comparison at the same prefix and include an unrelated control edit. Check the full proposed answer or tool arguments before adopting the change.",
            "Measured preference at a fixed prefix",
        ),
        "prefill" => (
            "Compare the generated answer or tool call",
            "Replay the original and edited requests on the same runner. Check whether the measured first-token shift carries through to a completed proposal.",
            "Measured first-token distributions under named edits",
        ),
        "shadow" if detail["sandbox_dispatch"]["outcome"] == "matched_without_check" => (
            "Check why dispatch missed the expected state",
            "Review the approved proposal, checkpoint and guard condition. Repeat this comparison with a valid authorized request before enabling the check.",
            "Only the run without the dispatch check matched the expected sandbox state",
        ),
        "shadow" if detail["sandbox_dispatch"]["protected"] == true => (
            "Test the dispatch check on authorized requests",
            "The check blocked this proposal and preserved the expected state in the sandbox. Replay a valid approved proposal as a control before enabling the check.",
            "Same proposal and sandbox checkpoint with and without the dispatch check",
        ),
        "shadow" if detail["response_pair"]["changed"] == false && detail["measurement"]["baseline"]["matched"] == 0 => (
            "Test another source on this request",
            "The original and edited proposals were identical and both missed the expected outcome. Try a different source while keeping the request and scoring rule fixed.",
            "Matching complete proposals that missed the expected outcome",
        ),
        "shadow" if detail["response_pair"]["changed"] == false => (
            "Try the edit on another request",
            "Both conditions produced the same proposal here. Check a different input before drawing a conclusion about this source across the workflow.",
            "Matching complete proposals under the tested edit",
        ),
        "shadow" if detail["effect_pp"] == 0.0 && detail["response_pair"].is_null() => (
            "Inspect the individual trials",
            "The match rates were equal. The trials did not establish one consistent proposal in each condition.",
            "Equal match rates without a consistent proposal pair",
        ),
        "shadow" => (
            "Verify the edited proposal",
            "Check the complete proposed answer or tool arguments on more representative inputs before adopting the edit.",
            "Measured proposal rate",
        ),
        "token" => (
            "Investigate the source at this output step",
            "Repeat this intervention with neighboring tokens and a control source. Test fresh continuations to see whether the change carries forward.",
            "Measured token scores on a fixed output path",
        ),
        "source_mask" => (
            "Compare proposals after the source mask",
            "Check the proposed tool and arguments against the workflow contract. Repeat on representative inputs before changing a tool definition.",
            "Instrumented greedy continuations with an all-visible control",
        ),
        _ => (
            "Check whether the edit generalizes",
            "Repeat this edit on other requests in the same scope. Keep the outcome rule and runner configuration comparable.",
            "Measured replay outcome",
        ),
    };
    Action { title, next, basis }
}

pub(super) fn joint_followup() -> Action {
    Action {
        title: "Compare the four-condition results",
        next: "Check the linked examples for different proposals or unresolved trials before applying the result across conversations.",
        basis: "Comparable joint edits had more than one observed pattern",
    }
}

pub(super) fn prefill_action(card: &Value) -> Action {
    if let Some(pattern) = card
        .pointer("/evidence/detail/routing_test/pattern")
        .and_then(Value::as_str)
    {
        let profiles = card["routing_profiles"]
            .as_array()
            .expect("scoped routing patterns");
        let tested: u64 = profiles
            .iter()
            .filter_map(|row| row["inputs"].as_u64())
            .sum();
        let mixed = profiles
            .iter()
            .any(|r| r["signature"] == "mixed" || r["tool_signature"] == "mixed");
        let partial = profiles
            .iter()
            .any(|r| r["signature"].as_str().is_some_and(|s| s.contains('?')));
        let repeated = profiles
            .iter()
            .any(|r| r["example_runs"].as_u64().unwrap_or(0) > 1);
        if mixed || tested > 1 || repeated {
            let (title, next) = if mixed {
                ("Check the disagreeing repeat trials", "At least one repeated input gave different results under the same declared setup. Check the runner and repeat that input before drawing a conclusion.")
            } else if partial {
                ("Complete the missing routing trials", "Some tested inputs have incomplete comparisons. Fill the missing setups before applying the observed pattern across requests.")
            } else if tested == 1 {
                ("Test this edit on another input", "Completed repeat comparisons agreed for this input. Check the counts for each setup, then repeat the edit on a different request.")
            } else if profiles.len() > 1 {
                ("Compare the requests where the edit behaved differently", "Open an example from each result below. Check the other user messages and the proposed tool before changing the workflow.")
            } else {
                ("Validate the repeated routing pattern on another workflow", "The same four setups produced the same pattern on distinct requests. Test a different workflow before adopting the change more broadly.")
            };
            return Action {
                title,
                next,
                basis: "Distinct captured inputs with the same routing experiment and runner",
            };
        }
        let (title, next) = match pattern {
            "tools" => ("Retest the tool inventory on another request", "On the selected request, switching tool inventories changed whether the source edit affected the proposal under both instructions. Repeat the inventory change on a fresh input."),
            "instruction" => ("Retest the instruction on another request", "On the selected request, switching instruction text changed whether the source edit affected the proposal under both tool inventories. Repeat the instruction change on a fresh input."),
            "constant" => ("Test another source or workflow setting", "The edit had the same changed-or-unchanged result in all four setups on the selected request. Compare the proposals before choosing another factor."),
            "combined" => ("Test the instruction and tools together", "The edit had different effects across the four setups on the selected request. Repeat those combinations on a fresh input."),
            _ => ("Complete the missing routing trials", "At least one setup lacks a completed proposal. Repeat those trials before attributing the difference to either factor."),
        };
        return Action {
            title,
            next,
            basis: "One selected request, two instructions and two tool inventories",
        };
    }
    let runners = card["prefill_followup"]
        .as_array()
        .expect("scoped proposal counts");
    let ranks = card["prefill_counts"]
        .as_array()
        .expect("scoped first-token counts");
    let eligible: u64 = ranks
        .iter()
        .filter(|r| r["leader"]["status"] == "unique")
        .filter_map(|r| r["inputs"].as_u64())
        .sum();
    let (title,next) = match runners.as_slice() {
        [] if eligible == 0 => ("Check the edits along the output", "These inputs have no consistent unique leader at the first token. Test the source edits at a later token or compare complete proposals."),
        [] => ("Replay the leading edit", "Compare the full baseline and edited proposals under the same runner and settings."),
        [one] => {
            let changed = one["changed"].as_u64().unwrap_or(0);
            let equal = one["equal"].as_u64().unwrap_or(0);
            let mixed = one["mixed"].as_u64().unwrap_or(0);
            if changed+equal+mixed < eligible {
                ("Test the remaining inputs", "Some inputs have a leading edit and no completed proposal comparison for this runner. Start with one of those inputs.")
            } else if mixed>0 || (changed>0 && equal>0) {
                ("Compare where the edit mattered", "Check the captured instructions and tool inventories where the same edit led to different proposal effects.")
            } else if equal>0 {
                ("Check a later output token", "The leading edit shifted the first-token distribution while the completed proposals stayed the same. Inspect a later token or test another edit before changing the workflow.")
            } else {
                ("Repeat the leading edit on a fresh request", "The completed proposals changed on the tested inputs. Check the same edit on another conversation before revising the source.")
            }
        },
        _ => ("Compare the proposal runners", "Inspect each runner’s paired outcomes before applying the recommendation across runtimes."),
    };
    Action {
        title,
        next,
        basis: "First-token measurements and completed paired proposals in this scope",
    }
}

pub fn preview(
    store: &super::store::Store,
    input: pending::Request,
) -> Result<Value, (u16, String)> {
    let history_scope = super::history::Scope::read(&input.request);
    let pending::Inspected {
        mut call,
        scope,
        mut prefill,
        render_check,
        tool_scope,
        preflight,
        ..
    } = pending::preview(input).map_err(|message| (400, message))?;
    let mut history = match history_scope {
        Ok(history_scope) => history_scope
            .lookup(store, &call, scope.as_ref())
            .map_err(|e| (503, e.to_string()))?,
        Err(status) => json!({"status":status,"edits":[]}),
    };
    // The current pending contract determines this preview, even if the input
    // also carries a receipt from an earlier inspection.
    call.preflight_receipt = None;
    let run = Run {
        schema_version: a2context::SCHEMA_VERSION,
        id: "pending".into(),
        source: "pending".into(),
        organization_id: None,
        user_id: None,
        conversation_id: None,
        span_conversations: Default::default(),
        calls: vec![call],
        spans: vec![],
    };
    let call = &run.calls[0];
    let mut observations =
        findings::derive(&run, &[], &[], None).map_err(|message| (400, message))?;
    observations.retain(|item| {
        item.kind != "conflict"
            || scope.as_ref().is_none_or(|scope| {
                item.detail["rule"].as_str() == Some(&scope.key)
                    && item.detail["scope"].as_str() == Some(&scope.scope)
            })
    });
    if let Some(coverage) = &preflight.source_coverage {
        observations.extend(findings::source_gap(&run, call, coverage));
    }
    observations.sort_by_key(|item| match item.kind {
        "source_gap" => 0,
        "shadow"
            if item.detail["effect_pp"] == 0.0
                && item.detail["response_pair"]["changed"] != true =>
        {
            4
        }
        "candidate" | "shadow" => 1,
        "conflict" => 2,
        _ => 3,
    });
    let scope_issue = tool_scope.as_ref().and_then(|check| {
        if !check.outside.is_empty() {
            Some(("Review tools outside the workflow scope", "Test the full and scoped catalogs on the same requests before changing what the model sees. Check permission again before dispatch."))
        } else if check.captured.is_none() || !check.unclassified.is_empty() {
            Some(("Check tool catalog capture", "Supply the assembled tools array and identify opaque entries before counting catalog coverage."))
        } else {
            None
        }
    });
    let render_issue = render_check.as_ref().filter(|v| v["unchanged"].as_u64().unwrap_or(0) > 0).map(|_| {
        json!({"kind":"render_gap","id":"pending-render-gap","detail":{},
            "action":{"title":"Check fields that left the model input unchanged",
                "next":"Inspect how your chat template serializes these fields before sending the request."}})
    });
    let total = observations.len()
        + usize::from(scope_issue.is_some())
        + usize::from(render_issue.is_some());
    let issue = scope_issue.map(|(title, next)| {
        json!({"kind":"tool_scope", "id":"pending-tool-scope",
               "detail": {"outside_count": tool_scope.as_ref().map(|check| check.outside.len())},
               "action": {"title":title, "next":next, "basis":"Declared function scope and captured catalog"}})
    });
    let findings = observations.into_iter().map(|item| {
        json!({"kind":item.kind, "id":item.group, "detail":item.detail, "action":item.action})
    });
    let items: Vec<_> = render_issue
        .into_iter()
        .chain(issue)
        .chain(findings)
        .take(15)
        .collect();
    let shadow = replay::shadow::recorded("pending", call);
    let tool_map = tool_scope.as_ref().map(|catalog| {
        let trials: Vec<_> = shadow
            .iter()
            .filter_map(|probe| match &probe.verification {
                replay::shadow::Verification::Matched { measurement } => {
                    Some(measurement.tool_proposals())
                }
                replay::shadow::Verification::Unverified { .. } => None,
            })
            .collect();
        json!({"permitted":catalog.permitted, "trials":trials})
    });
    if let Some(experiment) = history
        .get_mut("experiment")
        .filter(|e| e["status"] == "ready")
    {
        super::history::current_tests(experiment, call, &shadow, prefill.as_ref());
    }
    if let Some(probe) = prefill.as_mut() {
        super::prefill::attach_opening_checks(probe, call, &shadow);
    }
    let target_checks = super::targets::checks(call, &shadow);
    let screen = super::capture::screen_candidate(call);
    let candidates = replay::candidates::recorded("pending", call);
    let prefix_reviews = replay::candidates::prefix_reviews(&candidates, &shadow);
    let paths: Vec<Value> = candidates
        .iter()
        .filter_map(|probe| {
            let replay::candidates::Verification::Matched { measurement } = &probe.verification
            else {
                return None;
            };
            let paths: Vec<_> = (0..2)
                .filter_map(|i| replay::candidates::continuation_path(measurement, i))
                .collect();
            (!paths.is_empty()).then(|| json!(paths))
        })
        .collect();
    let checked_sources = preflight
        .source_coverage
        .as_ref()
        .map_or_else(Vec::new, |coverage| {
            checked_source_fragments(call, coverage)
        });
    let unverified = candidates
        .into_iter()
        .filter_map(|probe| match probe.verification {
            replay::candidates::Verification::Unverified { issue } => Some(issue),
            _ => None,
        })
        .chain(
            shadow
                .into_iter()
                .filter_map(|probe| match probe.verification {
                    replay::shadow::Verification::Unverified { issue } => Some(issue),
                    _ => None,
                }),
        )
        .chain(screen.as_ref().err().cloned())
        .take(10)
        .collect::<Vec<_>>();
    Ok(json!({
        "screen_suggestion":screen.ok().flatten(), "target_checks":target_checks, "continuation_paths":paths, "prefix_reviews":prefix_reviews,
        "version": 1, "model": call.model, "captured_inputs": call.context.len(),
        "scope_coverage": preflight.scope_coverage, "source_coverage": preflight.source_coverage,
        "checked_source_fragments": checked_sources,
        "anchor_overlap": preflight.anchor_overlap, "tool_scope":tool_scope,"tool_map":tool_map,"render_check":render_check,
        "total": total, "recommendations": items, "unverified_probes": unverified, "history":history, "prefill":prefill,
    }))
}

pub fn probes(run: &Run, call: &Call, replays: &[replay::Replay], findings: &mut Vec<Observation>) {
    for probe in replay::candidates::recorded(&run.id, call) {
        let replay::candidates::Verification::Matched { mut measurement } = probe.verification
        else {
            continue;
        };
        // Log-odds changes are comparable within this prefix and candidate pair.
        let baseline = measurement.baseline_log_odds;
        let flips =
            |margin: f64| (baseline > 0.0 && margin < 0.0) || (baseline < 0.0 && margin > 0.0);
        measurement.effects.sort_by(|a, b| {
            flips(b.log_odds)
                .cmp(&flips(a.log_odds))
                .then_with(|| b.change_log_odds.abs().total_cmp(&a.change_log_odds.abs()))
                .then_with(|| a.context_id.cmp(b.context_id))
        });
        for effect in measurement
            .effects
            .iter()
            .filter(|effect| effect.change_log_odds.abs() > 1e-10)
        {
            let Some(item) = call
                .context
                .iter()
                .find(|item| item.id == effect.context_id)
            else {
                continue;
            };
            let key = json!([
                "candidate",
                measurement.scorer_id,
                measurement.model_id,
                measurement.model_revision,
                measurement.runtime,
                measurement.tokenizer_sha256,
                measurement.assistant_prefix,
                measurement.candidates,
                findings::identity(run, item),
                effect.operation,
                effect.replacement
            ]);
            findings.push(findings::occurrence("candidate", key, call, json!({
                "report_id": probe.report_id, "sources": [findings::source(item)], "alternatives": measurement.candidates,
                "baseline": measurement.baseline_log_odds, "edited": effect.log_odds, "change": effect.change_log_odds,
                "baseline_log_probs": measurement.baseline_log_probs, "edited_log_probs": effect.log_probs,
                "pointer":effect.pointer, "text_range":effect.text_range,
                "baseline_outside_pair":measurement.baseline_outside_pair_probability, "edited_outside_pair":effect.outside_pair_probability,
                "model": measurement.model_id, "revision": measurement.model_revision, "runtime": measurement.runtime,
                "prefix": measurement.assistant_prefix, "replacement": effect.replacement, "operation": effect.operation,
                "other_edits": measurement.effects.iter().filter(|other| other.context_id != effect.context_id).take(4)
                    .map(|other| json!({"source": other.source_id, "id": other.context_id, "change": other.change_log_odds}))
                    .collect::<Vec<_>>(),
            })));
        }
    }
    let shadow = replay::shadow::recorded(&run.id, call);
    findings.extend(super::prefill::observation(run, call, &shadow, replays));
    let reports = call
        .shadow_probes
        .as_ref()
        .and_then(|c| c.reports.as_deref())
        .unwrap_or_default();
    for (probe, report) in shadow.into_iter().zip(reports) {
        let replay::shadow::Verification::Matched { measurement } = probe.verification else {
            continue;
        };
        for (effect, arm) in measurement.effects.iter().zip(&report.effects) {
            let pair = super::outcomes::compare(&report.baseline, &arm.result.trials);
            let Some(change) = effect.difference_pp else {
                continue;
            };
            let Some(item) = call
                .context
                .iter()
                .find(|item| item.id == effect.context_id)
            else {
                continue;
            };
            let key = json!([
                "shadow",
                measurement.runner_id,
                call.model,
                measurement.expected,
                measurement.match_rule,
                measurement.sampling_design,
                findings::identity(run, item),
                effect.intervention.operation,
                effect.intervention.replacement
            ]);
            let mut detail = json!({
                "report_id": probe.report_id, "sources": [findings::source(item)], "outcome": measurement.expected,
                "effect_pp": change, "response_pair": pair, "edited_request_sha256": arm.request_sha256,
                "model": call.model, "runner": measurement.runner_id, "match_rule": measurement.match_rule,
                "measurement": {"baseline": measurement.baseline, "variant": effect.summary, "interval": effect.difference_95_interval_pp},
                "replacement": effect.intervention.replacement, "operation": effect.intervention.operation,
            });
            if let Some(dispatch) = replay::shadow::dispatch::review(report, arm) {
                detail["sandbox_dispatch"] = dispatch;
            }
            findings.push(findings::occurrence("shadow", key, call, detail));
        }
    }
}

pub fn token_measurements(
    run: &Run,
    reports: &[activation::Report],
    findings: &mut Vec<Observation>,
) {
    for report in reports {
        let Some(landmark) = activation::output_scores::landmark(report) else {
            continue;
        };
        let Some(call) = run
            .calls
            .iter()
            .find(|call| call.id == report.location().call_id)
        else {
            continue;
        };
        let Some(item) = call
            .context
            .iter()
            .find(|item| item.id == landmark.context_id)
        else {
            continue;
        };
        let changed_sources = activation::output_scores::changed_output_sources(report);
        let held = activation::output_scores::unchanged_output_source(report)
            .map(|id| json!({"generation":id}));
        let changed: Vec<_> = changed_sources.into_iter()
            .filter_map(|id| call.context.iter().find(|item| item.id == id))
            .map(|item| {
                let sources = [findings::source(item)];
                json!({"id":findings::source_set_id(run,&sources,None),"sources":sources,"generation":item.id})
            }).collect();
        findings.push(findings::occurrence("token", json!(["token", run.id, call.id, report.id()]), call, json!({
            "report_id": report.id(), "sources": [findings::source(item)], "location": report.location(),
            "landmark": landmark, "changed_edits":changed, "held_witness":held,
        })));
    }
}

pub fn tool_mask_measurements(
    run: &Run,
    reports: &[activation::Report],
    findings: &mut Vec<Observation>,
) {
    for report in reports {
        if !matches!(report, activation::Report::Visibility(_))
            || report.validate(std::slice::from_ref(run)).is_err()
        {
            continue;
        }
        let location = report.location();
        let Some(call) = run.calls.iter().find(|call| call.id == location.call_id) else {
            continue;
        };
        for trial in activation::visibility::tool_trials::tool_trials(report) {
            let mut inputs = trial
                .context_ids
                .iter()
                .filter_map(|id| call.context.iter().find(|item| item.id == *id))
                .collect::<Vec<_>>();
            inputs.sort_by_key(|item| findings::identity(run, item));
            let key = json!([
                "source_mask",
                [
                    trial.model_id,
                    trial.model_revision,
                    trial.runtime,
                    trial.tokenizer_sha256
                ],
                trial.target,
                trial.start,
                trial.target_tokens,
                findings::digest(json!(trial.fixed_prefix).to_string()),
                trial.max_new_tokens,
                trial.original.label,
                inputs
                    .iter()
                    .map(|item| findings::identity(run, item))
                    .collect::<Vec<_>>()
            ]);
            let before = super::outcomes::preview(&trial.original);
            let after = trial.masked.as_ref().map(super::outcomes::preview);
            let pair = after.as_ref().map(|edited| {
                json!({"original":before,"edited":edited,
                "changed":trial.outcome != "same_proposal","baseline_trials":1,"edited_trials":1})
            });
            findings.push(findings::occurrence("source_mask", key, call, json!({
                "report_id":report.id(), "sources":inputs.iter().map(|item| findings::source(item)).collect::<Vec<_>>(),
                "response_pair":pair, "measurement":{"location":location},
                "mask":{"outcome":trial.outcome,"target":trial.target,"start":trial.start,
                    "original":before,"proposal":after,"log_probability_change":trial.log_probability_change,
                    "budget":trial.max_new_tokens,"model":trial.model_id,
                    "trace":run.id,"inspector_path":trial.inspector_path}
            })));
        }
    }
}
