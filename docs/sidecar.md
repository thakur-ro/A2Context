# Run A2Context beside inference

```sh
cargo run --locked -- sidecar --db /tmp/a2context.sqlite
```

The receiver accepts OTLP/HTTP on loopback. The dashboard reads the same SQLite store. Content capture is off by default. For a redacted development stream use a separate database with `--capture-content`. Use `--retain-days` to change the seven-day retention window.

The ambient analyst keeps completed assessments for up to seven days. Its background scans also remove assessments whose traces the receiver has expired. Recurrence counts and evidence links follow the retained assessments.

If a customer repeats a message, you can ask “Which messages were repeated?” to see the text and its positions. Repetition confined to ordinary conversation stays out of the default recommendation feed and its counts. The `findings?kind=duplicate` query includes these matches.

## Record the application task and reply

A parent agent can invoke a delegate with a separate conversation ID. A2Context keeps both agents in the original trace. When spans report multiple conversation IDs, the trace detail exposes them in `span_conversations`. The trace has no single thread assignment. Conversation-based handoff checks keep those histories separate.

When a trace spans several services, A2Context uses the service name of its single recorded root as the workflow. If services disagree and there is no such root with a service name, the trace remains unassigned.

For an OTLP trace, request `workflow_boundary=true` on the trace endpoint to locate the recorded workflow end. A2Context reports the enclosing root's end timestamp when there is one root outside the model and tool calls, every captured descendant has a complete interval inside its parent, and the trace has a single conversation scope. The response includes the trace revision and the root span's `endTimeUnixNano` evidence. A late export can change the result. The boundary describes the spans the receiver has seen, whose completion does not establish task success or complete telemetry delivery. [OpenTelemetry trace timestamps](https://opentelemetry.io/docs/specs/otel/trace/api/)

To capture the reply returned by the application, set the string attribute `a2context.application.response` on that enclosing root after formatting the reply and before ending the span. Send only text actually returned to the user. The trace response includes the text and its root-span evidence under `workflow_boundary.response` when content capture is enabled and the boundary resolves. The view surfaces nonblank replies up to 64 KiB. Earlier model messages and tool arguments keep their existing roles. The optional ambient analyst uses this evidence when reviewing the application's reply.

If a reply exactly joins text from multiple sequential model calls, `workflow_boundary.response_segments` maps UTF-8 byte ranges in the delivered reply to the original model output parts. The receiver requires completed, nonoverlapping calls and a complete byte match. It leaves the segment mapping absent for rewritten, partial or ambiguous replies.

Set `a2context.application.task` on the same root to record the original user task before retries or prompt assembly. The same capture and size rules apply. The trace response includes it under `workflow_boundary.task`. This records the task at the application boundary. Use the captured provider body to establish which text reached a particular model call.

A recorded root status of `ERROR` appears under `workflow_boundary.error`. When the last recorded inference is unambiguous and has a response, the receiver can surface a workflow error recommendation with both evidence locations. If one captured model or tool error occurred at or after that response, its finding can include the enclosing status. The timing helps narrow the log search. It leaves the cause of the root error open. Re-export older root spans to capture their status.

If the last recorded model call failed and no application reply was captured, its existing finding can include the enclosing `ERROR` status. Use the call to inspect the captured request if available. A later recorded model response, a competing failure on another branch or ambiguous timing prevents this link to the failed call. The finding records the sequence without inferring why the workflow failed.

### Record a tool call budget denial

When the application dispatcher declines a proposed call because its tool call budget is exhausted, record the invocation and its tool name on the enclosing root. Use the string attribute `a2context.tool_dispatch.limit` with a JSON array such as `[{"invocation":"call_123","tool":"lookup"}]`. Populate the array from the scheduler's denial event. Record the exact invocation ID carried to the provider, and capture the provider requests and the actual application reply as above.

The receiver checks whether the last model request received the recorded denials and whether its completed text appears at the end of the application reply. A matching tool execution, a later recovery, or ambiguous capture leaves the finding unassessed. The card cites the dispatch record, tool proposal, request position and reply range. It establishes that the dispatcher declined the operation. Whether the reply still satisfied the user requires separate evidence. The check makes zero model calls and needs content capture.

With content capture enabled, `user_messages=recent` and `instruction_messages=recent` check the four most recent captured provider requests for each trace. They link captured messages to decoded text in chat `messages` or Responses `input`. The receipt requires the same span, role, message position and text, with the part position checked for multipart content. A string `input` is the first user message. The receipt describes the text sent in that request. Provider-managed history requires its own capture.

## Follow an exception through a delegated tool

With content capture enabled, a tool error can point to the nested step and workflow root that recorded the same exception type and message. The card shows their span IDs and exception event positions. If the step contains a uniquely ordered last model call before its exception, you can open that call and see the recorded finish reason. When the final input message contains one tool response, the evidence view also shows its location and an excerpt. For a length-limited reply, the suggested experiment changes the output limit and checks whether the workflow returns a usable result.

This check requires timestamped exception events on one nested branch. Matching events establish where the exception was recorded. A model reply just before the event is a place to investigate. With incomplete parentage, competing branches or ambiguous model timing, the card can show less evidence. The check runs without a model call.

The default feed drops a generic tool-error recommendation once the receiver can verify its recorded fallback. The receiver links the proposal to the follow-up execution and its matching arguments, verifies that the execution reported `OK` and that its result reached the final model request, then matches the resulting text to the recorded application reply. The tool-error view and original evidence link remain available. The chain records that the workflow returned a reply and leaves the reply's correctness open.

When a failed tool span has no recorded result payload, A2Context can link its exception event to an exact tool message in a later model request. The message must match the captured exception text, use the same invocation ID, and follow the execution. The card links both locations and shows the reply or tool proposal that followed. Recovery still depends on what the workflow did next.

## Investigate searches that returned nothing

Open a workflow and choose **Check empty searches**, or ask for **search coverage**. The sidecar counts retrieval calls that reported zero documents, calls that reported one or more, and calls whose total is unknown. Select **Inspect search** to see the source span and the field that reported zero. The API exposes the same counts at `GET /api/sidecar/search-results` with workflow, user, time and metadata filters.

For OpenInference retrievals, a complete `retrieval.documents` array or an `output.value` object with a `documents` array supplies the count. Indexed document attributes alone give only a partial view. Contradictory list lengths leave the count unknown. With content capture off, the sidecar can keep the count and the name of its field while discarding the query and documents.

A useful first check is to search for text from a passage indexed for the same user, keeping the same filters. If that search also returns nothing, check indexing and access. If it finds documents, inspect how the original query was matched. This follow-up runs in the application. The sidecar makes zero model or retrieval calls to prepare the investigation.

## Connect an Agno agent

If your application already exports OpenInference spans, add the sidecar destination at your Collector. For an Agno application that has no exporter yet, install the Python integration in the application's environment.

```sh
python -m pip install openinference-instrumentation-agno opentelemetry-exporter-otlp-proto-http
```

Run this once at application startup, before the first agent call. The batch processor sends spans in the background.

```python
from openinference.instrumentation.agno import AgnoInstrumentor
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor

provider = TracerProvider(resource=Resource.create({"service.name": "guide-assistant"}))
exporter = OTLPSpanExporter(endpoint="http://127.0.0.1:8040/v1/traces")
provider.add_span_processor(BatchSpanProcessor(exporter))
AgnoInstrumentor().instrument(tracer_provider=provider)
```

Give the service your workflow's name and run one ordinary conversation. In a short-lived script, call `provider.shutdown()` after the agent returns so the exporter finishes sending its last batch. Then inspect the receiver.

```sh
curl -s http://127.0.0.1:8040/api/sidecar/health
```

Look for an increase in `accepted_batches` and `coverage.inference_spans`. With content capture enabled, the integration can also record message fields and advertised tool definitions. The `with_request` count requires a separately captured request body and can stay at zero even when those fields are present. [OpenInference Agno integration](https://arize-ai.github.io/openinference/python/instrumentation/openinference-instrumentation-agno/)

When an OpenInference LLM span contains a flattened text message and an exact captured request, A2Context can link matching text, roles and positions. A structured OpenAI response in `output.value` can also expose the recorded function proposal when the flattened output messages are absent. A flattened tool message with its invocation ID shows the result supplied in a later model input. Confirming the operation ran requires separate execution evidence.

## Find a reply that missed a required tool call

An application can require a function call and still receive a text answer. A2Context compares the serialized chat request’s `tool_choice` with the completed assistant response. It recognizes a required function, a named function and disabled tool use. Calls that show the same mismatch group within a workflow and model.

A completed response with multiple distinct function proposals can also disagree with an explicit `parallel_tool_calls: false` setting. The card shows the request field and each proposal's invocation ID and output position. Check whether the endpoint you use supports the setting before relying on it. [Function calling configuration](https://developers.openai.com/api/docs/guides/function-calling#parallel-function-calling)

With content capture enabled, record `a2context.request.body` and the full `gen_ai.output.messages` on the model span. Preserve the provider’s finish reason on the corresponding output message. For example, a completed text reply can carry this value in the output attribute.

```json
[{"role":"assistant","parts":[{"type":"text","content":"I found the record."}],"finish_reason":"stop"}]
```

The evidence view links to the request setting, response part and finish reason. The check handles a single completed chat choice and a client-defined function catalog. Length limits, filtered or partial replies, and missing finish reasons leave it unassessed. When the same mismatch repeats, verify the endpoint’s support for the requested mode. Whether the application accepted the reply requires separate evidence. [OpenTelemetry GenAI output messages](https://opentelemetry.io/docs/specs/semconv/registry/attributes/gen-ai/)

The dashboard also flags an empty text completion when one captured assistant choice ends with `stop` and has an explicit empty `parts` array or text parts containing only whitespace. The card links to the request and the recorded finish reason. Missing parts leave the content unknown. A refusal or an audio request is outside this check.

When the next captured call shares the same conversation and parent span, A2Context checks whether its request kept the earlier messages and appended an empty assistant turn and a user message. The evidence view links to that turn and shows whether the next call returned text, a tool proposal, or another empty reply. Ambiguous ordering and changed histories leave this link unverified. Use the application outcome to see whether the workflow recovered or stopped.

### Compare proposed and executed tool arguments

Record the actual argument object in `gen_ai.tool.call.arguments` on the `execute_tool` span. Capture the tool name and the same invocation ID on both the model proposal and the execution. When content capture is enabled, A2Context links an ordered, unambiguous pair within the recorded conversation. The trace API at `GET /api/sidecar/trace?id=…&call=…` returns `tool_argument_handoffs` for the selected proposal. The evidence view shows the proposal and execution locations and the top-level JSON pointers where the captured values differ. Effectively equal objects can have different key order. Missing or ambiguous evidence stays unassessed. [OpenTelemetry GenAI attributes](https://opentelemetry.io/docs/specs/semconv/registry/attributes/gen-ai/)

A changed argument gives the engineer a dispatcher boundary to inspect. Default values, type conversion and other intentional transformations can explain the difference. The comparison establishes what the producer recorded at the two stages. The application outcome and the reason for any change need separate evidence.

If you instrument the tool where it binds arguments to the handler, attach a JSON string as `a2context.tool.binding` on the same execution span. Record the top-level names passed to the handler in `received` and any supplied names the binder explicitly dropped in `ignored`.

```json
{"version":1,"received":["query","limit"],"ignored":["region"]}
```

List each submitted name exactly once across the two arrays. `received` can include defaults added during binding. Use this receipt for direct name mappings where you can tell which supplied fields were discarded. Omit it when aliases or an incomplete capture leave that uncertain. A2Context associates the receipt with an exact proposal and execution argument match. The ambient analyst can use it to suggest a check when an ignored field matters to the captured user request. The receipt describes the binding boundary. A separately recorded outcome is needed to measure any effect on the tool result or answer.

## Follow a tool error back to the model request

An adapter can change which tool inputs the model sees as required. To inspect that change, attach the MCP tool declaration from discovery to the execution span. Use the declaration for the server that actually handles this invocation. A cached copy from the same discovery session works.

```python
from opentelemetry.trace import Status, StatusCode

# Inside the dispatcher, with the tool execution span active.
span.set_attribute("gen_ai.operation.name", "execute_tool")
span.set_attribute("gen_ai.tool.name", tool.name)
span.set_attribute("gen_ai.tool.call.id", invocation_id)
span.set_attribute("a2context.tool.native_definition", tool.model_dump_json(by_alias=True))
result = await session.call_tool(tool.name, arguments)
if result.isError:
    span.set_status(Status(StatusCode.ERROR))
```

On the model span in the same trace, capture the serialized provider request in `a2context.request.body` and the returned tool proposal with its invocation ID. The receiver reads native declarations up to 64 KiB with content capture enabled. If an execution reports an error, its evidence view can show which proposed fields appear in the model-facing top-level required list and are absent from the native list. It can also show an omission when the proposal and captured execution arguments both omit the field and the recorded error says `Argument <field> is required`. The links identify the execution, originating model call and exact schema locations. A missing receipt or ambiguous invocation leaves the ordinary tool error visible.

Read the tool result before testing an edit. A missing file, for example, can explain an error even when the declarations also differ. The comparison itself runs without model calls or tool retries.

With content capture enabled, a failed execution can include the standard `error.type` attribute. Use a stable category such as an exception class. A2Context groups occurrences by the tool and reported category and prefers an example with an exact result-to-model link when one is available. One category can cover several underlying failures. The evidence points to the producer's recorded attribute so an engineer can check the actual arguments and result. [OpenTelemetry error attributes](https://opentelemetry.io/docs/specs/semconv/registry/attributes/error/)

A failure with only a tool status groups by workflow and tool. If a later export links its result to a model request, the existing card shows the stronger evidence. The card reports counts for linked text replies, linked tool proposals, and executions whose model follow-up remains unverified.

When a proposal omits a required argument and the linked execution reports an error after receiving the same arguments, the feed shows the schema, proposal and failed execution on one card. Open the execution from the card to inspect its reported status and any recorded follow-up. The observation establishes what was dispatched and what the execution reported. Errors with distinct evidence, changed arguments or ambiguous invocation IDs keep their own findings.

The tool-proposal preflight also checks exact integer arguments against integer `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` values on directly declared top-level numeric fields. It returns `integer_bound_violation` with the argument path, schema path and exact values when it finds a violation. The background feed can show the proposal as soon as the request schema and argument are captured. If a failed execution receives the same arguments, the card links its recorded status and any follow-up. Review the returned error to establish the cause.

When the request contains a native tool result with one changed top-level string or numeric field, A2Context can check whether that value also occurs in the next tool proposal. It shows a recommendation if the invocation is unambiguous, the executed arguments match the proposal, and the execution reports an error. The card links the original result, provider request, proposal, executed arguments, and error status. It groups repeat occurrences by the two tool names and field locations within the workflow. A proposal-only replay can test whether restoring the original result changes the proposed argument. The passive check makes no model calls and dispatches no tools.

For a Responses API request that carries its history inline, the error card can link a final `function_call_output` to the preceding `function_call`, the earlier execution span, and the later model output. It checks the invocation ID, tool name, exact result, and span order within the same recorded conversation. Its evidence points to `/input/<index>/output`. Requests that use provider-managed history or an item reference leave this link unverified. [Responses API function calling](https://developers.openai.com/api/docs/guides/function-calling)

### Follow tool results rendered as chat text

Some frameworks write the tool invocation and its result into ordinary conversation messages. With content capture enabled, the selected call can show **Tool results in chat text**. The sidecar requires one captured proposal and execution with the same invocation ID in the same conversation scope. The recorded assistant history must quote that ID and tool name in one text field. The next user or developer message must contain one literal copy of the execution's returned text. The call shows the provider-request positions for both values and the original execution field.

The selected-call API returns this evidence in `rendered_tool_results` as JSON Pointers and half-open UTF-8 byte ranges. The comparison covers chat requests up to 512 KiB, with up to 64 messages and 64 recorded execution IDs. It skips results shorter than 16 bytes after trimming surrounding whitespace, repeated matches, and incomplete or ambiguous joins. A formal `tool` message for the same ID uses the usual tool-result evidence. The reference score applies to formal tool messages.

The selected-call response also lists `native_tool_results` when a captured chat tool message or Responses function output contains the same invocation ID and value as an earlier execution. Each entry locates the whole value in the provider request with a JSON Pointer. Either receipt can establish presence in the captured request even when the exporter omits separate input message events. For the latest four captured calls, request `GET /api/sidecar/trace?id=…&tool_results=recent`.

Use `GET /api/sidecar/tool-delivery-coverage` to count exact receipts in the first later recorded model request after a tool execution. It covers both native tool-result fields and supported text renderings. The response includes receiving-call examples and counts for missing later requests, ambiguous timing, and traces above the inspection bound. [How the coverage denominator works](foundational-algorithms.md#tool-delivery-coverage)

### Mark the original task inside a wrapped prompt

If your application inserts the user's task into a longer prompt, you can attach its location to the model span. Add a `request_sources` entry to `a2context.context.semantics` with `kind: "user_request"`, `role: "user"`, a stable `source_id`, and an `id` unique within the request. Set `request_fragment.pointer` to the captured user message's content string or text part, such as `/messages/2/content/0/text`. Set `request_fragment.text_range` to the task's start byte and exclusive end byte in that decoded string. The receiver also accepts user text under `/input` in a Responses-style request.

The receiver verifies the user role and the exact bytes in `a2context.request.body`. The application supplies the label that identifies those bytes as the original task. With one valid task declaration on a call, the ambient analyst can cite it separately from the surrounding prompt. Ordinary application telemetry works without this annotation.

## Inspect the receiver

| Endpoint | What it returns |
| --- | --- |
| `GET /api/sidecar/health` | Accepted batches, queue drops, processing lag and capture coverage. `coverage.with_request_and_output` counts inference spans with both a recorded request and a recorded answer or tool proposal. Compare it with `coverage.with_request`. For streaming integrations, export the assembled assistant response on the model span after the stream finishes. |
| `GET /api/sidecar/findings` | Grouped observations and references to a supporting call |
| `GET /api/sidecar/trace?id=…` | Calls and their available source evidence. Add `&call=…` for exact locations of retrieved text in that request. |
| `GET /api/sidecar/tool-reference-score` | A scoped handoff check, assessment coverage and supporting records |
| `GET /api/sidecar/tool-delivery-coverage` | Counts of recorded model requests with evidence of tool result delivery, with receiving-call examples |

The receiver rejects an export with HTTP 413 when the request exceeds 2 MiB or a merged raw trace snapshot exceeds 2 MiB. Within each trace the receiver stores one raw copy of each identical GenAI catalog of at least 1 KiB. Each model call still exposes its own declaration and evidence location. Across changed traces in one export, the receiver allows up to 16 MiB and 16,384 definitions when expanding the shared copies. Packing several large traces into one export can reach that limit. Sending smaller batches can help with the request or per-export limit. For a trace already at the snapshot limit, smaller batches still leave later spans out of the store. Earlier accepted spans remain available. Check exporter errors when investigating an incomplete trace. The container uses its writable state volume for SQLite temporary files during large updates.

### Fan out without changing observability platforms

One local OpenTelemetry Collector can send the same received trace stream to the sidecar and to your current backend. This sketch uses independent bounded sending queues. Use a separate redaction pipeline or equivalent filter if capture policy differs between destinations.

```yaml
receivers:
  otlp:
    protocols:
      http:
        endpoint: 127.0.0.1:4318
processors:
  batch:
    send_batch_size: 32
    send_batch_max_size: 32
exporters:
  otlphttp/a2context:
    traces_endpoint: http://127.0.0.1:8040/v1/traces
    sending_queue:
      enabled: true
      queue_size: 128
      num_consumers: 1
    retry_on_failure:
      enabled: true
  otlphttp/observability:
    traces_endpoint: ${env:OBSERVABILITY_OTLP_TRACES_ENDPOINT}
    sending_queue:
      queue_size: 128
service:
  pipelines:
    traces:
      receivers: [otlp]
      processors: [batch]
      exporters: [otlphttp/a2context, otlphttp/observability]
```

For LangSmith, configure its [OTLP endpoint and headers](https://docs.langchain.com/langsmith/trace-with-opentelemetry) on the observability exporter. This fan-out sends traces to both destinations. Use the [LangSmith importer](guide.md#import-langsmith-traces) for saved runs. [Collector queue and retry behavior](https://opentelemetry.io/docs/collector/resiliency/)

A full receiver queue returns HTTP 503. The health endpoint counts those attempts in `queue_drops`. A successful retry can still deliver the batch. Check the Collector's final export failures and compare retained trace IDs with the sent cohort when measuring telemetry loss. [OTLP retry behavior](https://opentelemetry.io/docs/specs/otlp/#retryable-response-codes)


[Deployment and staging checks](../DEPLOYMENT.md)


### Which retrieved passages reached a model call?

Open a captured call in the conversation. **Retrieved text in this request** lists the query and passages from earlier completed retriever spans in the same trace. Each unique match points to a decoded request field and a half-open UTF-8 byte range. These positions establish that the text was present in the provider request. The serving runtime can shorten the prompt before inference. Establish which tokens were processed with telemetry from that runtime.

When the prompt contains one JSON object per line, the receiver can also match a retrieved passage to the decoded value of a top-level `content` string. The range covers the whole JSON string literal, including its quotes and escapes. The analyst can read a shorter decoded excerpt while retaining that location. Repeated copies leave the location ambiguous.

The selected-call API returns these locations under `retrieval_evidence`. It checks chat message text, textual content parts, document content parts, and Responses input text. Repeated matches, missing captures, unsupported fields, and passages without a literal match have separate statuses. A `quoted_list_match` identifies a passage inside a standalone list containing one quoted string, where the request escaped quotes, backslashes, tabs or line breaks. Its range points to the escaped bytes in that request. A literal occurrence elsewhere makes the location ambiguous. Timing gaps appear in `unordered_retrievals`. Each lookup checks up to 64 sources and requests up to 512 KiB. Content capture must be enabled to locate text.

`retrieval_evidence.delivered_documents` compares text when both spans record the same document ID exactly once and the received text has a unique literal position in the request. It gives the retriever and model-input locations, the request pointer and byte range, and whether the texts match. The comparison uses completed retrievals from the same trace and conversation scope. It omits ambiguous IDs, unavailable text and searches with unresolved ordering or a reached source limit. `text_matches: false` establishes a text difference. Formatting, summarization and content changes can all produce this result.

When text differs, the selected-call evidence shows the range between the unchanged beginning and end of the two copies. The retrieval offsets are relative to the document text. The request offsets are relative to the decoded request field. A range can enclose several edits. An empty range marks a position where that copy has no text. Short excerpts are available as soon as the retriever and request captures arrive, even without a model reply.

The optional ambient analyst can cite these ranges in a recommendation. It needs both sides of the change and a recorded outcome from that call or later in the same conversation. A comparison is available for inspection even when the analyst stays quiet. Document parts supply context even when the exporter assigns them the `user` message role. An answer-related recommendation still needs a separate task requirement. Use a controlled edit to test whether preserving the source would change the outcome.

If the application escapes or reformats a passage, record the text after rendering on the inference span. Export `input.documents.<n>.document.id` with the retrieval ID and `input.documents.<n>.document.content` with the rendered passage text. Both OpenInference `LLM` spans and GenAI inference spans accept these attributes. A2Context keeps them alongside the captured inputs and outputs. The rendered text has to match the captured provider request at a unique location for the comparison to appear.

### Detect prompt truncation at the serving runtime

When the serving runtime can measure the prompt before and after applying its input limit, export both counts on the same inference span as `a2context.request.body`. Set `a2context.runtime.prompt` to a JSON string with these fields.

```python
import hashlib
import json

span.set_attribute("a2context.runtime.prompt", json.dumps({
    "version": 1,
    "request_sha256": hashlib.sha256(request_bytes).hexdigest(),
    "rendered_tokens": rendered_prompt_tokens,
    "processed_tokens": prompt_tokens_after_truncation,
}))
```

Use the exact UTF-8 bytes captured in `a2context.request.body`. Correlate the receipt to the same inference request at the producer. Count the same tokens on both sides of the limit, including any retained cached prefix. Ordinary provider usage typically supplies only one count.

With content capture enabled, the sidecar verifies the request digest and compares the runtime's counts. A reduction creates a recommendation with both captured locations. Repeated reductions on the same workflow and model appear together. Missing receipts leave processing unknown. An equal count records a full prompt. The counts establish the reported reduction. Identifying which passages survived or how shortening affected an outcome takes separate evidence.

### Find answers that change when the same records move

A retrieval workflow can return a different number when the same records appear in a different order. To check for this during normal use, run the optional worker next to your sidecar. It reads the captured request, reverses the retrieved records and samples each order three times. It publishes a recommendation when all three original replies reproduce the recorded number and all three reversed replies agree on a different number.

For a text-only workflow using a local chat completions server, start the receiver with content capture, then run this in a second terminal. Substitute your database path, workflow name and inference endpoint. The model named in each captured request must be available on that endpoint.

```sh
a2context review-retrieval-order ./sidecar.sqlite my-workflow local-model-v1 60 --follow -- \
  python3 examples/runners/chat_completion.py http://127.0.0.1:8080/v1/chat/completions \
  --seeds 37 41 43
```

The receiver exports no requests to a model by default. Starting this worker authorizes the named runner to receive eligible captured requests. The cap of 60 permits up to ten six-proposal comparisons for this workflow and runner ID in the database. Reservations survive restarts and shared workers. An interrupted comparison can consume its reservation. Increase the cap to authorize more comparisons under the same ID. The cap counts proposals. Configure token and monetary limits on the inference service. Omit `--follow` to scan the current database once. Each job prints its trace, call and result. An incomplete or inconsistent comparison stays out of the recommendation feed.

The worker needs a retriever span with a query, document IDs and text, the subsequent model request, and its recorded answer. It checks unsigned integer replies and two to 32 uniquely located documents from one retriever call. The documents must form one text block separated by whitespace. It preserves the question and all other request fields. The card shows the numbers, trial counts and source locations. When each number occurs in the same named JSON field on a different record, the card also shows both field locations. That match is a candidate for further testing. Either answer may be wrong, and some tasks genuinely depend on record order.

Use `GET /api/sidecar/retrieval-order-plan?trace=…&call=…` to inspect a proposed experiment with content capture enabled. A custom proposal-only runner reads the request on stdin and returns the recorded choice format on stdout. The worker sets `A2CONTEXT_SAMPLE_INDEX` to 0, 1 or 2 so both conditions can share a seed within each round. Set a request timeout in your runner. [Text-only runner](../examples/runners/chat_completion.py)

### Discover experiments for one captured call

With content capture enabled, `GET /api/sidecar/proposal-experiments?trace=…&call=…` lists applicable proposal-only experiments for one recorded call. Each entry includes its `kind`, a validated replay `case`, and a `proposal_limit` for one execution. The service returns the recorded `evidence` once when at least one experiment applies. An empty `experiments` array means none of these checks applies to this call.

The list uses the same cases as the background reviewers for catalog order, retrieved-record order, tool-result order, and tool follow-through. Listing makes zero inference calls. Save the chosen `case` and `evidence` as separate JSON files and use the replay command with an explicitly configured runner. That runner determines which inference service receives the captured request. [Plan and score a replay](guide.md#try-a-decision-replay)

### Check whether tool result order changes a quote

A search tool might return several offers and the assistant may quote one price. This opt-in worker takes the captured request and reverses the records in its last tool reply. The application tool runs only during the original conversation. The worker sends the two versions of the request to a proposal-only runner.

```sh
a2context review-tool-order ./sidecar.sqlite my-workflow local-model-v1 60 --follow -- \
  python3 examples/runners/chat_completion.py http://127.0.0.1:8000/v1/chat/completions --seeds 37 41 43
```

The dashboard shows a finding when the original quote recurs in all three baseline trials and all three reordered trials agree on a different price. Open the finding to compare the amounts and locate the tool message. If each amount occurs once as an integer in the same field of different records, the card gives both JSON paths and byte ranges within the received tool result. The price change establishes sensitivity to the tested order. Whether the quote satisfies the user’s request still depends on which records were eligible.

The worker requires content capture, a successful execution with the same invocation ID and payload as the received tool message, two to 32 JSON objects in an array of up to 32 KiB, and a short reply ending in a single whole-dollar amount. It skips explicit ordering questions such as “What is the first listed price?” Each experiment reserves six proposals. Both order workers share the lifetime budget ledger for a given workflow and runner ID. Distinct runner IDs track separate budgets.

When the same tool shows this behavior again, the feed groups comparable experiments. The group requires the same workflow, organization, captured metadata, tool declaration, instructions, request settings, message roles, declared source identities and versions, model, runner, measurement rule and trial count. Changing the user question, tool result or quoted price can produce another example in the group. The recurrence view lists the affected conversations. A link from an earlier sidecar version still selects its original observations.

#### Check the original quote against an independent reference

The worker can find an order effect without knowing the correct answer. If you have independently checked the expected price, you can attach its source to the finding. The feed counts original answers that differed, matched or still need a reference. Each model decision counts once, including when multiple reports cover the same reply.

```sh
a2context record-quote-reference ./sidecar.sqlite < reference.json
```

Use the trace ID, call ID and replay ID from the finding. The pointer addresses an integer inside the received tool result. The sidecar verifies the integer at that location. The basis records why that field answers the question. Supplying a new reference for the same captured decision replaces the earlier check. The reference expires with its trace.

```json
{
  "trace": "otlp:TRACE_ID",
  "call": "CALL_ID",
  "replay": "REPLAY_ID",
  "expected": 40,
  "pointer": "/1/price",
  "basis": "The booking inventory lists this as the lowest eligible offer."
}
```

## Check whether an instruction changes the next tool proposal

Use the opt-in worker on a workflow with captured request content. It looks for a final text reply with a tool result linked to the recorded input. Each test adds one instruction to the captured system message and spends four inference calls. The original and edited requests use the same runner.

```sh
a2context review-follow-through ./sidecar.sqlite my-workflow local-model-v1 24 -- \
  python3 examples/runners/chat_completion.py http://127.0.0.1:8000/v1/chat/completions \
    --allow-tool-proposals --non-streaming --seeds 17 43
```

A card appears when both original replays return text and both edited replays propose the same tool from the captured catalog. It shows the added instruction, trial counts, proposed arguments and evidence for the handoff. The runner does not execute a proposal. Check the arguments and the application's permissions before treating this as a fix. The test records inference responses using nonstreaming transport in both conditions. A signed-off local or hosted endpoint must be authorized to receive the captured request content.

## Investigate wording shared across retrieval answers

A reply can repeat a worked example even when the retrieved articles give a different answer. With content capture enabled, **Repeated prompt wording** shows the passage in the current request, the corresponding words in the reply, and the earlier conversation that received the passage. The sidecar groups occurrences from the same prompt section and deployment scope. Each link opens the captured model call.

The check compares adjacent recorded requests from different conversations in the same workflow, user, organization, metadata scope and model. It requires different captured retrieval questions, a single user message, and retrieved text that can be located in that message before comparison. It compares runs with non-overlapping model-call times. It requires a unique sequence of at least eight words in both prompts outside the questions and retrieved text, ignoring case and punctuation. The first eligible conversation supplies comparison material. Missing retrievals, mixed questions, redacted text and multiple captured requests in one trace can leave the comparison unavailable. The default check makes zero model calls. A legitimate instruction can also produce repeated wording.

**Download replay plan** prepares an edit for the displayed occurrence when the captured input message can be identified. It removes the whole example when explicit start and end markers enclose the passage within the shared section. For wording embedded in one complete line, the planner can remove the whole line when both conversations contain the identical line, it fits within 512 bytes, and it excludes the question and retrieved material in both captures. The evidence view shows the line. Other plans remove only the matched wording. Earlier measurements of a narrower edit stay labeled with that edit. The download includes the trace and captured request. To test the edit with your own runner and attach the result to the original finding, run:

```sh
jq '.evidence' shared-passage-plan.json > evidence.json
jq '.case' shared-passage-plan.json > case.json
a2context replay evidence.json case.json report.json -- ./proposal-runner
curl --fail -H 'Content-Type: application/json' --data-binary @report.json \
  http://127.0.0.1:8040/api/replay-reports
```

Use the sidecar address printed at startup. A runner reads one request from standard input and returns one choice. The default plan requests three replies per condition. The finding shows how often its eight-word target appeared under each condition, along with incomplete trials. The counts apply to this call and these runner settings. Review the replies to see whether the edit preserved the answer or moved the same mistake into a paraphrase.

### Test a tool parameter example

With content capture enabled, the sidecar can flag a proposed string that also appears in the example for that parameter. Open the finding to see the proposed field and the exact bytes in the tool definition. It checks top-level parameters in a captured request and skips values found in the message or instruction text, schema defaults, and enumerated choices. It skips calls that refer to earlier provider-managed conversation state, request bodies over 256 KiB, and proposals with more than 32 top-level fields. A match gives you a source to investigate. The model may also know or guess the same value independently.

Select **Download replay plan** in the finding. The file contains the captured request. The default edit replaces only the example value with `[example omitted]`. You can change the replacement in `case.interventions[0].replacement` to test a different value in the same format.

To run the comparison, supply a runner that returns a proposed answer or tool call before dispatch. Set `case.runner_id` to identify the model runner and sampling configuration you use. The default plan requests six proposals, three per condition. It scores the named tool and argument while allowing other fields to vary.

```sh
jq '.request' argument-example-plan.json > request.json
jq '.case' argument-example-plan.json > case.json
a2context shadow request.json case.json report.json -- ./proposal-runner
```

### Check a proposed numeric filter

A tool might document “1 for North West, 2 for South.” If a user mentions North West and the model proposes 2, the finding shows the user's words, the documented mapping and the proposed argument. Open the finding to see both text ranges. Repeated observations under the same workflow, model, tool schema and parameter appear together.

This check reads a single captured user message and a top-level integer argument. It recognizes explicit English “number for label” lists with at least two different pairs. It skips ambiguous labels, nearby negation, provider-managed conversation history and redacted content. Review whether the user intended the label as a filter. A small experiment can then test accepting a label in the tool interface and resolving it to the documented code before dispatch.

To check the proposal before dispatch, send the assembled request and proposed arguments to the running sidecar. This call returns the evidence immediately and leaves the trace store untouched.

```sh
curl -sS http://127.0.0.1:8040/api/sidecar/check-proposal \
  -H 'Content-Type: application/json' \
  -d '{
    "request": {
      "messages": [{"role": "user", "content": "Find a route in North West"}],
      "tools": [{"type": "function", "function": {"name": "find_routes", "parameters": {
        "type": "object", "properties": {"zone": {"type": "integer", "description": "1 for North West, 2 for South."}}
      }}}]
    },
    "tool": "find_routes", "arguments": {"zone": 2}, "check_mappings": true
  }'
```

The `numeric_mapping` result counts one assessed field. Its disagreement includes both codes and the exact locations of the label and its definition. Zero assessed fields means none of the arguments could be checked. Rust integrations can call `a2context::tool_contract::check_numeric_mappings` directly.

### Check a retry before dispatch

Set `"check_retry": true` in the same request to compare the proposed tool and its arguments with the latest matching invocation in the supplied chat history. The optional `previous_tool_error` result reports one of three states.

| Status | What the captured request shows |
| --- | --- |
| `previous_error` | An earlier invocation used the same function and arguments, and its linked tool message contains a recognized error prefix. The result includes the text and both request pointers. The new proposal can still succeed. |
| `no_matching_error_text` | The supplied history has no matching earlier result with that error marker. |
| `unassessed` | The history or arguments are missing, ambiguous, redacted, unsupported or above the analysis limit. |

The check accepts OpenAI-style chat messages with unique invocation IDs and JSON object arguments. Object key order may differ. It inspects up to 128 messages in a 128 KiB request. It recognizes text errors up to 512 bytes starting with `Error:` or `Error executing tool <name>:`. The latter must name the function that was called. Calling this endpoint neither executes a tool nor changes the application's retry policy.

To prepare a source comparison, set `"plan_retry_sources": true` on the same pre-dispatch request. When the proposed identifier appears in a tool parameter example and once in the prior tool arguments, the response can include a `retry_source_plan`. The planner currently supports string identifiers with a numeric suffix. It keeps the prefix and length, picks two unused values, and verifies both edit locations against the request. A null plan means this comparison could not be prepared.

Save the plan’s `request` and `case` properties as JSON files. Use `a2context shadow request.json case.json report.json -- ./proposal-runner` to collect three proposals in each of four conditions. These cover the original request, each source changed alone and both changed to competing values. Inspect the returned argument in each trial. The runner receives the same zero-based `A2CONTEXT_SAMPLE_INDEX` across conditions within a sampling round. Preparing a plan makes zero model calls. Running it requires twelve, and the runner must return proposals without executing tools. The plan contains captured request content.

With content capture enabled, the passive sidecar also checks requests ending in a tool result. A recommendation appears when that result repeats the previous error from a completed, distinct invocation with equal arguments. It shows the argument and result locations, intervening messages and the following reply or proposal when captured. If a retry is the final operation, an application ledger can contain its result even when no subsequent inference received it.

Open the finding and choose **What should I test next?** If the sidecar can locate the original proposal and match its message history, **Download comparison** saves the request and the two source edits in one JSON file. The download contains the captured model input. The same bundle is available at `GET /api/sidecar/retry-source-plan?trace=…&call=…` using the trace and receiving call from the finding.

### Check a proposed SQLite query

An agent can ask for a real column on the wrong table. A2Context can check the proposed query against the table definitions the model received before the application executes it. It creates the tables in an empty in-memory SQLite database and prepares the statement. It needs neither database credentials nor rows.

The renderer should record each table definition's JSON Pointer, UTF-8 byte range and SHA-256 digest when it assembles the request. The following example sends one such fragment to a running sidecar.

```python
import hashlib
import json
from urllib.request import Request, urlopen

ddl = "CREATE TABLE orders (total INTEGER)"
raw = ddl.encode("utf-8")
body = {"messages": [{"role": "system", "content": ddl}]}
source = {
    "format": "create_table",
    "fragment": {"pointer": "/messages/0/content",
                 "text_range": {"start_byte": 0, "end_byte": len(raw)}},
    "sha256": hashlib.sha256(raw).hexdigest(),
}
proposal = {"request": body, "sql": "SELECT price FROM orders", "sources": [source]}
request = Request("http://127.0.0.1:8040/api/sidecar/check-sqlite-proposal",
                  data=json.dumps(proposal).encode(), headers={"Content-Type": "application/json"})
with urlopen(request, timeout=2) as response:
    print(json.load(response))
```

Here SQLite reports `unknown_column` for `price`. The `declared_in` array identifies captured tables that declare a column with that name, by index in `sources`. An empty array means no supplied table declared it. `prepared` means the local compiler accepted the statement against those definitions. The query can still calculate the wrong answer. `unassessed` gives a reason, for example a digest mismatch or an unsupported statement. The endpoint keeps the submission out of the trace store.

For background recommendations, export the request body and the tool proposal on the same model span with content capture enabled. If a system or developer message contains only SQLite `CREATE TABLE` statements, the sidecar can locate the definitions in that message. An optional heading such as `SQLite schema:` or `Database schema:` can precede the statements on its own line. Each finding points to the exact message and byte range used by the compiler. For definitions embedded in other prose, declare their locations explicitly. In `a2context.context.semantics.request_sources`, use `kind: "sqlite_create_table"`, set `source_version` to the digest and `request_fragment` to the fragment above. Each entry also needs a stable `source_id` and an `id` unique within the request. For the simple LlamaIndex table description format use `sqlite_rendered_table` (HTTP format `llama_index_table`). The tool name must include a separate `sqlite` word, as in `SQLite_query`, and declare one unambiguous string argument named `sql` or `query`. This lets the sidecar distinguish a SQLite query from a search query. Repeated column findings link to the proposal and table locations on each call. When exactly one declared column matches after ignoring spaces, underscores, hyphens and case, the checker tries its quoted spelling at the positions SQLite rejected. The card shows the alternative only if it compiles against the captured tables. The checker never executes the query.

When the matching tool execution returns the same column error, the card shows its message, invocation ID and span. This requires a unique proposal and execution in the same trace. A proposal without that receipt remains a prediction from the captured schema.

The initial checker accepts one SELECT (up to 8 KiB), at most 32 table fragments totaling 64 KiB, and a subset of SQLite functions. It skips unsupported schema renderings, missing tables and statements it cannot interpret. Results describe the submitted schema and the bundled SQLite dialect. Live execution, database extensions and user intent require separate evidence.

### Test a function reference in a tool description

A tool description can tell the model to call a function that the request never offered. For example, a lookup tool might say “Use list_collections to find the collection name” while the request lists only the lookup tool. A2Context can prepare a replay that removes the instruction from the description. The user message, function names, parameters and other instructions stay intact.

With a normalized evidence file, run `a2context catalog-edit-plans evidence.json`. It writes one JSON object per eligible call to standard output. Each object contains the quoted sentence, its location in the captured description and a replay case. The sidecar also serves one plan at `GET /api/sidecar/catalog-edit-plan?trace=…&call=…` when content capture is enabled. Plans include the original request.

The planner looks for a direct instruction such as “Use list_collections to ….” in a captured function description on a call that returned text. It requires a complete interpretable list of named function declarations, one unambiguous reference and an independently captured copy of the definition. This is an experimental way to select a source for testing. Applications can resolve names outside the captured catalog.

To measure the effect, save the plan’s `case` member to a file, set `runner_id` to the proposal runner you use, and follow the replay command above. After you import the report, the comparison shows how often each tool was proposed before and after the edit. Whether those proposals would run or produce the right answer is a separate question.

### When a tool returns a database or service exception

Some tools catch an exception and pass its message back as a successful tool result. With content capture enabled, the sidecar can link a failed child span to that result and show the next model response. Instrument the database or service method the tool actually calls. The span must finish inside the tool execution and record an OpenTelemetry exception event. The event message must match the entire tool result, optionally after a leading `Error: `. A matching error type in the result is a separate, weaker form of evidence. The sidecar discards event stack traces.

Open the recommendation to inspect the failed operation, the result in the later request, and whether the model replied or proposed another tool call. The application may have recovered in a later step.

### Check a quoted quantity against tool records

For a minimum or maximum question, the sidecar can check a whole-number claim against the values in the final received tool message. It matches the unit in the question and reply to a single numeric field present in every JSON record. The recommendation shows the quoted number, the field and the values the model received. The check runs during ingestion with content capture and makes zero model calls. It currently handles English questions and lists of up to 32 records within 32 KiB. A matching number establishes only that it appeared in the records. An unsupported unit, approximate quantity or incomplete capture leaves the claim unassessed.

### Could an omitted search result change the answer?

If a retriever returns structured rows and the app forwards the first few, a later row may contain the value the user needs. Export the complete ordered retrieval and the exact model request with content capture enabled. The optional worker tests what happens when the remaining retrieved rows are appended to the request.

```sh
a2context review-retrieval-expansion ./sidecar.sqlite my-workflow expansion-v1 60 --follow -- \
  python3 examples/runners/chat_completion.py http://127.0.0.1:8000/v1/chat/completions --seeds 37 41
```

The worker uses two sample indices. For an eligible request it tries the expanded prompt first. It continues only if the answer names a cell unique to the added records. A recommendation requires two identical expanded replies and reproduction of the recorded reply twice with the original rows and twice with those rows reversed. The dashboard shows the captured question, both answers, the matched field and its location in the retrieved row. Check the field against the question to decide whether the edit helped. Worker output also records the reversed replies for completed comparisons.

The command reserves six proposals before starting each comparison. A completed job releases its unused allowance. An interrupted job retains its reservation to protect the lifetime budget. The passive receiver makes zero model calls. This check supports flat JSON object rows with distinct document IDs and a contiguous, whitespace-separated prefix delivered in retrieval order. It compares at most 32 rows and 32 KiB. It needs a capture of the results the application omitted.

Repeated comparisons can share a finding when the workflow, model, runner, metadata, record IDs and contents, trial counts and captured request settings match. Only the query text can differ within the prompt. Each example retains its own replies and source locations.

### Did the order of the available tools change a proposal?

With content capture enabled, request `GET /api/sidecar/catalog-order-plan?trace=…&call=…&alternative=…`. Supply the name of another offered function. The plan requires a single recorded tool proposal, a request ending with a user message or a captured tool result linked to its invocation, and at least four distinct function definitions. Download the returned `case` and `evidence` as separate JSON files. Set the case’s `runner_id` to identify your model and inference configuration.

The runner sends the original request, then exchanges the proposed and alternative tools, then exchanges two other tools as a control. Each exchange moves whole declarations between two positions. In a case file, `swap_tool_definitions` uses `pointer` and `replacement` for the two request paths. For an endpoint that supports seeds, run three matched rounds locally with:

```sh
a2context replay evidence.json case.json report.json -- python3 examples/runners/chat_completion.py \
  http://127.0.0.1:8000/v1/chat/completions --allow-tool-proposals --seeds 11 37 71
curl -fsS -H 'Content-Type: application/json' --data-binary @report.json http://127.0.0.1:8040/api/replay-reports
```

Findings shows the comparison when the model consistently proposes the original tool in both the original and control trials and the alternative in the targeted exchange. The example runner records the proposed arguments without calling the tools. Compare those arguments with the user’s request before treating a different tool choice as an improvement.

To investigate changes of tool after a reported error in the background, run:

```sh
a2context review-catalog-order sidecar.db my-workflow local-model-v1 90 --follow -- \
  python3 examples/runners/chat_completion.py http://127.0.0.1:8000/v1/chat/completions \
  --allow-tool-proposals --seeds 11 37 71
```

The worker selects calls where a captured tool result begins with `Error:` and the model then proposes a different function. It compares that function with the one that returned the error. Each comparison reserves nine proposals from the workflow and runner’s lifetime budget. The cap of 90 above allows ten comparisons. The sidecar receives ordinary telemetry while the worker runs. A finding shows whether the function choice changed when two declarations moved, along with the preceding tool result. A follow-up tool can be a legitimate recovery step. The engineer judges it against the request.

### Which passage supports a citation?

A reply can give the right number and point the reader to the wrong document. With content capture enabled, the sidecar can compare a sentence ending in a numbered citation such as `[2]` with the passages the application actually sent.

The comparison requires a captured retrieval query and two to sixteen distinct, numbered passages with document IDs. Each passage must occur at a unique position in the request under a `Source N:`, `Passage N:` or `Document N:` heading. The sidecar looks for five consecutive words from the sentence in exactly one other passage. It excludes wording from the question and skips the sentence if the cited passage also contains an eligible five-word match.

The finding shows the sentence, cited passage, matching words and UTF-8 offsets in the request and reply. Read both passages to judge support. A cited passage can express the same fact in different words. This comparison runs on captured text and makes zero model calls.

## Compare a reply with an application check

If a workflow already computes a result, it can tell A2Context which reply field should carry that result. A reservation service might use its timezone library to classify a wall-clock time, then pass the classification to a model that explains the available options.

With content capture enabled, attach the exact provider request body and an `a2context.answer.check` JSON string to the inference span. The receipt identifies a scope and a result in that body, and two JSON Pointers in the completed JSON reply.

| Receipt field | Value |
| --- | --- |
| `version` | `1` |
| `check_id`, `check_version` | A stable check identifier and a version for its semantics and source data |
| `request_sha256` | Lowercase SHA-256 hex digest of the exact provider request bytes |
| `target` | A request fragment containing the requested scope as a JSON object |
| `result` | A separate request fragment containing an object with `scope` and `value` |
| `reply_scope`, `reply_value` | JSON Pointers selecting the declared scope and scalar inside the reply |

A request fragment contains `pointer` to a decoded JSON string and `text_range` with a half-open `start_byte` and `end_byte` range in its UTF-8 text. Scope fields have nonempty string keys and values. The captured result must use exactly the requested scope. The scalar may be an explicit JSON null, boolean, string or supported decimal. Scope and string comparisons are exact. Decimal comparisons preserve precision without rounding. When a field is absent or its capture is invalid, that comparison stays unresolved.

The check runs on a single normally completed reply. A recommendation appears when the reply names a different scope or gives a different value for the same scope. It points to the captured result, declared check version and reply field. The application vouches for its computation. The sidecar verifies the captured relationship without running the check or assessing the explanation. No additional model call is needed.

## Compare a structured reply with a delivered record

With content capture enabled, the sidecar checks completed Chat Completions requests that specify a strict JSON response schema and carry a structured retrieval target. It uses the existing retriever query and document capture. Each must appear at one exact UTF-8 range in the recorded request.

The query includes a `scope` object of named string fields, including `unit`, and a `display` policy. Each delivered record includes `scope` and `value`. The reply includes the displayed `scope` and `value`. Values are JSON numbers or an explicit `null`. The scope can describe any measured item. For example, an inventory request might capture these three objects.

| Captured object | Example |
| --- | --- |
| Query | `{"scope":{"location":"Café Sud","week":"2026-W07","unit":"kg"},"display":{"unit":"t","scale_power":3,"decimal_places":2}}` |
| Retrieved document | `{"scope":{"location":"Café Sud","week":"2026-W07","unit":"kg"},"value":1255}` |
| Reply | `{"scope":{"location":"Café Sud","week":"2026-W07","unit":"t"},"value":1.26}` |

Match the query to exactly one source on all scope fields. Divide a numeric value by `10^scale_power`, then round halfway values away from zero to the declared `decimal_places`. Use `null` for `decimal_places` to leave the value unrounded. A matching source and reply can both contain a legitimate null. The checker skips ambiguous delivery, incomplete replies, unsupported numeric ranges, and a declared `status` that disagrees with the value. It makes zero model calls.

The recommendation shows the delivered record, the reply and their positions, along with a change to test. Recurrence groups the same mismatch type within a workflow, model and schema. The finding describes what the model received and returned. Determining the effect of a change requires a separate experiment.

## Compare a dated record with an earlier conversation

When someone asks for the latest reading, the retriever may supply an old record even though the same application has already returned a newer one. With content capture enabled, A2Context can surface the two dates, values and document IDs. Open either input to see the record the model actually received. Check the retriever’s date filters and ordering. The earlier record is evidence that a newer reading existed. The archive may contain newer readings still.

The check looks back up to 32 observations in the same series and compares completed calls from different conversations. It matches the workflow, available user and organization IDs, metadata, model, retrieval source and identifying fields on the record. A supported input has one directly captured user question, one retrieved JSON record, a calendar date, one numeric measurement and at least one text identifier. The question must explicitly ask for a recent record in English. An ISO date after “before” or “on or before” limits which observations qualify. Ambiguous captures and unsupported questions can leave a stale record undetected. The check makes zero model calls.

When the same retrieval source returns stale records for several series with the same fields, the dashboard groups the confirmed pairs into one recommendation. Each pair still compares the same identifiers, such as two records for the same airport. The shared recommendation gives the team one place to inspect the retrieval path.
