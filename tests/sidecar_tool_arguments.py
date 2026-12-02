"""Check proposal-to-execution argument receipts through normal OTLP ingestion."""

from pathlib import Path
import json
import sqlite3
import sys
from tempfile import TemporaryDirectory
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import attrs, export, get, send_traces, server


PROPOSAL = "1111111111111111"
EXECUTION = "2222222222222222"
TOOL = "lookup_inventory"


def pair(trace, before, after, *, different_conversation=False, early=False, invocation="invocation"):
    now = time.time_ns()
    trace = f"{trace:032x}"
    outcome = [{"role": "assistant", "parts": [
        {"type": "tool_call", "name": TOOL, "id": invocation, "arguments": before},
    ]}]
    proposal = dict(traceId=trace, spanId=PROPOSAL, name="chat", startTimeUnixNano=str(now),
                    endTimeUnixNano=str(now + 20), attributes=attrs({
                        "gen_ai.operation.name": "chat", "gen_ai.conversation.id": "one",
                        "gen_ai.output.messages": json.dumps(outcome),
                    }))
    execution = dict(traceId=trace, spanId=EXECUTION, name=TOOL,
                     startTimeUnixNano=str(now + (10 if early else 21)), endTimeUnixNano=str(now + 40),
                     attributes=attrs({"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": TOOL,
                                       "gen_ai.tool.call.id": "invocation",
                                       "gen_ai.conversation.id": "other" if different_conversation else "one"}))
    if after is not None:
        execution["attributes"].append(dict(key="gen_ai.tool.call.arguments", value=after))
    return proposal, execution


def row(base, proposal):
    snapshot = get(base, "trace", id="otlp:" + proposal["traceId"], call=PROPOSAL)
    report, = snapshot["tool_argument_handoffs"]
    return report


def check(binary):
    initial, late = pair(1, {'a/b': 'expected', 'keep': True}, {'stringValue': '{"a/b":"different","keep":true}'})
    unchanged = pair(2, '{"b":1,"a":null}', {'kvlistValue': {'values': [
        {'key': 'a', 'value': {}}, {'key': 'b', 'value': {'intValue': '1'}},
    ]}})
    missing = pair(3, {'a': 1}, None)
    ambiguous = pair(4, {'a': 1}, {'stringValue': '{"a":2}'})
    unrelated = pair(5, {'a': 1}, {'stringValue': '{"a":2}'}, different_conversation=True)
    malformed = pair(6, {'a': {}}, {'stringValue': '{"a":{"sub":1,"sub":2}}'})
    wrong_order = pair(7, {'a': 1}, {'stringValue': '{"a":2}'}, early=True)
    no_invocation = pair(8, {'a': 1}, {'stringValue': '{"a":2}'}, invocation=None)
    duplicate = dict(ambiguous[1], spanId="3333333333333333")
    with TemporaryDirectory() as folder:
        dbfile = Path(folder) / "arguments.sqlite"
        with server(binary, dbfile, "--capture-content") as base:
            send_traces(base, export(initial))
            assert row(base, initial)["status"] == "execution_unobserved"
            send_traces(base, export(late))
            handoff = row(base, initial)
            assert handoff == {
                "tool": TOOL, "invocation": "invocation", "status": "changed", "changed_fields": ["/a~1b"],
                "execution_call": EXECUTION,
                "proposal": {"span_id": PROPOSAL, "field": "gen_ai.output.messages", "message_index": 0, "part_index": 0},
                "execution": {"span_id": EXECUTION, "field": "gen_ai.tool.call.arguments", "message_index": None, "part_index": None},
            }, handoff
            send_traces(base, export(late))
            assert row(base, initial) == handoff
            recent = get(base, "trace", id="otlp:" + initial["traceId"], tool_arguments="recent")
            assert recent["tool_argument_handoffs"] == [handoff]
            send_traces(base, export(*unchanged, *missing, *ambiguous, duplicate, *unrelated, *malformed,
                                     *wrong_order, *no_invocation))
            for spans, expected in [(unchanged, "matched"), (missing, "arguments_unavailable"),
                                    (ambiguous, "ambiguous_link"), (unrelated, "execution_unobserved"),
                                    (malformed, "arguments_unavailable"), (wrong_order, "ambiguous_link"),
                                    (no_invocation, "invocation_unobserved")]:
                observed = row(base, spans[0])
                assert observed["status"] == expected and observed["changed_fields"] == [], observed
        with sqlite3.connect(dbfile) as db:
            db.execute("UPDATE traces SET run=json_remove(run, '$.calls[1].executed_tool_arguments') WHERE id=?",
                       ("otlp:" + initial["traceId"],))
            db.execute("PRAGMA user_version=83")
        with server(binary, dbfile, "--capture-content") as base:
            assert row(base, initial) == handoff
        redacted = Path(folder) / "redacted.sqlite"
        with server(binary, redacted) as base:
            send_traces(base, export(initial, late))
            capture = get(base, "trace", id="otlp:" + initial["traceId"], call=PROPOSAL)
            assert capture["tool_argument_handoffs"] == []
            assert all("executed_tool_arguments" not in call for call in capture["trace"]["calls"])
        with sqlite3.connect(redacted) as db:
            raw, = db.execute("SELECT raw FROM traces").fetchone()
            assert "gen_ai.tool.call.arguments" not in raw and 'different' not in raw
    print("Verified argument receipts, late spans, ambiguous joins, migration and metadata-only capture.")


def binding_receipts(binary):
    def captured(n, binding, *, changed=False, failed=False):
        proposal, execution = pair(n, {"limit": 2, "region": "west"}, {
            "stringValue": json.dumps({"limit": 3 if changed else 2, "region": "west"})})
        execution["attributes"] += attrs({"a2context.tool.binding": json.dumps(binding)})
        if failed:
            execution["status"] = {"code": 2}
        return proposal, execution

    binding = {"version": 1, "received": ["limit"], "ignored": ["region"]}
    valid = captured(21, binding)
    with TemporaryDirectory() as folder:
        db = Path(folder) / "bindings.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(*valid))
            report = row(base, valid[0])["binding"]
            assert report["received"] == ["limit"] and report["ignored"] == ["region"]
            assert report["evidence"]["span_id"] == EXECUTION
            assert report["evidence"]["field"] == "a2context.tool.binding"
            for i, values in enumerate([
                {"binding": {**binding, "ignored": []}},
                {"binding": {**binding, "ignored": ["other"]}},
                {"binding": {**binding, "received": ["limit", "region"]}},
                {"binding": {**binding, "version": 2}},
                {"binding": binding, "changed": True},
                {"binding": binding, "failed": True},
            ], 22):
                proposal, execution = captured(i, **values)
                send_traces(base, export(proposal, execution))
                assert "binding" not in row(base, proposal), values
            accepted = captured(28, {**binding, "received": ["limit", "region"], "ignored": []})
            send_traces(base, export(*accepted))
            assert row(base, accepted[0])["binding"]["ignored"] == []
        with server(binary, db, "--capture-content") as base:
            assert row(base, valid[0])["binding"] == report
        redacted = Path(folder) / "redacted.sqlite"
        with server(binary, redacted) as base:
            send_traces(base, export(*valid))
            snapshot = get(base, "trace", id="otlp:" + valid[0]["traceId"], call=PROPOSAL)
            assert all("tool_binding" not in call for call in snapshot["trace"]["calls"])
        with sqlite3.connect(redacted) as connection:
            raw, = connection.execute("SELECT raw FROM traces").fetchone()
            assert "a2context.tool.binding" not in raw
    print("Verified complete tool binding receipts, abstention, restart and redaction.")


def rendered_results(binary):
    payload = "{\"message\":\"Café inventory was returned\"}"
    history = {"role":"assistant","content":[{"type":"text","text":f"[{{'id': 'invocation', 'name': '{TOOL}'}}]"}]}
    response = {"role":"user","content":[{"type":"text","text":"Observation ☕\n"+payload}]}
    with TemporaryDirectory() as folder, server(binary, Path(folder)/"rendered.sqlite", "--capture-content") as base:
        for n, (messages, scope, expect) in enumerate([
            ([history,response],False,True),
            ([history,{"role":"user","content":"Observation\n"+payload}],False,True),
            ([history,history,response],False,False),
            ([history,{"role":"user","content":payload+"\n"+payload}],False,False),
            ([history,{"role":"tool","tool_call_id":"invocation","content":payload}],False,False),
            ([history,response],True,False),
            ([response],False,False),
        ],101):
            proposal, execution=pair(n,{"key":"value"},None,different_conversation=scope)
            execution["attributes"]+=attrs({"gen_ai.tool.call.result":payload})
            inputs = [{"role":message["role"], "parts":message["content"] if isinstance(message["content"],list)
                       else [{"type":"text", "content":message["content"]}]} for message in messages]
            if n == 102:
                inputs[1]["parts"][0] = {"type":"text", "content":"Different export contents"}
            after=dict(traceId=proposal["traceId"],spanId="4444444444444444",name="chat",
                       startTimeUnixNano=str(int(execution["endTimeUnixNano"])+10),
                       endTimeUnixNano=str(int(execution["endTimeUnixNano"])+20),attributes=attrs({
                       "gen_ai.operation.name":"chat","gen_ai.conversation.id":"one",
                       "gen_ai.input.messages":json.dumps(inputs),
                       "a2context.request.body":json.dumps({"messages":messages}),
            }))
            send_traces(base,export(proposal,execution,after))
            trace = "otlp:"+proposal["traceId"]
            results=get(base,"trace",id=trace,call=after["spanId"])["rendered_tool_results"]
            assert get(base,"trace",id=trace,rendered_results="recent")["rendered_tool_results"] == results
            assert bool(results) == expect,results
            if expect:
                result,=results
                assert result["call"]==after["spanId"]
                assert result.get("received_context")==("input:1:0" if n==101 else None)
                assert result["invocation"]=="invocation" and result["execution"]==EXECUTION
                assert result["history"]["pointer"]=="/messages/0/content/0/text"
                loc=result["received"]
                text=messages[1]["content"]
                if isinstance(text,list): text=text[0]["text"]
                low,high=loc["bytes"]
                assert text.encode()[low:high].decode()==payload
        assert get(base,"tool-reference-score")["clear"] == 0
    print("Verified rendered tool results, exact text ranges, and ambiguous histories.")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    check(binary)
    binding_receipts(binary)
    rendered_results(binary)
