# Dashboard interview

Select a workflow, ask about a conflict or tool call, and follow the supporting source. The built-in interview can read synthetic demo records without a model connection.

## Connect a model

**Workspace evidence** uses the local sidecar to retrieve findings and recorded excerpts. To interpret the retrieved evidence in plain language, run the optional Python gateway on the same host as the sidecar. It accepts a model server’s Chat Completions endpoint. This example assumes a model already served on loopback. Substitute the sidecar origin printed by the demo and a model ID your server accepts.

```sh
python3 examples/chat-partner/serve.py \
  --sidecar http://127.0.0.1:8040 \
  --endpoint http://127.0.0.1:11434/v1/chat/completions \
  --model YOUR_MODEL_ID
```

Open the gateway address and ask **Was the shopper’s identity confirmed?** in the exchange demo. The partner can select the verification tool by name and show its recorded result. The first configured model is selected automatically. Repeat `--model` to offer several models at one endpoint. For a hosted endpoint, use HTTPS and supply its bearer credential through `A2CONTEXT_CHAT_KEY` in the gateway process environment. The browser never receives the key. Send telemetry and experiment uploads directly to the Rust sidecar.

For an open-ended question, the sidecar searches recorded activity in scope. The partner can choose to read those matches, search different terms or inspect a finding. It sees up to four matching workflow and conversation names during this choice. If it reads activity, a second model request selects lines from the captured calls. The interview shows them verbatim and can open the call that supplied each line. Explicit searches and the token diagram also work with workspace evidence alone. In this interactive mode, the model runs when you ask a question.

The planner receives at most 15 distinct finding descriptions and 16 tool names sampled from the latest 64 scoped calls. For a multi-part question it can also choose from up to 12 combinations of evidence from individual experiments. The browser resolves the selected ID and renders the stored values. Finding interpretation can include recent turns, source names, declared values, state fields, and proposal previews. Activity questions can send excerpts of captured messages and tool results. Choose a provider approved for those data. The gateway allows two concurrent requests and caps each response at 450 tokens. The read selector requests up to 80.

When the retrieved calls leave a question open, the interview says so. Type **Show the retrieved excerpts** to see what it checked. For example, a verification tool can establish that a customer passed the check. Those calls alone cannot establish how the check affected the model’s answer.

## Run the ambient analyst

The analyst watches for changes to captured workflows while the dashboard is closed. The workspace puts model-suggested investigations first and also shows findings recorded by the Rust receiver. A card shows the observation, supporting excerpts with their locations, and one suggested check. Open the workflow and select the card’s question to investigate that captured run on the same page.

An investigation can cite the JSON Pointer and UTF-8 byte range of a user message in the provider request. For SDKs that send messages as arrays of text parts, the receiver can link the matching text part by message and part index. When the receiver can locate a captured search query in that request, the card labels it as a search query. An application can separately declare the original task when it combines the question with other content.

Start the sidecar with content capture on a stream approved for this model. With a local Ollama model installed and running, start the companion in a second process.

```sh
python3 -m pip install ./integrations/ambient
a2context-ambient --sidecar http://127.0.0.1:8040 --model qwen2.5:7b
```

Build and check the optional container with `make verify-ambient-image`. [Deploy the companion image](../DEPLOYMENT.md#run-the-optional-companion-image)

Open the dashboard on the address printed by the companion (port 8041 by default). Send OTLP to the Rust sidecar on port 8040. The analyst polls every 30 seconds when idle and works through queued traces when evidence arrives. One model call screens bounded excerpts from up to four captured calls. A proposed check needs an observed outcome, a distinct input or received result, and a concrete signal to look for. A second call checks the proposal against the same excerpts, including evidence that might rule it out. The card remains a hypothesis for an engineer to test. Idle scans make zero model calls.

New OTLP evidence advances each trace's revision even when spans arrive in the same second. Identical export retries keep the stored revision. Pending updates for one trace coalesce to the latest revision discovered by the analyst. The reader resumes from its SQLite checkpoint after a restart. If all 512 slots are occupied, newer work stays in the receiver until slots free up or its retention window expires. If the analyst crashes with a claimed trace, another process can reclaim it after six minutes. A failed analysis is retried twice before it is recorded as an error. Late evidence creates a new revision and can change an incomplete assessment.

If a captured span refers to a parent the receiver has yet to see, the analyst waits for more evidence before calling the model. A later revision can become eligible on the next poll. If the parent stays missing, the analyst reviews the available evidence after 60 seconds without a new revision, plus the next idle poll. Captured evidence and receiver findings remain available during that wait.

The background screen sees up to three recent tool proposals and their captured execution, input receipt, and next model output when those stages can be linked by invocation ID and span order. The logged result and its verified copy count as one observation. This includes equal JSON arrays or objects when an SDK represents one copy as a string. A `tool_call_response` part remains tool evidence when its message uses the user role. For supported chat requests, the sidecar can locate a tool result rendered as plain text and show its exact byte range. Follow-up questions use the same captured evidence. The engineer controls any experiment or application change.

For a structured OpenAI SDK response recorded in OpenInference `output.value`, the screen uses the last captured assistant text part and its field path. The full response stays in the trace. A tool-only response contributes its recorded proposal.

For background investigations, the analyst can cite the exact provider-request location of a verified result even when the exporter omits separate input message events. That location establishes what the application sent. When a runtime receipt reports truncation, the evidence view indicates that the retained text is unknown. [Runtime prompt receipts](sidecar.md#detect-prompt-truncation-at-the-serving-runtime)

The analyst can also check an explicit percentage calculation in a delivered reply. Both operands must appear together in one unambiguous row of a CSV tool result verified in the final request. The card links the printed calculation and the received result. The check uses exact arithmetic and makes zero model calls.

A recommendation about an answer asks the verifier to identify a captured user, system, or developer requirement that applies to the observed reply. If it confirms one, the card shows the cited excerpt under **Supporting evidence**. The analyst accounts for stated conditions when deciding whether a field was due. Receiver-verified request-contract checks use the contract and response they already captured.

Retrieval applications sometimes append the question after several source passages in the same user message. When the receiver can locate the captured search query near the end of that message, the analyst can see that portion with its original byte range. The search query also keeps its separate evidence role.

For a long system or developer message with an exact location in the captured request, the analyst keeps the beginning and can add a passage that shares terms with the task. It can also include a sentence naming a tool proposed on that same call, including sentences wrapped across lines. Leading text, task terms, and tool names select evidence to review. The card preserves the request field and UTF-8 range. The model's use of the instruction requires separate evidence.

When that excerpt sets a boundary, the analyst can check whether the delivered reply credits a source the instruction says is unavailable. It requires the full reply to match an output or tool proposal from the same provider call. The recommendation shows the instruction and reply together. Treat the model's judgment as a lead and look for the source's receipt.

If the receiver verifies that a linked tool execution used different arguments, the background screen can cite both argument objects. An intentional transformation can preserve the requested scope. The screen looks for a concrete consequence or scope change before proposing a check. [Tool argument capture](sidecar.md#compare-proposed-and-executed-tool-arguments)

For calls in the same captured model output, the analyst groups their exact proposal positions. Independent calls can share one output. The analyst reads the task, arguments and results before suggesting a change to execution order.

For a captured function schema that explicitly forbids extra properties, the analyst can also cite undeclared top-level arguments and a later proposal that dropped them under the same schema. This checks the proposal against the actual request. The later tool result and workflow outcome still need their own evidence.

When the receiver verifies a tool-choice mismatch on the last captured call, an analyst recommendation needs to cite both the captured tool-choice setting and the output. The recommendation can propose comparing the endpoint's response to the same evidence without executing any tool proposals.

If a recorded tool result matches a message in that provider request, the receiver can suggest testing the output mode with the tool result in place. The card shows the tool execution and the result's location in the request. A replay of this call measures what happens after the result arrives. Check the full workflow separately to see whether it still obtains the result in the first place.

When a follow-up opens retrieval evidence, **Retrieved passage excerpts** can show the text returned by search and the text in the provider request. The displayed UTF-8 byte range identifies the specific excerpt within that request. The interview shows up to two changed passages when both versions are at most 450 characters. These comparisons use a shared document ID and a verified request location. A change can be intentional. [Capture and verification](sidecar.md#which-retrieved-passages-reached-a-model-call)

Use `--endpoint` to select a Chat Completions endpoint with JSON Schema support. The selected excerpts go to that endpoint. `--scan-seconds`, `--daily-calls` and `--ambient-state` control scan frequency, the persistent daily call limit and the local SQLite state. The default limit is 96 model calls per UTC day for the configured deployment. Budget-blocked jobs stay pending until the next UTC day. The ambient API reports pending, insufficient-capture, completed and failed assessments as distinct states. A model-written explanation can be wrong even when its citations resolve. The workspace shows the most recent investigation per workflow. Open a workflow to review up to five distinct recent investigations and ask about the captured trace from each card. When a verified check identifies the same issue in multiple traces, the card shows the affected trace count. Open it to page through the retained occurrences and inspect each one's evidence. Narrower user or metadata filters use recorded evidence views.

When the analyst proposes a finding it cannot verify, the API counts it as `unverified_recommendation`. The workspace reports these withheld suggestions alongside failed reviews and missing evidence. In a diagnosis card, open **Supporting evidence** and follow an excerpt’s coordinates to get a link to that excerpt. The link opens the workflow and focuses the excerpt while that review is retained.

A tool proposal records the name and arguments the model requested. If the capture ends there, the general analyst waits for an execution or reply before assessing the outcome. Verified request and schema disagreements can still be investigated from the proposal.

For captured retrieval evidence, the analyst reads up to five passages with up to 700 characters each. If a card cites a passage that resolves to a unique range in the provider request, it shows that range and the originating retrieval span. A truncated excerpt shows an ellipsis.

Read `GET /api/sidecar/ambient` on the companion to measure overhead. `model_usage_today` reports provider token counts per configured model for the UTC day. `unreported_calls` counts reserved attempts without usage data. Apply your provider's rates to the reported tokens and use the application's inference count over the same period to estimate cost per 1,000 application calls. Each displayed brief reports `analysis_lag_ms`, measured from the analyst accepting that trace revision to finishing its assessment. Time in the application's exporter and the Rust receiver is outside this interval. Read the receiver's `/api/sidecar/health` for ingest lag and dropped batches.

On a workflow page, ask **Show the tool reference score** to see its measured pass rate and assessment coverage. You can inspect the recorded tool-result reference behind an affected example on the same page. This request uses receiver counts and makes zero model calls.

### Verify a tool identifier against a reference

If your workflow resolves names to identifiers, the optional reference check can compare an identifier in a captured tool call with an authorized catalog. The analyst checks whether the linked result reached the final request and whether the reply repeats a value from that result. It selects an exact phrase from the user's captured text. The sidecar verifies that the configured lookup was advertised in the original provider request.

Start the companion with `--entity-reference CONFIG.json`. The named endpoint should serve an existing read-only reference and use the authorization and data version for the specified trace.

```json
{
  "workflow": "inventory-assistant",
  "lookup_tool": "find_product_by_name",
  "endpoint": "http://127.0.0.1:8071/reference",
  "version": "inventory-2026-11-19"
}
```

The companion sends one POST for an eligible selection. Its JSON keys are `workflow`, `trace`, `proposal` (the proposal span ID), `tool`, `argument` (a JSON Pointer into the proposed arguments), `observed`, `entity`, `lookup` and `version`. The adapter should check the workflow, allowed lookup, target tool and argument, and use the original authorization scope. Respond with these fields:

| Field | Value |
| --- | --- |
| `request` | The request object echoed exactly |
| `version` | The version actually queried |
| `status` | `matched` for one authoritative match. Return `unavailable` when you cannot confirm one. |
| `identifier` | The reference identifier, as a string or integer of the same type as `observed` |
| `canonical_observed` | The observed identifier interpreted as the application interprets it, such as lowercase for a case-insensitive code |
| `source` | The stable identifier of the reference record |

The model does not call the workflow's tools. The adapter has a three-second time limit, and the model selection uses the existing daily budget. An agreed identifier, missing match or unavailable evidence produces no reference alert. Other background checks still run. A card links the inspected argument, recorded reply and independent reference. It suggests a replay to test the effect of an edit.

### Check an abstention against an alternate search

An experimental probe can ask a read-only local search adapter for more results after an application returns its exact abstention marker. It uses one model call within the analyst's daily call budget. It checks a queued trace with one captured search and one text reply. It needs the search question, up to five complete original passages, and exact positions for them in the captured request. Other traces use the normal analyst.

Pass `--retrieval-probe CONFIG.json` when starting the ambient service. The config names one workflow, its recorded abstention text, and the adapter's loopback HTTP endpoint.

```json
{
  "workflow": "document-qa",
  "abstention": "ABSTAIN",
  "endpoint": "http://127.0.0.1:8070/search"
}
```

The adapter receives a POST with `workflow`, `trace`, `retrieval_call`, `query` and `limit`. Use the trace and retrieval call to look up the exact authorization scope and filters that applied to the original request. Return `{"passages":[{"id":"document/section","text":"..."}]}` in native rank order, with at most twelve complete passages. Keep the same IDs used in the original retrieval spans. The probe checks at most seven previously unseen passages and keeps each passage's rank from the alternate search. It skips original IDs, duplicate text and passages over 1,800 characters. A search that returns only original passages makes no model call. The endpoint receives the captured search question and never needs full inference prompts.

The card gives the quote, its passage ID and byte position, and the original reply. The host checks that the model copied the quote and answer span verbatim. Relevance still needs review. If the quote comes from an alternate result, replay the original request with that passage and verify the cited answer before changing search settings.

### Compare an incomplete reply with an approved record source

Enable `--source-gap CONFIG.json` to let the analyst check records named in the original task. The config names one workflow, the version of its approved source, and a loopback HTTP endpoint.

```json
{
  "workflow": "catalog-assistant",
  "version": "2026-11",
  "endpoint": "http://127.0.0.1:8070/records"
}
```

The adapter receives a POST with `workflow`, `trace`, `task`, `version` and `limit`. Resolve the trace to the original authorization scope before returning records. Return the original request under `request`, the version actually read under `version`, and up to five `records`. Each record contains a stable string `id`, the literal `name` or identifier found in the task, and `text` containing the source record as a JSON object. Use an empty list when the scope cannot be confirmed.

The sidecar requires a completed application span with the original task and delivered reply, plus exact request bodies for all captured inference spans. The companion checks up to 16 requests totaling 512 KiB locally. It shares the task and scoped identifiers with the adapter. If it finds a named candidate whose exact record is absent, one model call suggests a field. A second call independently picks which field the task needs, checks whether the reply answered it, and selects a numbered excerpt from the reply. The companion requires the field choices to agree and the excerpt to name the record. Both calls count toward the daily analyst budget. The model endpoint receives the task, reply, and candidate fields.

The resulting card shows the approved record, the request receipts checked, and a verbatim excerpt from the delivered reply. A missing record is evidence for a follow-up. The same fact may have reached the model in another form, and the model can be wrong about whether the record answers the task. Replay runs separately.

This check considers records named in both the task and the reply. If the reply omits a record entirely, it can still consider other records for which the reply gives a quotable gap.
