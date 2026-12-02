# A2Context guide

## Check the advertised tools before inference

Use `a2context preflight` with an assembled request. Capture named sources at the point where the application builds the model input. Link each declaration to its actual JSON pointer and, for a substring, its UTF-8 byte range.

## Import LangSmith traces

Export runs as JSON or JSONL, then normalize them into a file the CLI can inspect. Try the command with the synthetic fixture first.

```sh
cargo run --locked -- import-langsmith fixtures/langsmith.json /tmp/returns-evidence.json
```

## Try a decision replay

For a recorded chat request with multipart user content, replay planning can target an exact text part, such as `/messages/1/content/0/text`. The planner verifies the original span and field before applying the replacement. Other parts of the message stay intact.

From the repository root, run the synthetic returns fixture with its deterministic runner.

```sh
cargo run --locked -- replay fixtures/support.json fixtures/replay-case.json /tmp/returns-report.json -- python3 scripts/replay_synthetic.py
```

Inspect the baseline and the variants. Each trial records which declared outcome the runner produced. Request and source identity are needed to compare effects across runs.

A replay can measure whether a source edit changes a phrase in the answer. A case with `"match_rule": {"kind":"text_presence","pattern":"(?i)refund","first_words":90}` checks the first 90 whitespace-separated words, joined with single spaces. Omit `first_words` to search the original full text. A completed text reply has a present or absent result. The match count reports how many trials agree with the recorded reply on that result. A non-text outcome for the same decision is unscored. Failed trials are counted separately.

Use `"match_rule": {"kind":"tool_count"}` to compare the number of proposals in a completed chat response. A text response counts as zero. A tool batch counts each proposal, including repeated tool names. The recorded response needs a completion receipt, so a partial capture cannot serve as the baseline. The bundled chat runner records batches as `{"kind":"tool_calls","label":"Tool proposals","outcome":[{"name":"…","arguments":{}}]}` with at least two entries in provider order. It keeps the existing single-proposal format and dispatches no tools. The count measures selection behavior. Use the recorded arguments to inspect what the model proposed.

[Connect a workflow](getting-started.md) · [Rust API](rust-api.md) · [Data contracts](../schema)
