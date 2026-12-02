"""Verify recorded delivery coverage through OTLP and SQLite recovery."""
import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_arguments import EXECUTION, TOOL, attrs, export, get, pair, send_traces, server


PAYLOAD = "The warehouse returned four cartons."
RECEIPT = {"role": "tool", "tool_call_id": "invocation", "content": PAYLOAD}
RENDERED = [
    {"role": "assistant", "content": f"[{{'id': 'invocation', 'name': '{TOOL}'}}]"},
    {"role": "user", "content": "Observation\n" + PAYLOAD},
]


def build(n, request=None, *, delay=20, different_scope=False):
    proposal, tool = pair(n, {}, None, different_conversation=different_scope)
    tool["attributes"] += attrs({"gen_ai.tool.call.result": PAYLOAD})
    if request is None:
        return proposal, tool
    start = int(tool["endTimeUnixNano"]) + delay
    receipt = dict(traceId=tool["traceId"], spanId=f"{delay:016x}", name="chat",
                   startTimeUnixNano=str(start), endTimeUnixNano=str(start + 1),
                   attributes=attrs({"gen_ai.operation.name": "chat", "gen_ai.conversation.id": "one",
                                     "a2context.request.body": json.dumps(request)}))
    return proposal, tool, receipt


def check(binary, folder):
    native = {"messages": [RECEIPT]}
    unknown = {"messages": [{"role": "user", "content": "What happened?"}]}
    traces = [
        build(1, native),
        build(2, {"messages": RENDERED}),
        build(3),
        build(4, native, different_scope=True),
        build(5, {"messages": [RECEIPT, RECEIPT]}),
        build(6, {"input": [{"type": "function_call_output", "call_id": "invocation", "output": PAYLOAD}]}),
        build(7, {"messages": [{**RECEIPT, "content": "Changed"}]}),
    ]
    db = folder / "delivery.sqlite"
    with server(binary, db, "--capture-content") as base:
        def counts():
            return get(base, "tool-delivery-coverage", workflow="policy-workflow")

        assert counts()["execution_coverage_pct"] is None
        for spans in traces:
            send_traces(base, export(*spans))
        send_traces(base, export(*traces[0]))
        initial = counts()
        assert (initial["captured_traces"], initial["eligible_traces"], initial["fully_witnessed_traces"]) == (7, 5, 3)
        assert (initial["paired_executions"], initial["witnessed_executions"], initial["unresolved_executions"]) == (5, 3, 2)
        assert initial["executions_without_later_request"] == 2
        assert len(initial["examples"]) == 3
        assert get(base, "tool-delivery-coverage", workflow="other")["trace_coverage_pct"] is None
        trace_id = "otlp:" + traces[1][-1]["traceId"]
        result, = get(base, "trace", id=trace_id, call=traces[1][-1]["spanId"])["rendered_tool_results"]
        assert result["execution"] == EXECUTION
        assert any(row["trace"] == trace_id and row["call"] == result["call"] for row in initial["examples"])
        for n, pointer in ((0, "/messages/0/content"), (5, "/input/0/output")):
            call = traces[n][-1]
            data = get(base, "trace", id="otlp:" + call["traceId"], tool_results="recent")
            receipt, = data["native_tool_results"]
            assert receipt["call"] == call["spanId"] and receipt["execution"] == EXECUTION
            assert receipt["request_evidence"]["field"] == "a2context.request.body"
            assert receipt["received"]["pointer"] == pointer
        for n in (4, 6):
            call = traces[n][-1]
            assert not get(base, "trace", id="otlp:" + call["traceId"], call=call["spanId"])["native_tool_results"]

        # Earlier inferred requests can arrive after the later result was indexed.
        _, _, earlier = build(1, unknown, delay=10)
        start = int(traces[0][1]["endTimeUnixNano"]) + 10
        earlier.update(startTimeUnixNano=str(start), endTimeUnixNano=str(start + 1))
        send_traces(base, export(earlier))
        assert counts()["witnessed_executions"] == 2
        tie = dict(earlier, spanId="aaaaaaaaaaaaaaaa")
        send_traces(base, export(tie))
        final = counts()
        assert (final["paired_executions"], final["witnessed_executions"], final["unordered_executions"]) == (4, 2, 1)
    with sqlite3.connect(db) as storage:
        storage.execute("DROP TABLE tool_delivery_coverage")
        storage.execute("PRAGMA user_version=100")
    with server(binary, db, "--capture-content") as base:
        assert get(base, "tool-delivery-coverage", workflow="policy-workflow") == final
    with server(binary, folder / "redacted.sqlite") as base:
        send_traces(base, export(*traces[0]))
        redacted = get(base, "tool-delivery-coverage")
        assert (redacted["paired_executions"], redacted["witnessed_executions"], redacted["unresolved_executions"]) == (1, 0, 1)
        assert not get(base, "trace", id="otlp:" + traces[0][-1]["traceId"], tool_results="recent")["native_tool_results"]


if __name__ == "__main__":
    with TemporaryDirectory() as temp:
        check(Path(sys.argv[1]).resolve(), Path(temp))
    print("Verified recorded tool delivery, redaction, late spans, and index recovery.")
