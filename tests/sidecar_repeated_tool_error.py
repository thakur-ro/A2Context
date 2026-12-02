"""Verify the distinction between a proposed retry and two received error results."""
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlencode

from sidecar_context_claims import span
from check_sidecar import export, get, send, send_traces, server

ERROR = "Error: no matching record"
ARGS = {"code": "Å-35", "region": "west"}


def attempt(key, args, result):
    return [{"role":"assistant","tool_calls":[{"id":key,"type":"function","function":{
        "name":"lookup","arguments":json.dumps(args, ensure_ascii=False)}}]},
            {"role":"tool","tool_call_id":key,"content":result}]


def verify_recorded_plan(binary, database, request, arguments, expected, browser):
    messages = request["messages"] + attempt("retry", arguments, ERROR)
    received = span(40, {**request, "messages": messages}, "Please confirm the record.")
    original = span(40, request, "")
    original["spanId"] = "3333333333333333"
    start = int(received["startTimeUnixNano"])
    original["startTimeUnixNano"] = str(start - 2_000_000_000)
    original["endTimeUnixNano"] = str(start - 1_000_000_000)
    proposal = {"type": "tool_call", "name": "lookup", "id": "retry", "arguments": arguments}
    for attr in original["attributes"]:
        if attr["key"] == "gen_ai.output.messages":
            attr["value"]["stringValue"] = json.dumps([{"role": "assistant", "parts": [proposal]}])
    path = "/api/sidecar/retry-source-plan?" + urlencode({
        "trace": "otlp:" + received["traceId"], "call": received["spanId"]})
    with server(binary, database, "--capture-content") as base:
        send_traces(base, export(received))
        send(base, path, expected=404)
        send_traces(base, export(original))
        assert send(base, path)[1] == expected
        if browser:
            card, = get(base, "findings", kind="repeated_tool_error")["rows"]
            subprocess.run(["node", Path(__file__).with_name("repeated-tool-error-browser.mjs"),
                            base, card["id"], path], check=True)
        send_traces(base, export({**original, "spanId": "4444444444444444"}))
        send(base, path, expected=404)
    for label in ["overlapping", "different-history"]:
        if label == "overlapping":
            changed = {**original, "endTimeUnixNano": str(start + 1_000_000_000)}
        else:
            changed = deepcopy(original)
            body = next(a for a in changed["attributes"] if a["key"] == "a2context.request.body")
            body["value"]["stringValue"] = json.dumps({**request, "messages": []})
        with server(binary, database.with_name(label + ".sqlite"), "--capture-content") as base:
            send_traces(base, export(changed, received))
            send(base, path, expected=404)


def verify(binary, browser=False):
    first = attempt("one", ARGS, ERROR)
    second = attempt("two", dict(reversed(list(ARGS.items()))), ERROR)
    answer = {"role":"user","content":"Try the address from earlier."}
    with TemporaryDirectory() as tmp:
        db = Path(tmp)/"test.sqlite"
        with server(binary, db, "--capture-content") as base:
            def check(messages, args=ARGS):
                return send(base,"/api/sidecar/check-proposal",{"request":{"messages":messages},
                    "tool":"lookup","arguments":args,"check_retry":True})[1]["previous_tool_error"]
            def submit(n,messages):
                send_traces(base,export(span(n,{"messages":messages},"I can ask for the record again.")))
            proposed=check(first+[answer])
            assert proposed["result"]==ERROR and proposed["user_messages_since"]==1
            assert proposed["earlier"]["arguments_pointer"]=="/messages/0/tool_calls/0/function/arguments"
            assert check(first, {"code":"different"})["status"]=="no_matching_error_text"
            assert check(first+attempt("resolved",ARGS,"record found"))["status"]=="no_matching_error_text"
            assert check(first+first)["status"]=="unassessed"
            assert check(first, {"code":"__REDACTED__"})["status"]=="unassessed"
            mcp_error = "Error executing tool lookup: no matching record"
            prior_mcp = attempt("mcp1", ARGS, mcp_error)
            assert check(prior_mcp)["result"] == mcp_error
            for text in ["Error executing tool other: denied", "Error executing tool lookup_extra: denied",
                         "The documentation says Error executing tool lookup: denied"]:
                assert check(attempt("mcp1", ARGS, text))["status"] == "no_matching_error_text"
            for text in ["Error executing tool lookup: ", "Error executing tool lookup: " + "x" * 512]:
                assert check(attempt("mcp1", ARGS, text))["status"] == "unassessed"
            source_args = {"record": "CODE-000"}
            tool = {"type": "function", "function": {"name": "lookup", "parameters": {
                "type": "object", "properties": {"record": {"type": "string",
                    "description": "A record key, such as 'CODE-000'."}}
            }}}
            messages = attempt("earlier", source_args, ERROR)
            request = {"messages": messages, "tools": [tool], "model": "fixture"}
            submission = {"request": request, "tool": "lookup", "arguments": source_args, "plan_retry_sources": True}
            plan = send(base, "/api/sidecar/check-proposal", submission)[1]["retry_source_plan"]
            assert plan["case"]["test_pair"] and plan["case"]["samples"] == 3
            assert json.loads(plan["request"]["attributes"]["a2context.request.body"]) == request
            edits = plan["case"]["interventions"]
            assert [e["pointer"] for e in edits] == [
                "/tools/0/function/parameters/properties/record/description",
                "/messages/0/tool_calls/0/function/arguments",
            ]
            assert len({e["replacement"] for e in edits}) == 2
            verify_recorded_plan(binary, Path(tmp)/"comparison.sqlite", request, source_args, plan, browser)
            for source, edit in zip([tool["function"]["parameters"]["properties"]["record"]["description"],
                                     messages[0]["tool_calls"][0]["function"]["arguments"]], edits):
                bounds = edit["text_range"]
                assert source.encode()[bounds["start_byte"]:bounds["end_byte"]] == b"CODE-000"
            messages.append({"role": "user", "content": "I supplied CODE-000."})
            assert send(base, "/api/sidecar/check-proposal", submission)[1]["retry_source_plan"] is None
            changed=attempt("new",{"region":"east"},ERROR)
            concurrent=[{"role":"assistant","tool_calls":first[0]["tool_calls"]+second[0]["tool_calls"]},first[1],second[1]]
            recovered=attempt("fixed",ARGS,"record found")
            for n, messages in enumerate([first,first+changed,first+recovered,first+recovered+second,
                                         first+first,concurrent,first+[second[1]],first+second+[answer],
                                         first+attempt("other",ARGS,"Error: timed out")],1):
                submit(n,messages)
            assert not get(base,"findings",kind="repeated_tool_error")["rows"]
            case=first+[answer]+second
            submit(20,case)
            submit(20,case)
            card,=get(base,"findings",kind="repeated_tool_error")["rows"]
            d=card["evidence"]["detail"]
            assert card["occurrences"]==1 and d["arguments"]==ARGS and d["result"]==ERROR
            assert d["earlier"]==proposed["earlier"]
            assert d["latest"]=={"invocation":"two","arguments_pointer":"/messages/3/tool_calls/0/function/arguments","result_pointer":"/messages/4/content"}
            assert (d["user_messages_between"],d["tool_results_between"])==(1,0)
            assert d["last_user"]=={"pointer":"/messages/2/content","text":answer["content"]}
            assert d["following"]["text"]=="I can ask for the record again."
            if browser:
                subprocess.run(["node",Path(__file__).with_name("repeated-tool-error-browser.mjs"),base,card["id"]],check=True)
        with sqlite3.connect(db) as con:
            con.execute("delete from observations where kind='repeated_tool_error'")
            con.execute("pragma user_version=72")
        with server(binary, db, "--capture-content") as base:
            assert get(base,"findings",kind="repeated_tool_error")["rows"]==[card]
            send_traces(base, export(span(21, {"messages": prior_mcp + attempt("mcp2", ARGS, mcp_error)}, "ok")))
            before = get(base, "findings", kind="repeated_tool_error")["rows"]
            assert sum(r["occurrences"] for r in before) == 2
        with sqlite3.connect(db) as con:
            con.execute("delete from observations where kind='repeated_tool_error' and detail like '%Error executing tool%'")
            con.execute("pragma user_version=73")
        with server(binary, db, "--capture-content") as base:
            assert get(base, "findings", kind="repeated_tool_error")["rows"] == before
        with server(binary, Path(tmp)/"redacted.sqlite") as base:
            send_traces(base,export(span(20,{"messages":case},"ok")))
            assert not get(base,"findings",kind="repeated_tool_error")["rows"]

if __name__=="__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
