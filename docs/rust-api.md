# Rust package guide

The `a2context` crate exposes normalized runs, importers, source declarations, preflight checks, replay and activation reports. Use the CLI to try a fixture before adding an adapter.

```sh
cargo doc --locked --no-deps --open
cargo run --locked -- preflight examples/exchange-approval/pending.json
```

The crate documentation includes examples checked by Rust's documentation tests. [JSON contracts](../schema) · [Workflow integration](getting-started.md)

Call `a2context::tool_contract::check_numeric_mappings` between proposal and dispatch to check a numeric argument against labels in the tool definition. The result includes assessment coverage and the source ranges for each disagreement. The same check can run over captured calls in the sidecar. [Numeric argument checks](sidecar.md#check-a-proposed-numeric-filter)

Call `a2context::tool_arguments::handoffs` with a recorded run and its proposal call to compare arguments with the paired execution. The result includes each capture location, changed JSON pointers, or the reason the comparison was unassessable. [Tool argument capture](sidecar.md#compare-proposed-and-executed-tool-arguments)

Call `a2context::sqlite_proposal::check(&request, sql, &sources)` to prepare a proposed SELECT against table definitions in the original request. Each `Source` identifies its format, exact request fragment and digest. Match on `Assessment` to distinguish a column error, successful preparation and an unassessed proposal. If `Report::spelling_alternative` is present, its query compiled using the named column in the source at `source_index`. [SQLite proposal checks](sidecar.md#check-a-proposed-sqlite-query)

Use `a2context::replay::retrieval_order::plan(run, call)` to build a replay that reverses a bound block of retrieved documents. It returns the request, document IDs and original byte ranges together with a standard replay case. [Running a budgeted comparison](sidecar.md#find-answers-that-change-when-the-same-records-move)

### Replaying matched sampling rounds

Use `replay::execute_rounds` when a runner needs a seed or configuration per round. Its callback receives the request and a zero-based round index. Every condition in a round receives the same index, even if an earlier trial failed. `replay::check_baseline_rounds` uses the same numbering for an unchanged request. The CLI exposes that index to subprocesses as `A2CONTEXT_SAMPLE_INDEX` in both forms of `a2context replay`.

For the example chat runner, pass one value per round, such as `--seeds 11 37 71` for a case with three samples. The runner applies the seed before calling the provider. Record the seed list, model and settings with the experiment. Provider support determines how reproducible each reply will be. [Chat runner](../examples/runners/chat_completion.py)
