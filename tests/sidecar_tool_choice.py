"""A tool-choice comparison needs both a request contract and a complete response."""
import json
import sqlite3
import subprocess
import sys
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from check_sidecar import attrs, export, get, send_traces, server

TEXT = {"type":"text","content":"A plain answer"}
CALL = {"type":"tool_call","name":"lookup","id":"call-1","arguments":{}}
NAMED = {"type":"function","function":{"name":"count"}}


def sample(choice, parts, reason, *, choices=1, n=1, refusal=None, catalog=("lookup", "count"), request=True,
           modalities=None, parallel=None):
    trace = uuid4().hex
    body = {"messages":[], "n":n,"tool_choice":choice,"tools":[
        {"type":"function","function":{"name":name,"parameters":{"type":"object"}}} for name in catalog]}
    if modalities is not None:
        body["modalities"] = modalities
    if parallel is not None:
        body["parallel_tool_calls"] = parallel
    output = {"role":"assistant","finish_reason":reason}
    if parts is not None:
        output["parts"] = parts
    if refusal:
        output["refusal"] = refusal
    fields = {"gen_ai.operation.name":"chat", "gen_ai.conversation.id":trace,
              "gen_ai.request.model":"fixture","gen_ai.output.messages":json.dumps([output]*choices)}
    if request:
        fields["a2context.request.body"] = json.dumps(body)
    return {"traceId":trace,"spanId":uuid4().hex[:16],"name":"chat",
            "startTimeUnixNano":str(time.time_ns()),"endTimeUnixNano":str(time.time_ns()),"attributes":attrs(fields)}


def verify(binary, browser=False):
    valid = sample("required",[TEXT],"stop")
    with TemporaryDirectory() as tmp:
        db = Path(tmp)/"open.sqlite"
        with server(binary,db,"--capture-content") as base:
            send_traces(base, export(valid))
            send_traces(base, export(valid))
            card, = get(base,"findings",kind="tool_choice")["rows"]
            d = card["evidence"]["detail"]
            assert card["occurrences"] == 1 and card["evidence"]["call_id"] == valid["spanId"]
            assert d["output_evidence"]["part_index"] == 0 and d["finish"]["evidence"]["message_index"] == 0
            assert d["request_evidence"]["field"] == "a2context.request.body" and d["finish"]["reason"] == "stop"
            if browser:
                subprocess.run(["node",ROOT/"tests/tool-choice-browser.mjs",base,card["evidence"]["trace_id"],valid["spanId"]],check=True)
            good = [sample("required",[CALL],"tool_calls"), sample("auto",[TEXT],"stop"),sample("none",[TEXT],"stop"),
                    sample(NAMED,[{**CALL,"name":"count"}],"tool_calls")]
            partial = [sample("required",[TEXT],r) for r in (None,"length","content_filter","tool_calls","tool_call")]
            partial += [sample("required",[TEXT],"stop",**options) for options in
                        ({"choices":2},{"n":2},{"refusal":"declined"},{"catalog":()},{"catalog":("x","x")},{"request":False})]
            partial.extend([sample("required",[TEXT,{"type":"other"}],"stop"),sample(NAMED,[CALL],"tool_calls",catalog=("lookup",))])
            send_traces(base, export(*good,*partial))
            assert get(base,"findings",kind="tool_choice")["rows"] == [card]
            send_traces(base,export(sample("none",[CALL],"tool_call"),sample(NAMED,[TEXT,CALL],"tool_calls"),
                                    sample(NAMED,[TEXT],"stop"),sample("required",[TEXT],"stop")))
            rows = get(base,"findings",kind="tool_choice")["rows"]
            assert sorted(r["occurrences"] for r in rows) == [1,1,1,2]
            (forbidden_call,) = [row for row in rows if row["evidence"]["detail"]["choice"]=="none"]
            assert forbidden_call["evidence"]["detail"]["finish"]["reason"] == "tool_calls"
            assert any(f["signal"]=="tool_choice" for f in get(base,"factors")["rows"])
        with sqlite3.connect(db) as conn:
            conn.execute("PRAGMA user_version=77")
            conn.execute("DELETE FROM observations WHERE kind='tool_choice'")
        with server(binary,db,"--capture-content") as base:
            assert get(base,"findings",kind="tool_choice")["rows"] == rows
        with server(binary,Path(tmp)/"redacted.sqlite") as base:
            send_traces(base,export(valid))
            assert not get(base,"findings",kind="tool_choice")["rows"]


def verify_parallel(binary, browser=False):
    second = {**CALL, "name": "count", "id": "call-2"}
    proposals = [CALL, second]
    valid = sample("auto", proposals, "tool_calls", parallel=False)
    controls = [
        sample("auto", proposals, "tool_calls", parallel=True),
        sample("auto", proposals, "tool_calls"),
        sample("auto", proposals, "tool_calls", parallel="false"),
        sample("auto", [CALL], "tool_calls", parallel=False),
        sample("auto", proposals, "length", parallel=False),
        sample("auto", proposals, "tool_calls", parallel=False, n=2),
        sample("auto", proposals, "tool_calls", parallel=False, choices=2),
        sample("auto", [CALL, {**second, "id": CALL["id"]}], "tool_calls", parallel=False),
    ]
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "parallel.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(valid, *controls))
            send_traces(base, export(valid))
            row, = get(base, "findings", kind="tool_choice")["rows"]
            detail = row["evidence"]["detail"]
            assert row["occurrences"] == 1 and detail["proposal_count"] == 2
            assert detail["choice"] is False and detail["request_pointer"] == "/parallel_tool_calls"
            assert [(p["invocation"], p["evidence"]["part_index"]) for p in detail["proposals"]] == [
                ("call-1", 0), ("call-2", 1)]
            if browser:
                subprocess.run(["node", ROOT / "tests/tool-choice-browser.mjs", base,
                                row["evidence"]["trace_id"], valid["spanId"], "parallel"], check=True)
        with sqlite3.connect(db) as conn:
            conn.execute("PRAGMA user_version=94")
            conn.execute("DELETE FROM observations WHERE kind='tool_choice'")
        with server(binary, db, "--capture-content") as base:
            assert get(base, "findings", kind="tool_choice")["rows"] == [row]
        with server(binary, Path(tmp) / "redacted.sqlite") as base:
            send_traces(base, export(valid))
            assert not get(base, "findings", kind="tool_choice")["rows"]


def verify_empty(binary):
    empty = [{"type":"text","content":"  "}]
    valid = sample("auto",[],"stop",catalog=())
    with TemporaryDirectory() as tmp:
        db = Path(tmp)/"empty.sqlite"
        with server(binary,db,"--capture-content") as base:
            send_traces(base,export(valid))
            send_traces(base,export(valid))
            details, = get(base,"findings",kind="empty_completion")["rows"]
            assert details["occurrences"] == 1
            evidence = details["evidence"]["detail"]
            assert evidence["finish"]["reason"] == "stop"
            assert evidence["finish"]["evidence"] == {"span_id":valid["spanId"],"field":"gen_ai.output.messages",
                                                       "message_index":0,"part_index":None}
            assert evidence["request_evidence"]["span_id"] == valid["spanId"]
            skipped = [sample("auto",contents,"stop") for contents in ([TEXT], [CALL], None, [{"type":"audio"}])]
            skipped += [sample("auto",empty,reason) for reason in (None,"length","content_filter")]
            skipped += [sample("auto",empty,"stop",**options) for options in (
                {"choices":2},{"n":2},{"refusal":"declined"},{"request":False},{"modalities":["text","audio"]})]
            send_traces(base,export(*skipped))
            assert get(base,"findings",kind="empty_completion")["rows"] == [details]
        for version in (86,91):
            with sqlite3.connect(db) as conn:
                conn.execute(f"PRAGMA user_version={version}")
                conn.execute("DELETE FROM observations WHERE kind='empty_completion'")
                conn.execute("UPDATE traces SET run=json_remove(run,'$.calls[0].completed_choice') WHERE id=?",
                             ("otlp:"+valid["traceId"],))
            with server(binary,db,"--capture-content") as base:
                assert get(base,"findings",kind="empty_completion")["rows"] == [details]
        with server(binary,db,"--capture-content") as base:
            send_traces(base,export(sample("auto",empty,"stop",catalog=())))
            unchanged,=get(base,"findings",kind="empty_completion")["rows"]
            assert unchanged["occurrences"] == 2
        with server(binary,Path(tmp)/"redacted.sqlite") as base:
            send_traces(base,export(valid))
            assert not get(base,"findings",kind="empty_completion")["rows"]


def verify_empty_continuation(binary, browser=False):
    def pair(next_parts, next_finish, *, same_parent=True, same_history=True, overlap=False):
        first = sample("auto", [], "stop")
        second = sample("auto", next_parts, next_finish)
        now = time.time_ns()
        parent = uuid4().hex[:16]
        trace = first["traceId"]
        history = [{"role": "user", "content": "Find the record"}]
        appended = [{"role": "assistant", "content": [{"type": "text", "text": ""}]},
                    {"role": "user", "content": "Send another request"}]
        second_history = history if same_history else [{"role": "user", "content": "Different request"}]
        for span, owner, start, messages in (
            (first, parent, now, history),
            (second, parent if same_parent else uuid4().hex[:16], now + (5 if overlap else 20),
             [*second_history, *appended]),
        ):
            span.update(traceId=trace, parentSpanId=owner, startTimeUnixNano=str(start), endTimeUnixNano=str(start + 10))
            for item in span["attributes"]:
                if item["key"] == "gen_ai.conversation.id":
                    item["value"]["stringValue"] = trace
                if item["key"] == "a2context.request.body":
                    request = json.loads(item["value"]["stringValue"])
                    item["value"]["stringValue"] = json.dumps({**request, "messages": messages})
        return first, second

    blank, continued = pair([CALL], "tool_calls")
    repeat, repeated = pair([], "stop")
    controls = [pair([CALL], "tool_calls", **options) for options in (
        {"same_parent": False}, {"same_history": False}, {"overlap": True},
    )]
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "continuation.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(blank))
            original, = get(base, "findings", kind="empty_completion")["rows"]
            assert "continuation" not in original["evidence"]["detail"]
            send_traces(base, export(continued))
            upgraded, = get(base, "findings", kind="empty_completion")["rows"]
            assert upgraded["id"] == original["id"] and upgraded["occurrences"] == 1
            detail = upgraded["evidence"]["detail"]["continuation"]
            assert detail["call"] == detail["request_evidence"]["span_id"] == continued["spanId"]
            assert detail["request_pointer"] == "/messages/1"
            assert detail["outcome"] == "tool_proposal" and detail["output_evidence"]["part_index"] == 0
            assert upgraded["action"]["title"] == "Compare the empty reply with the next model call"
            if browser:
                subprocess.run(["node", ROOT / "tests/tool-choice-browser.mjs", base, upgraded["evidence"]["trace_id"],
                                blank["spanId"], "empty-continuation", continued["spanId"]], check=True)
            send_traces(base, export(*[span for tup in controls for span in tup], repeated, repeat))
            evidence = {row["call"]: row["detail"].get("continuation")
                        for row in get(base, "occurrences", group=upgraded["id"])["rows"]}
            assert evidence[blank["spanId"]] == detail
            assert evidence[repeat["spanId"]]["outcome"] == "empty"
            assert evidence[repeat["spanId"]]["finish"]["evidence"]["span_id"] == repeated["spanId"]
            assert evidence[repeated["spanId"]] is None
            assert all(evidence[first["spanId"]] is None for first, _ in controls)
        with sqlite3.connect(db) as conn:
            conn.execute("PRAGMA user_version=108")
            conn.execute("UPDATE observations SET detail=json_remove(detail,'$.continuation') WHERE kind='empty_completion'")
        with server(binary, db, "--capture-content") as base:
            restored = {row["call"]: row["detail"].get("continuation")
                        for row in get(base, "occurrences", group=upgraded["id"])["rows"]}
            assert restored == evidence


def verify_inference_error(binary):
    def span(fields, code):
        event = sample("auto", None, None, request=False)
        event["attributes"] = attrs(fields)
        event["status"] = {"code": code, "message": "private provider message"}
        return event

    error = {"gen_ai.operation.name": "chat", "gen_ai.request.model": "fixture"}
    failure = span(error, 2)
    openinference = span({"openinference.span.kind": "LLM", "llm.model_name": "fixture"}, "STATUS_CODE_ERROR")
    success = span(error, 1)
    nested = span({"openinference.span.kind": "CHAIN"}, 2)
    answered = span({**error, "gen_ai.output.messages": json.dumps([
        {"role": "assistant", "finish_reason": "stop", "parts": [TEXT]}])}, 2)
    with TemporaryDirectory() as tmp:
        for capture, expected in (((), {failure["spanId"], openinference["spanId"], answered["spanId"]}),
                                  (("--capture-content",), {failure["spanId"], openinference["spanId"]})):
            db = Path(tmp) / ("content.sqlite" if capture else "redacted.sqlite")
            with server(binary, db, *capture) as base:
                send_traces(base, export(failure, openinference, success, nested, answered))
                send_traces(base, export(failure))
                cards = get(base, "findings", kind="inference_error")["rows"]
                captured = set()
                for card in cards:
                    evidence = card["evidence"]
                    assert evidence["detail"]["status_evidence"] == {
                        "span_id": evidence["call_id"], "field": "status.code", "message_index": None, "part_index": None,
                    }
                    for row in get(base, "occurrences", group=card["id"])["rows"]:
                        captured.add(row["call"])
                assert captured == expected
                assert "private provider message" not in json.dumps(cards)
            with server(binary, db, *capture) as base:
                assert get(base, "findings", kind="inference_error")["rows"] == cards


def verify_output_limit(binary):
    field = "gen_ai.response.finish_reasons"

    def finish(message_reason, reasons=None):
        event = sample("auto", [TEXT], message_reason)
        if reasons is not None:
            event["attributes"].append({"key": field, "value": {"arrayValue": {
                "values": [{"stringValue": reason} for reason in reasons],
            }}})
        return event

    standard = finish("stop", ["stop", "length", "other finish reason kept out of metadata", "length"])
    nested = finish("length")
    normal = finish("stop", ["stop"])
    reported_normal = finish("length", ["stop"])
    with TemporaryDirectory() as tmp:
        for capture in (False, True):
            db = Path(tmp) / ("length-content.sqlite" if capture else "length-redacted.sqlite")
            flags = ("--capture-content",) if capture else ()
            with server(binary, db, *flags) as base:
                send_traces(base, export(standard, nested, normal, reported_normal))
                send_traces(base, export(standard))
                card, = get(base, "findings", kind="output_limit")["rows"]
                rows = get(base, "occurrences", group=card["id"])["rows"]
                observed = {row["call"]: [(e["span_id"], e["field"], e["message_index"]) for e in
                                          row["detail"]["finish_evidence"]] for row in rows}
                expected = {standard["spanId"]: [(standard["spanId"], field, i) for i in (1, 3)]}
                if capture:
                    expected[nested["spanId"]] = [(nested["spanId"], "gen_ai.output.messages", 0)]
                assert observed == expected
            with sqlite3.connect(db) as conn:
                if capture:
                    conn.execute("PRAGMA user_version=95")
                    conn.execute("DELETE FROM observations WHERE kind='output_limit'")
                else:
                    raw = conn.execute("SELECT raw FROM traces WHERE id=?", ("otlp:" + standard["traceId"],)).fetchone()[0]
                    assert "other finish reason" not in raw and TEXT["content"] not in raw
            with server(binary, db, *flags) as base:
                assert get(base, "findings", kind="output_limit")["rows"] == [card]


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    verify(binary, "--browser" in sys.argv)
    verify_parallel(binary, "--browser" in sys.argv)
    verify_empty(binary)
    verify_empty_continuation(binary, "--browser" in sys.argv)
    verify_inference_error(binary)
    verify_output_limit(binary)
