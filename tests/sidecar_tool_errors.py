"""Check what the sidecar can establish about the response to a failed tool."""
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from uuid import NAMESPACE_URL, uuid5

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from check_sidecar import attrs, export, get, sdk_sender, send, send_traces, server

RESULT = "inventory backend timed out"
STATUS_MESSAGE = "private exception details"


def pair(case, *, status=2, output="text", gap=None, result=RESULT):
    start = time.time_ns()
    common = {"gen_ai.conversation.id": case, "a2context.user.id": "test-owner"}
    trace = uuid5(NAMESPACE_URL, case).hex
    def span(number, fields):
        return {"traceId": trace, "spanId": f"{number:016x}", "name": "fixture",
                "startTimeUnixNano": str(start + number * 1000),
                "endTimeUnixNano": str(start + number * 1000 + 999),
                "attributes": attrs({**common, **fields})}
    execution = span(1, {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "inventory",
                         "gen_ai.tool.call.id": "inv", "gen_ai.tool.call.result": result})
    execution["status"] = {"code": status, "message": STATUS_MESSAGE}
    invocation = {"type":"function", "id":"inv", "function":{"name":"inventory", "arguments":"{}"}}
    messages = [{"role":"assistant", "tool_calls":[invocation]},
                {"role":"tool", "tool_call_id":"inv", "content":result}]
    body = {"model":"fixture", "messages":messages}
    if gap == "different payload":
        messages[-1]["content"] += "!"
    elif gap == "different name":
        invocation["function"]["name"] = "unrelated"
    elif gap == "reused proposal":
        messages[0]["tool_calls"].append(invocation)
    elif gap == "result in history":
        messages.append({"role":"user","content":"Next question"})
    elif gap == "multiple choices":
        body["n"] = 2
    part = {"type":"text","content":"I could not check inventory."} if output == "text" else {
        "type":"tool_call","name":"retry","id":"new","arguments":{}}
    fields = {"gen_ai.operation.name":"chat", "gen_ai.request.model":"fixture",
              "gen_ai.output.messages": json.dumps([{"role":"assistant","parts":[part]}])}
    if gap != "missing request":
        fields["a2context.request.body"] = json.dumps(body)
    receiving = span(2, fields)
    if gap == "overlap":
        receiving["startTimeUnixNano"] = execution["startTimeUnixNano"]
    return execution, receiving


def findings(base):
    return get(base, "findings", kind="tool_error")["rows"]


def completed_fallback(binary, tmp, browser):
    def spans(case, reply="No updated count is available."):
        failure, proposal = pair(case, output="tool")
        start = int(failure["startTimeUnixNano"])
        root = {"traceId":failure["traceId"], "spanId":"0000000000000010", "name":"Workflow",
                "startTimeUnixNano":str(start-1000), "endTimeUnixNano":str(start+10_000),
                "attributes":attrs({"a2context.application.response":reply}), "status":{"code":1}}
        tool_result = "The cached inventory timestamp is unavailable."
        retry = {**failure, "spanId":"0000000000000003", "startTimeUnixNano":str(start+2000),
                 "endTimeUnixNano":str(start+2500), "status":{"code":1}, "attributes":attrs({
                     "gen_ai.conversation.id":case, "gen_ai.operation.name":"execute_tool",
                     "gen_ai.tool.name":"retry", "gen_ai.tool.call.id":"new", "gen_ai.tool.call.arguments":"{}",
                     "gen_ai.tool.call.result":tool_result})}
        body = {"model":"fixture","messages":[{"role":"assistant","tool_calls":[{
            "id":"new","type":"function","function":{"name":"retry","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"new","content":tool_result}]}
        final = {**proposal,"spanId":"0000000000000004","startTimeUnixNano":str(start+3000),
                 "endTimeUnixNano":str(start+3500),"attributes":attrs({"gen_ai.conversation.id":case,
                     "gen_ai.operation.name":"chat","gen_ai.request.model":"fixture",
                     "a2context.request.body":json.dumps(body),"gen_ai.output.messages":json.dumps([
                         {"role":"assistant","finish_reason":"stop","parts":[{"type":"text",
                              "content":"No updated count is available."}]}])})}
        for event in (failure,proposal,retry,final):
            event["parentSpanId"] = root["spanId"]
        return failure,proposal,retry,final,root

    with server(binary,Path(tmp)/"fallback.sqlite","--capture-content") as base:
        failure,proposal,retry,final,root = spans("captured fallback")
        trace = "otlp:" + failure["traceId"]
        send_traces(base,export(failure,proposal,retry,final))
        early, = get(base,"findings")["rows"]
        assert "recovery" not in early["evidence"]["detail"]
        send_traces(base,export(root))
        recovered, = findings(base)
        assert recovered["id"] == early["id"]
        detail = recovered["evidence"]["detail"]["recovery"]
        assert detail["execution"]["call"] == retry["spanId"]
        assert detail["execution"]["status_evidence"]["field"] == "status.code"
        assert detail["delivery"]["call"] == final["spanId"]
        assert detail["delivery"]["pointer"] == "/messages/1/content"
        assert detail["application_reply"]["span_id"] == root["spanId"]
        assert not get(base,"findings")["rows"]
        assert get(base,"occurrences",group=early["id"])["rows"][0]["trace"] == trace
        if browser:
            subprocess.run(["node",ROOT/"tests/tool-error-browser.mjs",base,"recovery"],check=True)

        for case, events in (
            ("different application reply", spans("different application reply", "The workflow could not continue.")),
            ("missing fallback", spans("missing fallback")),
        ):
            send_traces(base,export(*(event for i,event in enumerate(events) if i!=2 or case!="missing fallback")))
            trace = "otlp:" + events[0]["traceId"]
            card, = get(base,"findings",kind="tool_error",trace=trace)["rows"]
            assert "recovery" not in card["evidence"]["detail"]
        assert get(base,"findings")["rows"][0]["occurrences"] == 2


def exception_receipt(binary, tmp, browser):
    def spans(case):
        execution, receiving = pair(case, output="tool")
        if case != "recorded result disagrees":
            execution["attributes"] = [a for a in execution["attributes"] if a["key"] != "gen_ai.tool.call.result"]
        else:
            result, = [a["value"] for a in execution["attributes"] if a["key"] == "gen_ai.tool.call.result"]
            result["stringValue"] = "A different reported result"
        event = {"name": "exception", "timeUnixNano": execution["startTimeUnixNano"], "attributes": attrs({
            "exception.type": "ToolValidationError",
            "exception.message": RESULT if case != "different exception" else RESULT + "!",
        })}
        execution["events"] = [event, event] if case == "ambiguous event" else [event]
        if case == "ambiguous request":
            body, = [a["value"] for a in receiving["attributes"] if a["key"] == "a2context.request.body"]
            body["stringValue"] = body["stringValue"].replace('"content":', '"content": "conflicting", "content":')
        return execution, receiving

    db = Path(tmp) / "exception-receipt.sqlite"
    with server(binary, db, "--capture-content") as base:
        execution, receiving = spans("matched exception")
        send_traces(base, export(execution))
        assert findings(base)[0]["evidence"]["detail"]["following"] is None
        send_traces(base, export(receiving, execution))
        matched, = findings(base)
        follow = matched["evidence"]["detail"]["following"]
        assert follow and follow["pointer"] == "/messages/1/content"
        assert follow["exception"] == {"span": execution["spanId"], "event_index": 0, "type": "ToolValidationError"}
        trace = get(base, "trace", id=matched["evidence"]["trace_id"])
        linked, = [row for row in trace["findings"] if row["kind"] == "tool_error"]
        assert linked["detail"]["following"] == follow
        if browser:
            subprocess.run(["node", ROOT / "tests/tool-error-browser.mjs", base], check=True)
        for case in ("different exception", "ambiguous event", "ambiguous request", "recorded result disagrees"):
            send_traces(base, export(*spans(case)))
        rows = findings(base)
        [group] = rows
        assert group["occurrences"] == 5
        assert group["tool_followups"] == {"text_replies": 0, "tool_proposals": 1, "unverified": 4}
        assert group["evidence"]["detail"]["following"] == follow
    with sqlite3.connect(db) as conn:
        conn.execute("PRAGMA user_version=105")
    with server(binary, db, "--capture-content") as base:
        assert findings(base) == rows
    with server(binary, Path(tmp) / "exception-receipt-redacted.sqlite") as base:
        send_traces(base, export(*spans("matched exception")))
        detail = findings(base)[0]["evidence"]["detail"]
        assert detail["following"] is None and "ToolValidationError" not in json.dumps(detail)


def closed_arguments(binary, tmp, browser):
    def spans(case, *, arguments=None, parameters=None):
        execution, following = pair(case, status=1 if case == "success" else 2)
        args = arguments if arguments is not None else ({"other": True} if case == "different extra field"
                                                        else {"warehouse": "west", "priority": 2})
        submitted = {} if case == "changed arguments" else args
        execution["attributes"] += attrs({"gen_ai.tool.call.arguments": json.dumps(submitted)})
        schema = parameters if parameters is not None else {"type": "object", "properties": {},
                                                              "additionalProperties": case == "open schema"}
        if case == "pattern":
            schema["patternProperties"] = {".*": {"type": "string"}}
        definition = {"type": "function", "function": {"name": "inventory", "parameters": schema}}
        body = {"messages": [], "tools": [definition]}
        if case == "ambiguous":
            body["tools"].append(definition)
        start = int(execution["startTimeUnixNano"])
        proposal = {**execution, "spanId": "0000000000000003", "status": {"code": 1},
                    "startTimeUnixNano": str(start-1000), "endTimeUnixNano": str(start-1),
                    "attributes": attrs({"gen_ai.conversation.id": case, "gen_ai.operation.name": "chat",
                        "gen_ai.request.model": "fixture", "a2context.request.body": json.dumps(body),
                        "gen_ai.output.messages": json.dumps([{"role": "assistant", "parts": [
                            {"type": "tool_call", "name": "inventory", "id": "inv", "arguments": args},
                        ]}])})}
        return proposal, execution, following

    with server(binary, Path(tmp)/"closed-arguments.sqlite", "--capture-content") as base:
        proposal, execution, following = spans("closed schema")
        send_traces(base, export(proposal, execution))
        early, = findings(base)
        assert early["evidence"]["detail"]["following"] is None
        send_traces(base, export(following))
        updated, = findings(base)
        assert updated["id"] == early["id"] and updated["evidence"]["detail"]["following"]
        receipt = updated["evidence"]["detail"]["undeclared_arguments"]
        assert receipt["fields"] == ["priority", "warehouse"] and receipt["field_count"] == 2
        assert receipt["schema_pointer"] == "/tools/0/function/parameters/additionalProperties"
        assert receipt["proposal_evidence"]["span_id"] == proposal["spanId"]
        assert receipt["request_evidence"]["span_id"] == proposal["spanId"]
        assert receipt["executed_arguments"]["span_id"] == execution["spanId"]
        if browser:
            subprocess.run(["node", ROOT/"tests/tool-error-browser.mjs", base, "--closed-arguments"], check=True)
        send_traces(base, export(*spans("same error again")))
        send_traces(base, export(*spans("different extra field")))
        for case in ("open schema", "changed arguments", "ambiguous", "pattern", "success"):
            send_traces(base, export(*spans(case)))
        [group] = [row for row in findings(base) if "undeclared_arguments" in row["evidence"]["detail"]]
        assert group["occurrences"] == group["traces"] == 3
    with server(binary, Path(tmp)/"closed-redacted.sqlite") as base:
        send_traces(base, export(*spans("redacted")))
        assert all("undeclared_arguments" not in row["evidence"]["detail"] for row in findings(base))

    maximum = 9007199254740992
    parameters = {"type": "object", "properties": {"page/limit": {"type": "integer", "maximum": maximum}}}
    high = {"page/limit": maximum + 1}
    db = Path(tmp) / "argument-bound.sqlite"
    with server(binary, db, "--capture-content") as base:
        proposal, execution, following = spans("integer bound", arguments=high, parameters=parameters)
        send_traces(base, export(proposal))
        [before] = get(base, "findings", kind="tool_argument_bound")["rows"]
        assert "linked_failure" not in before["evidence"]["detail"]
        send_traces(base, export(execution, following))
        [card] = get(base, "findings", kind="tool_argument_bound")["rows"]
        detail = card["evidence"]["detail"]
        expected = {"field": "page/limit", "argument_pointer": "/page~1limit", "keyword": "maximum",
                    "schema_pointer": "/tools/0/function/parameters/properties/page~1limit/maximum",
                    "value": str(maximum + 1), "limit": str(maximum)}
        assert detail["check"] == expected
        assert detail["proposal_evidence"]["span_id"] == proposal["spanId"]
        assert detail["linked_failure"]["executed_arguments"]["span_id"] == execution["spanId"]
        assert card["id"] == before["id"]
        assert [row["kind"] for row in get(base, "findings")["rows"]] == ["tool_argument_bound"]
        if browser:
            subprocess.run(["node", ROOT/"tests/tool-error-browser.mjs", base, "integer-bound"], check=True)
        request = {"messages": [], "tools": [{"type": "function", "function": {"name": "inventory",
                   "parameters": parameters}}]}
        def preflight(arguments, body=request):
            return send(base, "/api/sidecar/check-proposal", {
                "request": body, "tool": "inventory", "arguments": arguments,
            })[1]
        assert preflight(high)["integer_bound_violation"] == expected
        assert "integer_bound_violation" not in preflight({"page/limit": maximum})
        for keyword in ("exclusiveMinimum", "exclusiveMaximum"):
            body = deepcopy(request)
            field = body["tools"][0]["function"]["parameters"]["properties"]["page/limit"]
            field[keyword] = -3
            assert preflight({"page/limit": -3}, body)["integer_bound_violation"]["keyword"] == keyword
        assert "integer_bound_violation" not in preflight({"page/limit": float(maximum + 2)})
        for case, observed in [("inclusive", {"page/limit": maximum}), ("changed arguments", high), ("success", high)]:
            send_traces(base, export(*spans(case, arguments=observed, parameters=parameters)))
        [group] = get(base, "findings", kind="tool_argument_bound")["rows"]
        assert group["id"] == card["id"] and group["occurrences"] == 3
        assert group["evidence"]["detail"]["linked_failure"] == detail["linked_failure"]
        rows = get(base, "findings")["rows"]
    with sqlite3.connect(db) as conn:
        conn.execute("PRAGMA user_version=111")
    with server(binary, db, "--capture-content") as base:
        assert get(base, "findings")["rows"] == rows


def nested(binary, tmp):
    result = "lookup é failed (inventory.BusyError)"
    with server(binary, Path(tmp) / "nested.sqlite", "--capture-content") as base:
        for case in ("matched", "recovered", "longer identifier", "other parent", "outside interval",
                     "unset status", "missing request", "parent error"):
            payload = {"recovered":"inventory ready", "longer identifier":result.replace("BusyError","BusyErrors")}.get(case,result)
            parent, reply = pair(case, status=2 if case=="parent error" else 1, result=payload,
                                 gap=case if case=="missing request" else None)
            child = {"traceId":parent["traceId"], "spanId":"1000000000000000",
                     "parentSpanId":"2000000000000000" if case=="other parent" else parent["spanId"],
                     "name":"read stock", "status":{"code":0 if case=="unset status" else 2},
                     "attributes":attrs({"error.type":"BusyError"}),
                     "startTimeUnixNano":parent["startTimeUnixNano"],
                     "endTimeUnixNano":reply["endTimeUnixNano"] if case=="outside interval" else parent["endTimeUnixNano"]}
            send_traces(base, export(reply, parent))
            send_traces(base, export(child))
            send_traces(base, export(child, parent, reply))
        rows=findings(base)
        assert len(rows)==2 and all(r["occurrences"]==1 for r in rows)
        matched, = [r for r in rows if "child_errors" in r["evidence"]["detail"]]
        detail=matched["evidence"]["detail"]
        witness,=detail["child_errors"]
        a,b=witness["bytes"]
        assert result.encode()[a:b].decode()==witness["type"]=="BusyError"
        assert witness["span"]==child["spanId"] and witness["result_evidence"]["span_id"]==parent["spanId"]
        assert matched["evidence"]["thread"]=="matched" and detail["following"]["call"]==reply["spanId"]
        assert detail["following"]["pointer"]=="/messages/1/content"
        assert "status_evidence" not in detail
    with server(binary, Path(tmp) / "nested-redacted.sqlite") as base:
        parent, reply=pair("privacy",status=1,result=result)
        child.update(traceId=parent["traceId"],parentSpanId=parent["spanId"],
                     startTimeUnixNano=parent["startTimeUnixNano"],endTimeUnixNano=parent["endTimeUnixNano"])
        send_traces(base,export(parent,child,reply))
        assert not findings(base)
        assert "BusyError" not in json.dumps(get(base,"trace",id="otlp:"+parent["traceId"]))


def returned_exception(binary, tmp):
    message = 'no such column: dépôt'
    result = 'Error: ' + message
    def spans(case):
        parent, reply = pair(case, status=1, result=result,
                             gap="missing request" if case == "missing request" else None)
        event = {"name":"exception", "attributes":attrs({"exception.type":"sqlite3.OperationalError",
                 "exception.message":message if case != "different message" else message + "!",
                 "exception.stacktrace":"private stack sentinel"})}
        child = {"traceId":parent["traceId"], "spanId":"3000000000000000",
                 "parentSpanId":"4000000000000000" if case=="other parent" else parent["spanId"],
                 "name":"query", "status":{"code":2}, "events":[event,event] if case=="ambiguous" else [event],
                 "startTimeUnixNano":parent["startTimeUnixNano"],
                 "endTimeUnixNano":reply["endTimeUnixNano"] if case=="late" else parent["endTimeUnixNano"]}
        return parent, reply, child
    for capture in (False, True):
        db = Path(tmp) / f"exception-{capture}.sqlite"
        with server(binary, db, *(["--capture-content"] if capture else [])) as base:
            for case in ("match","different message","ambiguous","other parent","late","missing request"):
                parent, reply, child = spans(case)
                send_traces(base, export(reply, parent))
                send_traces(base, export(child, parent, reply))
                send_traces(base, export(child))
            rows = findings(base)
            if capture:
                row, = rows
                witness, = row["evidence"]["detail"]["child_errors"]
                assert row["occurrences"] == 1 and row["evidence"]["thread"] == "match"
                assert witness["match"] == "exception_message" and witness["message"] == message
                a,b = witness["bytes"]
                assert result.encode()[a:b].decode() == message
            else:
                assert not rows
            with sqlite3.connect(db) as con:
                raw = " ".join(r[0] for r in con.execute("select raw from traces"))
                assert "private stack sentinel" not in raw
                if not capture:
                    assert "sqlite3.OperationalError" not in raw and message not in raw


def wrapped_exception(binary, tmp):
    message = 'relation "dépôt" does not exist\nLINE 1: select * from dépôt'
    block = {"type": "text", "text": "Error: " + message, "annotations": None}
    exact = json.dumps([block], ensure_ascii=True)
    replies = {
        "wrapped": exact,
        "different text": json.dumps([{**block, "text": message + "!"}]),
        "different type": json.dumps([{**block, "type": "resource"}]),
        "ambiguous text": exact.replace('"text":', '"text": "another", "text":'),
        "multiple blocks": json.dumps([block, block]),
        "result changed": exact,
        "no exception": exact,
    }
    db = Path(tmp) / "wrapped-exception.sqlite"
    with server(binary, db, "--capture-content") as base:
        for case, result in replies.items():
            parent, reply = pair(case, status=1, result=result,
                                 gap="different payload" if case == "result changed" else None)
            send_traces(base, export(parent, reply))
            if case == "wrapped":
                assert not findings(base)
            if case != "no exception":
                child = {**parent, "spanId": "3000000000000000", "parentSpanId": parent["spanId"],
                         "name": "query", "status": {"code": 2}, "attributes": [],
                         "events": [{"name": "exception", "attributes": attrs({
                             "exception.type": "driver.MissingRelation", "exception.message": message})}]}
                send_traces(base, export(child))
                send_traces(base, export(child))
        row, = findings(base)
        detail = row["evidence"]["detail"]
        witness, = detail["child_errors"]
        assert row["occurrences"] == 1 and row["evidence"]["thread"] == "wrapped"
        assert witness["message"] == message and witness["result_pointer"] == "/0/text"
        start, end = witness["bytes"]
        assert json.loads('"' + exact[start:end] + '"') == message
        assert detail["following"]["pointer"] == "/messages/1/content"
    with server(binary, db, "--capture-content") as base:
        assert findings(base)[0]["evidence"]["detail"]["child_errors"] == [witness]


def distributed_exception(binary, tmp):
    message = "catalog table was not found"
    payload = json.dumps([{"type": "text", "text": "Error: " + message}])
    db = Path(tmp) / "distributed-exception.sqlite"
    with server(binary, db, "--capture-content") as base:
        for case in ("first workflow run", "second workflow run", "ambiguous roots"):
            execution, reply = pair(case, status=1, result=payload)
            root = {**execution, "spanId": "3000000000000000", "name": "workflow",
                    "attributes": [], "status": {"code": 1}}
            execution["parentSpanId"] = reply["parentSpanId"] = root["spanId"]
            child = {**execution, "spanId": "4000000000000000", "parentSpanId": execution["spanId"],
                     "name": "remote query", "status": {"code": 2}, "attributes": [],
                     "events": [{"name": "exception", "attributes": attrs({
                         "exception.type": "driver.MissingRelation", "exception.message": message})}]}
            remote = export(child)
            remote["resourceSpans"][0]["resource"]["attributes"] = attrs({"service.name": "db-service"})
            send_traces(base, remote)
            if case == "ambiguous roots":
                remote_root = {**root, "spanId": "5000000000000000"}
                remote["resourceSpans"][0]["scopeSpans"][0]["spans"] = [remote_root]
                send_traces(base, remote)
            send_traces(base, export(execution, reply, root))
        grouped, unscoped = sorted(findings(base), key=lambda row: -row["traces"])
        assert grouped["traces"] == 2 and grouped["evidence"]["workflow"] == "policy-workflow"
        assert unscoped["traces"] == 1 and unscoped["evidence"]["workflow"] is None
        assert get(base, "workflows")["workflows"] == ["policy-workflow"]


def different_ids(binary, tmp, browser):
    with server(binary, Path(tmp) / "changed-ids.sqlite", "--capture-content") as base:
        for case in ("changed ids", "prefix changed", "arguments changed", "duplicate proposal",
                     "reused proposal id", "concurrent proposal", "colliding id"):
            parent, reply=pair(case, status=1, result="Received: BusyError")
            child={**parent,"name":"suboperation","spanId":"3000000000000000","parentSpanId":parent["spanId"],
                   "attributes":attrs({"error.type":"BusyError"}),"status":{"code":2}}
            original=[{"role":"user","content":"Find the available quantity"}]
            newer={a["key"]:a["value"]["stringValue"] for a in reply["attributes"]}
            body=json.loads(newer["a2context.request.body"])
            assistant, result=body["messages"]
            call=assistant["tool_calls"][0]
            call["id"]=result["tool_call_id"]="wire"
            if case=="arguments changed":
                call["function"]["arguments"]='{"item":9}'
            body["messages"]=[*(original if case!="prefix changed" else []),assistant,result]
            newer["a2context.request.body"]=json.dumps(body)
            reply["attributes"]=attrs(newer)
            start=int(parent["startTimeUnixNano"])
            proposal={**reply,"spanId":"4000000000000000","startTimeUnixNano":str(start-1000),
                      "endTimeUnixNano":str(start+1 if case=="concurrent proposal" else start-1)}
            part={"type":"tool_call","name":"inventory","id":"inv","arguments":"{}"}
            fields={**newer,"a2context.request.body":json.dumps({"messages":original}),
                    "gen_ai.output.messages":json.dumps([{"role":"assistant","parts":[part]}])}
            proposal["attributes"]=attrs(fields)
            extras=[]
            if case in ("duplicate proposal","reused proposal id"):
                other=deepcopy(proposal)
                other["spanId"]="5000000000000000"
                if case=="reused proposal id":
                    other["attributes"]=attrs({**fields,"a2context.request.body":json.dumps({"messages":[]})})
                extras.append(other)
            if case=="colliding id":
                other=deepcopy(parent)
                other["spanId"]="6000000000000000"
                for a in other["attributes"]:
                    if a["key"]=="gen_ai.tool.call.id": a["value"]["stringValue"]="wire"
                extras.append(other)
            send_traces(base,export(reply,child,parent,*extras,proposal))
        card,=findings(base)
        follow=card["evidence"]["detail"]["following"]
        assert card["occurrences"]==1 and card["evidence"]["thread"]=="changed ids"
        assert follow["invocation"]=="wire" and follow["history_match"]["execution_invocation"]=="inv"
        assert follow["history_match"]["proposal_call"]==proposal["spanId"]
        if browser:
            subprocess.run(["node",ROOT/"tests/tool-error-browser.mjs",base],check=True)


def native_declarations(binary, tmp, browser):
    field = "window/limit~hint"
    native = {"type":"object", "properties":{field:{"type":"string"}}}
    sent = {**native, "required":[field]}
    def spans(case):
        tool, following = pair(case, status=1 if case == "success" else 2)
        receipt = {"name":"other" if case == "other tool" else "inventory",
                   "inputSchema":sent if case == "same schema" else native}
        tool["attributes"] += attrs({"a2context.tool.native_definition":json.dumps(receipt)})
        body = {"messages":[], "tools":[{"type":"function", "function":{"name":"inventory","parameters":sent}}]}
        if case == "moved definition":
            body["tools"].insert(0, {"type":"function","function":{"name":"elsewhere","parameters":native}})
        if case == "ambiguous catalog":
            body["tools"] *= 2
        part = {"type":"tool_call","name":"inventory","id":"inv",
                "arguments":{} if case == "absent from proposal" else {field:"sample"}}
        start = int(tool["startTimeUnixNano"])
        model = {**tool, "spanId":"7000000000000000", "status":{"code":1},
                 "startTimeUnixNano":str(start-20), "endTimeUnixNano":str(start-10),
                 "attributes":attrs({"gen_ai.operation.name":"chat","gen_ai.conversation.id":case,
                                     "gen_ai.request.model":"fixture","a2context.request.body":json.dumps(body),
                                     "gen_ai.output.messages":json.dumps([{"role":"assistant","parts":[part]}])})}
        return model, tool, following

    db = Path(tmp)/"declarations.sqlite"
    with server(binary, db, "--capture-content") as base:
        model, tool, following = spans("receipt")
        send_traces(base, export(tool, following))
        assert "contract_difference" not in findings(base)[0]["evidence"]["detail"]
        for _ in range(2):
            send_traces(base, export(model, tool, following))
        card, = findings(base)
        difference = card["evidence"]["detail"]["contract_difference"]
        assert card["occurrences"] == 1 and difference["proposal_call"] == model["spanId"]
        assert difference["native_evidence"]["span_id"] == tool["spanId"]
        assert difference["fields"] == [{"name":field,"native_pointer":"/inputSchema/properties/window~1limit~0hint",
            "request_pointer":"/tools/0/function/parameters/required/0","argument_pointer":"/window~1limit~0hint"}]
        if browser:
            subprocess.run(["node",ROOT/"tests/tool-error-browser.mjs",base], check=True)
        for case in ("success", "other tool", "same schema", "ambiguous catalog", "absent from proposal", "ambiguous id", "moved definition"):
            model, tool, following = spans(case)
            extra = [{**model,"spanId":"8000000000000000"}] if case == "ambiguous id" else []
            send_traces(base, export(model,tool,following,*extra))
        rows = findings(base)
        assert sum(r["occurrences"] for r in rows) == 7
        grouped, = [r for r in rows if "contract_difference" in r["evidence"]["detail"]]
        assert grouped["occurrences"] == 2
    with sqlite3.connect(db) as conn:
        conn.execute("PRAGMA user_version=76")
        conn.execute("DELETE FROM observations WHERE kind='tool_error'")
    with server(binary, db, "--capture-content") as base:
        assert findings(base) == rows
    with server(binary, Path(tmp)/"private-declarations.sqlite") as base:
        send_traces(base,export(*spans("redacted")))
        assert "contract_difference" not in findings(base)[0]["evidence"]["detail"]
    with sqlite3.connect(Path(tmp)/"private-declarations.sqlite") as conn:
        raw, run = conn.execute("SELECT raw,run FROM traces").fetchone()
        assert field not in raw + run

    with server(binary, Path(tmp)/"missing-native-argument.sqlite", "--capture-content") as base:
        for name, output, executed in [
            ("missing", f"Argument {field} is required", {}),
            ("unrelated failure", "Request timed out", {}),
            ("adapter supplied", f"Argument {field} is required", {field: "sample"}),
        ]:
            model, tool, reply = spans("absent from proposal")
            trace = uuid5(NAMESPACE_URL, name).hex
            for span in (model, tool, reply):
                span["traceId"] = trace
            tool["attributes"] = [a for a in tool["attributes"] if a["key"] != "gen_ai.tool.call.result"]
            tool["attributes"] += attrs({"gen_ai.tool.call.result": output, "gen_ai.tool.call.arguments": json.dumps(executed)})
            send_traces(base, export(model,tool,reply))
        comparisons = [r["evidence"]["detail"]["contract_difference"] for r in findings(base)
                       if "contract_difference" in r["evidence"]["detail"]]
        check, = comparisons
        assert check["fields"][0]["name"] == field
        assert check["missing_argument_error"]["message"] == f"Argument {field} is required"
        assert check["missing_argument_error"]["evidence"]["field"] == "gen_ai.tool.call.result"


def propagated(binary, tmp, browser):
    trace = uuid5(NAMESPACE_URL, "delegated inventory").hex
    start = time.time_ns()
    def span(n, parent, label, bounds, conversation, fields):
        span = {"traceId":trace, "spanId":f"{n:016x}", "name":label,
                "startTimeUnixNano":str(start + bounds[0]), "endTimeUnixNano":str(start + bounds[1]),
                "attributes":attrs({"gen_ai.conversation.id":conversation, **fields})}
        if parent:
            span["parentSpanId"] = f"{parent:016x}"
        return span

    root = span(1, None, "Order", (0, 100), "order", {})
    tool = span(2, 1, "Check stock", (5, 85), "order",
                {"gen_ai.operation.name":"execute_tool", "gen_ai.tool.name":"stock", "gen_ai.tool.call.id":"i"})
    stage = span(3, 2, "Read ledger", (10, 75), "ledger", {})
    reply = span(4, 3, "Generate", (15, 55), "ledger",
                 {"gen_ai.operation.name":"chat", "gen_ai.request.model":"fixture",
                  "gen_ai.input.messages":json.dumps([{"role":"tool", "parts":[{"type":"tool_call_response",
                         "id":"read-1", "result":{"message":"Expected an array"}}]}]),
                  "gen_ai.output.messages":json.dumps([{"role":"assistant", "finish_reason":"length",
                                                        "parts":[{"type":"text", "content":"partial"}]}])})
    for node, when in ((root, 90), (tool, 80), (stage, 70)):
        node["status"] = {"code":2}
        node["events"] = [{"name":"checkpoint"}, {"name":"exception", "timeUnixNano":str(start + when),
                          "attributes":attrs({"exception.type":"RecordError", "exception.message":"Internal ledger details"})}]
    path = Path(tmp) / "propagation.sqlite"
    with server(binary, path, "--capture-content") as base:
        send_traces(base, export(tool, reply, stage))
        assert "propagation" not in findings(base)[0]["evidence"]["detail"]
        send_traces(base, export(root))
        recorded, = findings(base)
        detail = recorded["evidence"]["detail"]["propagation"].copy()
        assert detail.pop("last_tool_response") == {"evidence":{"span_id":reply["spanId"], "field":"gen_ai.input.messages",
                    "message_index":0, "part_index":0}, "invocation":"read-1",
                    "excerpt":'{"message":"Expected an array"}', "truncated":False}
        assert detail == {"root":root["spanId"], "stage":stage["spanId"], "root_event":1, "stage_event":1,
                          "stage_name":"Read ledger", "kind":"RecordError", "model_span":reply["spanId"], "finish_reason":"length"}
        run = get(base, "trace", id=recorded["evidence"]["trace_id"])["trace"]
        assert run["conversation_id"] is None and run["span_conversations"][stage["spanId"]] == "ledger"
        assert "Internal ledger details" not in json.dumps(run)
        if browser:
            subprocess.run(["node", ROOT / "tests/tool-error-browser.mjs", base, "propagation"], check=True)
    with server(binary, path, "--capture-content") as base:
        send_traces(base, export(root, stage, reply, tool))
        assert findings(base) == [recorded]
        sibling = {**deepcopy(stage), "spanId":f"{5:016x}"}
        send_traces(base, export(sibling))
        assert "propagation" not in findings(base)[0]["evidence"]["detail"]
    with server(binary, Path(tmp) / "redacted-propagation.sqlite") as base:
        send_traces(base, export(root, stage, reply, tool))
        assert "propagation" not in findings(base)[0]["evidence"]["detail"]


def responses_followup(binary, tmp):
    db = Path(tmp) / "responses-errors.sqlite"
    invocation = {"type": "function_call", "call_id": "inv", "name": "inventory",
                  "arguments": "{}"}
    result = {"type": "function_call_output", "call_id": "inv", "output": RESULT}
    cases = [
        ("response-delivery", [invocation, result], {}),
        ("response-changed-payload", [invocation, {**result, "output": RESULT + "!"}], {}),
        ("response-history-managed", [invocation, result], {"previous_response_id": "resp_1"}),
        ("response-duplicate-invocation", [invocation, invocation, result], {}),
        ("response-duplicate-output", [invocation, result, result], {}),
        ("response-output-in-history", [invocation, result, {"role": "user", "content": "Next question"}], {}),
        ("response-different-conversation", [invocation, result], {}),
    ]
    with server(binary, db, "--capture-content") as base:
        for case, items, state in cases:
            execution, receiving = pair(case)
            if case == "response-different-conversation":
                receiving["attributes"] = [
                    attr for attr in receiving["attributes"] if attr["key"] != "gen_ai.conversation.id"
                ] + attrs({"gen_ai.conversation.id": "other-thread"})
            for attr in receiving["attributes"]:
                if attr["key"] == "a2context.request.body":
                    attr["value"]["stringValue"] = json.dumps({"model": "fixture", "input": items, **state})
            if case == "response-delivery":
                send_traces(base, export(receiving))
                assert not findings(base)
                send_traces(base, export(execution))
            else:
                send_traces(base, export(execution, receiving))
        rows = findings(base)
        [group] = rows
        assert group["occurrences"] == 7 and group["tool_followups"] == {
            "text_replies": 1, "tool_proposals": 0, "unverified": 6
        }
        linked = group["evidence"]["detail"]["following"]
        assert linked["response"] == "text_reply" and linked["pointer"] == "/input/1/output"
        assert linked["invocation"] == "inv"
        assert linked["request_evidence"]["span_id"] == linked["output_evidence"]["span_id"]
    with sqlite3.connect(db) as conn:
        conn.execute("DELETE FROM observations WHERE kind='tool_error'")
        conn.execute("PRAGMA user_version=98")
    with server(binary, db, "--capture-content") as base:
        restored = findings(base)
        assert {row["id"]: row["occurrences"] for row in restored} == {
            row["id"]: row["occurrences"] for row in rows}


def reported_types(binary, tmp):
    def with_type(case, error_type, **options):
        execution, reply = pair(case, **options)
        execution["attributes"].extend(attrs({"error.type": error_type}))
        return execution, reply

    first = with_type("category-first", "InputFormatError")
    second = with_type("category-second", "InputFormatError")
    other = with_type("category-other", "UnknownLocation")
    bad = with_type("category-not-a-type", "error with private data")
    success = with_type("category-success", "NotAnError", status=1)
    db = Path(tmp) / "typed-errors.sqlite"
    with server(binary, db, "--capture-content") as base:
        send_traces(base, export(*first, second[0], *other, *bad, *success))
        rows = findings(base)
        assert len(rows) == 3, rows
        types = {row["evidence"]["detail"]["reported_error"]["name"]: row
                 for row in rows if "reported_error" in row["evidence"]["detail"]}
        assert set(types) == {"InputFormatError", "UnknownLocation"}, rows
        grouped = types["InputFormatError"]
        detail = grouped["evidence"]["detail"]
        assert grouped["occurrences"] == 2
        assert detail["reported_error"]["evidence"]["field"] == "error.type"
        assert detail["reported_error"]["evidence"]["span_id"] == first[0]["spanId"]
        assert detail["following"]["call"] == first[1]["spanId"]
        assert grouped["evidence"]["trace_id"] == "otlp:" + first[0]["traceId"]
    with sqlite3.connect(db) as conn:
        conn.execute("UPDATE traces SET run=json_remove(run,'$.calls[0].tool_error_type')")
        conn.execute("DELETE FROM observations WHERE kind='tool_error'")
        conn.execute("PRAGMA user_version=99")
    with server(binary, db, "--capture-content") as base:
        typed = {row["evidence"]["detail"]["reported_error"]["name"]: row["occurrences"]
                 for row in findings(base) if "reported_error" in row["evidence"]["detail"]}
        assert typed == {"InputFormatError": 2, "UnknownLocation": 1}
    with server(binary, Path(tmp) / "typed-redacted.sqlite") as base:
        send_traces(base, export(*first, *other))
        redacted = findings(base)
        assert redacted and all("reported_error" not in row["evidence"]["detail"] for row in redacted)


def changed_result(binary, tmp):
    db = Path(tmp) / "changed-result.sqlite"
    with server(binary, db, "--capture-content") as base:
        for case in ("verified", "equivalent", "decimal encoding", "changed arguments", "success",
                     "second change", "duplicate field", "duplicate request field", "ambiguous argument"):
            before = json.dumps({"record_id": 10, "count": 1})
            original, request = pair("result " + case, status=1, output="tool", result=before)
            body = next(a["value"] for a in request["attributes"] if a["key"] == "a2context.request.body")
            decoded = json.loads(body["stringValue"])
            changed = {"record_id": "display-10", "count": 2 if case == "second change" else 1}
            received = json.dumps(changed) if case != "equivalent" else '{"count":1,"record_id":10}'
            if case == "duplicate field":
                received = '{"record_id":12,"record_id":"display-10","count":1}'
            decoded["messages"][-1]["content"] = received
            body["stringValue"] = json.dumps(decoded)
            if case == "decimal encoding":
                decoded["messages"][-1]["content"] = '{"count":1,"record_id":10.0}'
                body["stringValue"] = json.dumps(decoded)
            elif case == "duplicate request field":
                target = '"content": ' + json.dumps(received)
                body["stringValue"] = body["stringValue"].replace(target, '"content": null, ' + target)
            arguments = {"id": 10.0 if case == "decimal encoding" else "display-10"}
            if case == "ambiguous argument":
                arguments["also_id"] = arguments["id"]
            output = next(a["value"] for a in request["attributes"] if a["key"] == "gen_ai.output.messages")
            outcome = json.loads(output["stringValue"])
            outcome[0]["parts"][0]["arguments"] = arguments
            output["stringValue"] = json.dumps(outcome)
            start = int(request["endTimeUnixNano"]) + 1
            actual = {"id": 10} if case == "changed arguments" else arguments
            execution = dict(traceId=request["traceId"], spanId="0000000000000003", name="retry",
                             startTimeUnixNano=str(start), endTimeUnixNano=str(start + 10),
                             attributes=attrs({"gen_ai.operation.name":"execute_tool", "gen_ai.tool.name":"retry",
                                               "gen_ai.tool.call.id":"new", "gen_ai.conversation.id":"result " + case,
                                               "gen_ai.tool.call.result":"No record", "gen_ai.tool.call.arguments":json.dumps(actual)}),
                             status={"code":1 if case == "success" else 2})
            send_traces(base, export(original, request))
            if case == "verified":
                assert not findings(base)
            send_traces(base, export(execution))
            send_traces(base, export(original, request, execution))
        rows = findings(base)
        row, = [row for row in rows if row["evidence"]["detail"].get("result_change")]
        assert row["evidence"]["thread"] == "result verified" and row["occurrences"] == 1
        change = row["evidence"]["detail"]["result_change"]
        assert change["field"] == {"field":"/record_id","original":10,"received":"display-10","argument":"/id"}
        assert change["receipt"]["received"]["pointer"] == "/messages/1/content"
        assert change["executed_arguments"]["span_id"] == "0000000000000003"
        assert sum(row["occurrences"] for row in rows) == 8
    with server(binary, db, "--capture-content") as base:
        assert any(row["evidence"]["detail"].get("result_change") == change for row in findings(base))


def verify(binary, *, sdk=None, browser=False):
    with TemporaryDirectory() as tmp:
        completed_fallback(binary,tmp,browser)
        exception_receipt(binary, tmp, browser)
        closed_arguments(binary, tmp, browser)
        native_declarations(binary,tmp,browser)
        propagated(binary, tmp, browser)
        nested(binary,tmp)
        returned_exception(binary,tmp)
        wrapped_exception(binary,tmp)
        distributed_exception(binary,tmp)
        different_ids(binary,tmp,browser)
        responses_followup(binary, tmp)
        reported_types(binary, tmp)
        changed_result(binary, tmp)
        db = Path(tmp) / "content.sqlite"
        execution, receiving = pair("late")
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(execution))
            early, = findings(base)
            detail = early["evidence"]["detail"]
            assert detail["status_evidence"]["field"] == "status.code" and detail["following"] is None
            assert detail["returned_result"]["evidence"]["span_id"] == execution["spanId"]
            assert early["action"]["title"] == "Inspect the recorded tool result"
            old_unobserved = detail["previous_group"]
            send_traces(base, export(receiving, execution))
            row, = findings(base)
            follow = row["evidence"]["detail"]["following"]
            assert row["id"] == early["id"]
            assert row["occurrences"] == 1 and follow["response"] == "text_reply"
            old_text = row["evidence"]["detail"]["previous_group"]
            assert old_text != old_unobserved
            assert follow["pointer"] == "/messages/1/content" and follow["invocation"] == "inv"
            assert follow["request_evidence"]["span_id"] == follow["output_evidence"]["span_id"] == receiving["spanId"]
            trace = get(base, "trace", id=row["evidence"]["trace_id"])["trace"]
            call, = [c for c in trace["calls"] if c["id"] == follow["call"]]
            with sqlite3.connect(db) as conn:
                run, = conn.execute("select run from traces where id=?", (trace["id"],)).fetchone()
            saved, = [c for c in json.loads(run)["calls"] if c["id"] == follow["call"]]
            assert json.loads(saved["recorded_request"]["body"])["messages"][1]["content"] == RESULT
            assert call["decisions"][0]["id"] == follow["decision"]
            assert STATUS_MESSAGE not in json.dumps(trace)
            if browser:
                subprocess.run(["node", ROOT / "tests/tool-error-browser.mjs", base], check=True)
            for case in ("different payload","different name","reused proposal","result in history",
                         "multiple choices","missing request","overlap"):
                send_traces(base, export(*pair(case, gap=case)))
            exec_span, response = pair("reused execution")
            duplicate = {**deepcopy(exec_span),"spanId":"0000000000000003","status":{"code":1}}
            send_traces(base, export(response, duplicate, exec_span))
            send_traces(base, export(*pair("recovers", output="tool", status="STATUS_CODE_ERROR")))
            send_traces(base, export(*pair("ok", status=1)))
            chat_error = pair("provider failed")[1]
            chat_error["status"] = {"code":2}
            send_traces(base, export(chat_error))
            if sdk:
                sdk_sender(sdk)(base, export(*pair("protobuf")))
            rows = findings(base)
            [group] = rows
            assert group["id"] == early["id"] and group["occurrences"] == 10 + bool(sdk), rows
            assert group["tool_followups"] == {"text_replies": 1 + bool(sdk), "tool_proposals": 1, "unverified": 8}
            for legacy, count in ((old_text, 1 + bool(sdk)), (old_unobserved, 8)):
                original, = get(base, "findings", kind="tool_error", group=legacy)["rows"]
                assert original["id"] == legacy and original["occurrences"] == count
                assert len(get(base, "occurrences", group=legacy)["rows"]) == count
            if browser:
                subprocess.run(["node", ROOT / "tests/tool-error-browser.mjs", base, "grouped-followups"], check=True)
            assert not get(base, "findings", kind="tool_error", user="other")["rows"]
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(execution, receiving))
            assert findings(base) == rows
        redacted = Path(tmp) / "redacted.sqlite"
        with server(binary, redacted) as base:
            send_traces(base, export(execution, receiving))
            send_traces(base, export(*pair("another unnamed execution")))
            row, = findings(base)
            detail = row["evidence"]["detail"]
            assert row["occurrences"] == 2 and row["threads"] == 2
            assert detail["following"] is None and detail["tool"] is None
        with sqlite3.connect(redacted) as conn:
            raw, run = conn.execute("select raw,run from traces where id=?", (trace["id"],)).fetchone()
            for sensitive in [RESULT, STATUS_MESSAGE, "inventory", "I could not check"]:
                assert sensitive not in raw + run
            # A retried export can supply status for snapshots written before it was captured.
            stored = json.loads(raw)
            stored[execution["spanId"]][1].pop("reported_error")
            conn.execute("update traces set raw=? where id=?", (json.dumps(stored),trace["id"]))
        with server(binary, redacted) as base:
            send_traces(base, export(execution))
            assert findings(base)[0]["occurrences"] == 2
        with sqlite3.connect(redacted) as conn:
            raw, = conn.execute("select raw from traces where id=?", (trace["id"],)).fetchone()
            assert json.loads(raw)[execution["spanId"]][1]["reported_error"] is True


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    sdk = sys.argv[sys.argv.index("--sdk-python")+1] if "--sdk-python" in sys.argv else None
    verify(binary, sdk=sdk, browser="--browser" in sys.argv)
    print("Verified tool errors, matched responses, ambiguous handoffs, redaction, retries and restart.")
