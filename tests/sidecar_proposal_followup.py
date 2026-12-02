"""Verify later proposals and execution links as OTLP spans arrive and the store reopens."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import CLOCK, attrs, export, get, send, send_traces, server

TRACE = "a" * 32
SCHEMA = {"type":"object","required":["item"],"properties":{"item":{"type":"string"}}}
SECRET = "value-that-must-stay-out-of-the-finding"


def span(number, start, fields, trace=TRACE):
    return {"traceId":trace, "spanId":f"{number:016x}", "name":"fixture",
            "startTimeUnixNano":str((CLOCK+start)*10**9),
            "endTimeUnixNano":str((CLOCK+start+1)*10**9), "attributes":attrs(fields)}


def proposal(number, start, args, invocation, schema=SCHEMA, trace=TRACE):
    tool = {"type":"function", "name":"lookup", "parameters":schema}
    part = {"type":"tool_call", "name":"lookup", "arguments":args, "id":invocation}
    return span(number, start, {"gen_ai.operation.name":"chat",
        "gen_ai.tool.definitions":json.dumps([tool]),
        "gen_ai.output.messages":json.dumps([{"role":"assistant", "parts":[part]}])}, trace)


def execution(number, start, status, *, invocation="second", args=None, trace=TRACE):
    item = span(number, start, {"gen_ai.operation.name":"execute_tool",
        "gen_ai.tool.name":"lookup", "gen_ai.tool.call.id":invocation, "gen_ai.tool.call.result":"returned",
        **({"gen_ai.tool.call.arguments":json.dumps(args)} if args is not None else {})}, trace)
    item["status"] = {"code":status}
    return item


def finding(base):
    card, = get(base, "findings", kind="missing_tool_argument")["rows"]
    assert card["occurrences"] == 1 and SECRET not in json.dumps(card)
    return card["evidence"]["detail"]


def check(binary, browser=False):
    with TemporaryDirectory() as tmp:
        db = Path(tmp)/"followup.sqlite"
        flags = ("--capture-content","--retain-days","365")
        original = proposal(1, 0, {}, "first")
        later = proposal(8, 4, json.dumps({"item":SECRET}), "second")
        excluded = [
            proposal(2, 0, {"item":"overlap"}, "overlap"),
            proposal(3, 1, {"item":None}, "null"),
            proposal(4, 2, {"item":"__REDACTED__"}, "redacted"),
            proposal(5, 2, {"item":True}, "changed", dict(SCHEMA, title="v2")),
            proposal(6, 1, {"item":True}, "foreign", trace="b"*32),
        ]
        with server(binary, db, *flags) as base:
            send_traces(base, export(original, *excluded))
            assert "later_proposal" not in finding(base)
            send_traces(base, export(later))
            witness = finding(base)["later_proposal"]
            assert witness["call"] == later["spanId"] and witness["execution"] is None
            assert witness["proposal_evidence"]["span_id"] == witness["definition_evidence"]["span_id"] == later["spanId"]
            ok = execution(9, 5, 1)
            send_traces(base, export(ok))
            send_traces(base, export(original, later, ok))
            expected = finding(base)
            result = expected["later_proposal"]["execution"]
            assert result["call"] == result["status_evidence"]["span_id"] == ok["spanId"]
            assert result["status"] == "ok" and result["status_evidence"]["field"] == "status.code"
            if browser:
                subprocess.run(["node", Path(__file__).with_name("context-claims-browser.mjs"),
                                base, "", "", "policy-workflow"],check=True)
        with sqlite3.connect(db) as con:
            con.execute("UPDATE observations SET detail=json_remove(detail,'$.later_proposal') WHERE kind='missing_tool_argument'")
            con.execute("PRAGMA user_version=42")
        with server(binary, db, *flags) as base:
            assert finding(base) == expected
            # Over-budget exports are atomic even when a small valid update comes first.
            packed = {"gen_ai.operation.name":"chat", "gen_ai.tool.definitions":json.dumps([{"name":"a"}]*2049)}
            over = [span(i, i, packed, "c"*32) for i in range(20,29)]
            send(base, "/v1/traces", export(execution(10,10,2), *over), expected=413)
            assert finding(base) == expected
            send_traces(base, export(execution(10, 10, 2)))
            assert finding(base)["later_proposal"]["execution"] is None
        for label, code, status in [("unset",0,"unreported"),("error",2,"error")]:
            with server(binary, Path(tmp)/(label+".sqlite"), *flags) as base:
                send_traces(base, export(execution(9, 5, code), later, original))
                result = finding(base)["later_proposal"]["execution"]
                assert result["status"] == status
                assert bool(result["status_evidence"]) == (code==2)
                send_traces(base, export(proposal(10, 8, {"item":"another"}, "second")))
                assert finding(base)["later_proposal"]["execution"] is None
        with server(binary, Path(tmp)/"early.sqlite", *flags) as base:
            send_traces(base, export(original,later,execution(9,2,1)))
            assert finding(base)["later_proposal"]["execution"] is None


def check_linked_failure(binary, browser=False):
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "linked.sqlite"
        flags = ("--capture-content", "--retain-days", "365")
        original = proposal(1, 0, {}, "first")
        failed = execution(2, 2, 2, invocation="first", args={})
        unrelated = execution(3, 3, 2, invocation="other", args={})
        with server(binary, db, *flags) as base:
            send_traces(base, export(original))
            assert "linked_failure" not in finding(base)
            send_traces(base, export(failed))
            [combined] = get(base, "findings")["rows"]
            assert combined["kind"] == "missing_tool_argument" and combined["occurrences"] == 1
            detail = combined["evidence"]["detail"]["linked_failure"]
            assert detail["call"] == detail["status_evidence"]["span_id"] == failed["spanId"]
            assert detail["invocation"] == "first"
            assert detail["executed_arguments"]["field"] == "gen_ai.tool.call.arguments"
            [original_error] = get(base, "findings", kind="tool_error")["rows"]
            assert get(base, "findings", group=original_error["id"])["rows"] == [original_error]
            if browser:
                subprocess.run(["node", Path(__file__).with_name("context-claims-browser.mjs"),
                                base, "", "", "policy-workflow"], check=True)
            send_traces(base, export(failed, unrelated))
            cards = {c["kind"]: c for c in get(base, "findings")["rows"]}
            assert cards["missing_tool_argument"] == combined
            assert cards["tool_error"]["occurrences"] == 1
            assert cards["tool_error"]["evidence"]["call_id"] == unrelated["spanId"]
        with sqlite3.connect(db) as con:
            con.execute("UPDATE observations SET detail=json_remove(detail,'$.linked_failure','$.covered_by_missing_argument')")
            con.execute("PRAGMA user_version=107")
        with server(binary, db, *flags) as base:
            assert {c["kind"]: c for c in get(base, "findings")["rows"]} == cards
        for label, spans in (
            ("repaired", [original, execution(2, 2, 2, invocation="first", args={"item":"supplied"})]),
            ("ambiguous", [original, failed, execution(3, 3, 1, invocation="first", args={})]),
        ):
            with server(binary, Path(tmp) / f"{label}.sqlite", *flags) as base:
                send_traces(base, export(*spans))
                assert "linked_failure" not in finding(base)
                assert {c["kind"] for c in get(base, "findings")["rows"]} == {"missing_tool_argument", "tool_error"}


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    verify_browser = "--browser" in sys.argv[2:]
    check(binary, verify_browser)
    check_linked_failure(binary, verify_browser)
