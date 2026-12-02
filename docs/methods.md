# Reading the evidence

A capture can establish whether two sources disagreed, which tools were offered, which fields a proposal contained, or whether an earlier tool result appeared in the next request. A2Context labels missing evidence and keeps it separate from a measured zero.

A replay tests the effect of an edit on a specified outcome. Compare it with repeated unchanged requests under comparable sampling conditions. Measurements at a particular output prefix or model layer apply to that intervention and model. The dashboard links a finding back to the underlying call or report.

[Recommendation checks and score definition](foundational-algorithms.md) · [Related work](research-review.md)

### When the same reply follows an empty passage section

With content capture enabled, the sidecar can learn where a workflow puts its retrieved passages. It looks for a completed retrieval followed by one model call in the same trace. It locates the exact query and document text in the request. To compare different questions, it sets aside the query and the contiguous document lines. The surrounding request, model, retriever, workflow, user, organization and captured metadata must agree.

The check considers up to 128 recent matching traces and counts each distinct question once. At least five questions must show passages in the same position. At least three others must have that section empty and produce the same short reply. The rate of that reply must be at least 50 percentage points higher in the empty group. These are initial thresholds for surfacing a pattern.

The card shows both counts, the empty position in one request and the document range in a populated request. An engineer can then check whether retrieval returned anything and what the request builder included. A missing document attribute alone cannot establish that retrieval returned zero results. A change in the reply after adding material needs a separate replay. This check runs without model calls.

### When a reply matches a different field

A question might ask for a home team and receive the away team's name. The sidecar checks questions that name a column in flat JSON records supplied to the model. It looks for a complete reply that occurs once in another column and nowhere in the requested column. Both cells and the wording in the question link to byte ranges in the captured request. The recorded model output supplies the reply.

Check the row against the full question before changing the application. A neighboring cell can belong to the wrong entity. Ambiguous headers, incomplete source matches and missing replies leave this check unassessed. It runs without a model call.

### When an output value follows an edit

A verified replay can link a value in a reply or tool argument to one change in the input. The sidecar checks that the recorded value recurs in every baseline trial and that the replacement recurs in every edited trial, with at least two trials in each condition. It can follow a whole text answer, a single captured phrase, or a scalar at one JSON Pointer. When the edited text also maps to one retrieved document, the dashboard shows its captured ID and the byte range inside it. Compare the passage with the quoted reply to decide whether the model used the value appropriately.

For tool results, the sidecar also checks an edit that appends one flat JSON record. The earlier records must match byte for byte. The original output value must occur in one scalar in the received records. The changed value must be new to that payload and occur once in the appended record. The dashboard shows both rows, their field locations and the reply excerpts or argument pointers. Check whose record supplied the value and whom the output names before interpreting the change. Generating trials requires an explicit replay runner.

### Moving or withholding a retrieved passage

When a replay moves captured passages, the dashboard shows each moved document’s ID, position and byte range in both requests. The receiver checks that every document occurs exactly once and that the surrounding text stays byte-for-byte identical. For a text-capture outcome, the dashboard highlights the words that the replay counted in a completed trial from each condition. Read the surrounding sentence to determine whether the answer changed. A different first name can introduce a denial of that person’s involvement.

When a replay withholds one entire passage, the dashboard names the document and gives its original byte range. It verifies that removing exactly those bytes accounts for the whole edit. Compare the replies against the question. A replay can change the film a reply names and still leave the requested actor unidentified.

### Did a source reach the rendered prompt?

With a compatible provider, the optional render-only adapter measures what happens when one field is removed from a captured request. It renders the original twice, changes a separate user message as a positive control, then removes the selected field. A matching repeat and a responsive control let the sidecar report whether that omission changed the rendered UTF-8 bytes. The receipt records hashes and byte counts. This test measures delivery at the renderer boundary. Answer sensitivity requires separate inference trials.

```sh
a2context review-render-text workspace.sqlite WORKFLOW local-renderer 36 -- \
  python3 examples/runners/ollama_render.py --origin http://127.0.0.1:11434
```

The example adapter requires a local Ollama 0.40.17 server and the exact installed model used for the capture. The command reserves four renders per selected field against the supplied budget.
