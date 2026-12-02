"""Keep terminal dispatch denials separate from tool execution and recovery."""

import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory
import time
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import attrs, export, get, send_traces, server


MARKER = "a2context.tool_dispatch.limit"
ANSWER = "The lookup could not be completed."


def session(*, declare=True, executed=False, later=False, wrong_tool=False, wrong_reply=False, duplicate=False):
    trace = uuid4().hex
    now = time.time_ns()
    root_id = "0000000000000001"
    proposal = {"id": "call-1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}
    user = {"role": "user", "content": "Find the account total."}
    messages = [user, {"role": "assistant", "tool_calls": [proposal]},
                {"role": "tool", "tool_call_id": "call-1", "content": "Tool dispatch was declined."}]

    def span(number, begin, end, fields):
        node = {"traceId": trace, "spanId": f"{number:016x}", "startTimeUnixNano": str(now+begin),
                "endTimeUnixNano": str(now+end), "attributes": attrs(fields)}
        if number != 1:
            node["parentSpanId"] = root_id
        return node

    def model(number, begin, end, context, parts, finish):
        return span(number, begin, end, {
            "gen_ai.operation.name": "chat", "gen_ai.request.model": "test",
            "a2context.request.body": json.dumps({"messages": context}),
            "gen_ai.output.messages": json.dumps([{"role": "assistant", "parts": parts, "finish_reason": finish}]),
        })

    root = {"a2context.application.task": user["content"],
            "a2context.application.response": "Café status\n" + ("Unexpected reply." if wrong_reply else ANSWER)}
    if declare:
        item = {"invocation": "call-1", "tool": "other" if wrong_tool else "lookup"}
        root[MARKER] = json.dumps([item, item] if duplicate else [item])
    proposed = {"type": "tool_call", "name": "lookup", "id": "call-1", "arguments": {}}
    recorded = [span(1, 0, 100, root),
                model(2, 10, 20, [user], [proposed], "tool_calls"),
                model(4, 50, 60, messages, [{"type": "text", "content": ANSWER}], "stop")]
    if executed:
        recorded.append(span(3, 30, 40, {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "lookup",
                                         "gen_ai.tool.call.id": "call-1", "gen_ai.tool.call.result": "42"}))
    if later:
        recorded.append(model(5, 70, 80, [user], [{"type": "text", "content": "The total is 42."}], "stop"))
    return recorded


def verify(binary):
    valid = session()
    control = [session(**options) for options in ({"declare": False}, {"executed": True}, {"later": True},
               {"wrong_tool": True}, {"wrong_reply": True}, {"duplicate": True})]
    with TemporaryDirectory() as folder:
        db = Path(folder) / "captured.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(*valid))
            send_traces(base, export(*valid, *(span for batch in control for span in batch)))
            card, = get(base, "findings", kind="tool_dispatch_limit")["rows"]
            assert card["occurrences"] == 1
            evidence = card["evidence"]
            detail = evidence["detail"]
            assert evidence["call_id"] == valid[-1]["spanId"]
            [declined] = detail["denials"]
            assert declined["invocation"] == "call-1" and declined["proposal_call"] == valid[1]["spanId"]
            assert declined["request_pointer"] == "/messages/2/content"
            assert detail["limit_evidence"]["field"] == MARKER
            reply = get(base, "trace", id=evidence["trace_id"], workflow_boundary="true")["workflow_boundary"]["response"]
            start, end = detail["reply_bytes"]
            assert reply["text"].encode()[start:end].decode() == ANSWER
        with sqlite3.connect(db) as saved:
            saved.execute("PRAGMA user_version=114")
            saved.execute("DELETE FROM observations WHERE kind='tool_dispatch_limit'")
        with server(binary, db, "--capture-content") as base:
            assert get(base, "findings", kind="tool_dispatch_limit")["rows"] == [card]
            late = session(executed=True)[-1]
            late["traceId"] = valid[0]["traceId"]
            start = int(valid[0]["startTimeUnixNano"])
            late.update(startTimeUnixNano=str(start+30), endTimeUnixNano=str(start+40))
            send_traces(base, export(late))
            assert not get(base, "findings", kind="tool_dispatch_limit")["rows"]
        with server(binary, Path(folder) / "redacted.sqlite") as base:
            send_traces(base, export(*valid))
            assert not get(base, "findings", kind="tool_dispatch_limit")["rows"]
    print("Verified denied dispatch, exact reply, recovery, duplicate and redaction controls.")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve())
