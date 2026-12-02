"""Exercise capture-grounded recommendations, comparison scoping and migration."""

from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import attrs, export, get, send, send_traces, server
from sidecar_tool_reference_score import call


TOOL = {"type":"function","function":{"name":"catalog_list","description":"List available collections.",
        "parameters":{"type":"object","properties":{}}}}
QUESTION = {"role":"user","content":"Which records changed?"}
DECLINE = "The available tools cannot retrieve the records."
PROMPT = "Context\nref-abc123: price\nref-dab456: tax\n\n## Citation examples\nEx. (ref-ff9999)"
ANSWER = "Résumé — the fee was recorded (ref-ff9999)."


def span(number, request, answer, *, user="usr", env="dev", proposed=False):
    item = call(number, user=user)
    parts = [{"type":"text","content":answer}]
    if proposed:
        parts.append({"type":"tool_call","id":"abc","name":"catalog_list","arguments":{}})
    item["attributes"] += attrs({"a2context.request.body":json.dumps(request),
                                 "gen_ai.output.messages":json.dumps([{"role":"assistant","parts":parts}]),
                                 "deployment.environment.name":env})
    return item


def check_user_request_locations(binary):
    question = "Quel est le café le plus proche ?"
    input_messages = [{"role": "user", "parts": [{"type": "text", "content": question}]}]

    def example(number, content, field="messages"):
        observed = span(number, {field: [{"role": "user", "content": content}]}, "Two blocks away.")
        observed["attributes"] = [attribute for attribute in observed["attributes"]
                                  if attribute["key"] != "gen_ai.input.messages"]
        observed["attributes"] += attrs({"gen_ai.input.messages": json.dumps(input_messages)})
        return observed

    matched, different = example(301, question), example(302, "A different user message.")
    responses = example(303, question, "input")
    later_tools = []
    end = int(responses["startTimeUnixNano"]) + 1
    responses["endTimeUnixNano"] = str(end)
    for i in range(1, 6):
        later_tools.append({**responses, "spanId": f"{i + 0xabc:016x}",
                            "startTimeUnixNano": str(end + 2*i), "endTimeUnixNano": str(end + 2*i + 1),
                            "attributes": attrs({"gen_ai.conversation.id": "thread-303",
                                "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "lookup",
                                "gen_ai.tool.call.id": str(i), "gen_ai.tool.call.result": "Found."})})
    matching_trace, different_trace = ("otlp:" + row["traceId"] for row in (matched, different))
    responses_trace = "otlp:" + responses["traceId"]
    with TemporaryDirectory() as tmp:
        with server(binary, Path(tmp) / "verified-user.sqlite", "--capture-content") as base:
            send_traces(base, export(matched, different, responses, *later_tools))
            snapshot = get(base, "trace", id=matching_trace, user_messages="recent")
            receipt, = snapshot["user_messages"]
            call, = snapshot["trace"]["calls"]
            assert "recorded_request" not in call
            assert call["context"][0]["id"] == receipt["item"]
            assert receipt["request_evidence"]["span_id"] == matched["spanId"]
            assert receipt["location"] == {"status": "unique", "pointer": "/messages/0/content",
                                            "bytes": [0, len(question.encode())]}
            capture = get(base, "trace", id=responses_trace, user_messages="recent")
            [record] = capture["user_messages"]
            assert record["location"] == {"status": "unique", "pointer": "/input/0/content",
                                           "bytes": [0, len(question.encode())]}
            assert record["request_evidence"]["span_id"] == responses["spanId"]
            assert len(capture["trace"]["calls"]) == 6
            assert all("recorded_request" not in call for call in capture["trace"]["calls"])
            assert get(base, "trace", id=different_trace, user_messages="recent")["user_messages"] == []
        with server(binary, Path(tmp) / "redacted-user.sqlite") as base:
            send_traces(base, export(matched, responses))
            for trace in (matching_trace, responses_trace):
                snapshot = get(base, "trace", id=trace, user_messages="recent")
                assert snapshot["user_messages"] == [] and question not in json.dumps(snapshot, ensure_ascii=False)


def check_instrumented_schema(binary, browser=False):
    schema = {"type": "function", "function": {"name": "lookup", "parameters": {
        "type": "object", "properties": {"sku": {"type": "string"}}, "required": ["sku"]}}}
    key = "llm.tools.0.tool.json_schema"
    declaration = json.dumps(schema)
    args = "llm.output_messages.0.message.tool_calls.0.tool_call.function.arguments"

    def proposal(number, definitions, arguments):
        sample = call(number)
        sample["attributes"] = attrs({
            "openinference.span.kind": "LLM", "llm.model_name": "fixture",
            "llm.output_messages.0.message.role": "assistant",
            "llm.output_messages.0.message.tool_calls.0.tool_call.function.name": "lookup",
            args: json.dumps(arguments), **definitions})
        return sample

    target = proposal(201, {key: declaration}, {})
    batch = export(target, proposal(202, {key: declaration}, {"sku": "mug"}),
                   proposal(203, {key: declaration, "llm.tools.1.tool.json_schema": declaration}, {}),
                   proposal(204, {key: declaration, "llm.tools.1.tool.name": "__REDACTED__"}, {}),
                   proposal(205, {key: "invalid JSON"}, {}))
    def genai(number, declaration, request=None):
        sample = call(number)
        values = {
            "gen_ai.operation.name": "chat", "gen_ai.request.model": "genai-fixture",
            "gen_ai.tool.definitions": json.dumps([declaration]),
            "gen_ai.output.messages": json.dumps([{"role":"assistant","parts":[
                {"type":"tool_call","id":"p1","name":"lookup","arguments":{}}]}])}
        if request is not None:
            values["a2context.request.body"] = json.dumps(request)
        sample["attributes"] = attrs(values)
        return sample

    declared = {"type":"function", **schema["function"]}
    native = genai(206, declared)
    invalid = genai(207, {"content": json.dumps(declared)})
    raw_wins = genai(208, declared, {"messages":[], "tools":[]})
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "instrumented.sqlite"
        flags = ("--capture-content", "--retain-days", "365")
        with server(binary, db, *flags) as base:
            send_traces(base, batch)
            send_traces(base, batch)
            result, = get(base, "findings", kind="missing_tool_argument")["rows"]
            assert result["occurrences"] == 1
            anchor = result["evidence"]
            assert anchor["trace_id"] == "otlp:" + target["traceId"]
            detail = anchor["detail"]
            assert "request_evidence" not in detail
            assert detail["definition_evidence"]["field"] == key
            assert detail["definition_evidence"]["span_id"] == target["spanId"]
            assert detail["proposal_evidence"]["field"] == args
            assert detail["check"]["schema_pointer"] == "/function/parameters/required/0"
            assert detail["check"]["field"] == schema["function"]["parameters"]["required"][0]
            assert get(base, "health")["coverage"]["with_request"] == 0
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind='missing_tool_argument'")
            con.execute("PRAGMA user_version=41")
        with server(binary, db, *flags) as base:
            assert get(base, "findings", kind="missing_tool_argument")["rows"] == [result]
        with server(binary, db, *flags) as base:
            genai_batch = export(native, invalid, raw_wins)
            genai_batch["resourceSpans"][0]["resource"]["attributes"] = attrs({"service.name": "genai-proposals"})
            send_traces(base, genai_batch)
            cards = get(base, "findings", kind="missing_tool_argument")["rows"]
            assert len(cards) == 2 and all(card["occurrences"] == 1 for card in cards)
            native_card, = [card for card in cards if card["evidence"]["trace_id"] == "otlp:" + native["traceId"]]
            detail = native_card["evidence"]["detail"]
            assert detail["definition_evidence"]["field"] == "gen_ai.tool.definitions"
            assert detail["definition_evidence"]["part_index"] == 0
            assert detail["check"]["schema_pointer"] == "/parameters/required/0"
        with sqlite3.connect(db) as con:
            # Simulate the legacy import that flattened a wrapper around a schema-like string.
            tid = "otlp:" + invalid["traceId"]
            old = json.loads(con.execute("SELECT run FROM traces WHERE id=?", (tid,)).fetchone()[0])
            old["calls"][0]["context"][0]["text"] = json.dumps(declared)
            con.execute("UPDATE traces SET run=? WHERE id=?", (json.dumps(old),tid))
            con.execute("DELETE FROM observations WHERE kind='missing_tool_argument'")
            con.execute("PRAGMA user_version=41")
        with server(binary, db, *flags) as base:
            restored = get(base, "findings", kind="missing_tool_argument")["rows"]
            assert sorted(cards,key=lambda c:c["id"]) == sorted(restored,key=lambda c:c["id"])
            if browser:
                script = Path(__file__).with_name("context-claims-browser.mjs")
                for card in restored:
                    subprocess.run(["node", script, base, "", "", card["evidence"]["workflow"]], check=True)
        with server(binary, Path(tmp) / "private.sqlite") as base:
            send_traces(base, batch)
            send_traces(base, export(native))
            assert not get(base, "findings", kind="missing_tool_argument")["rows"]


def check(binary, browser=False):
    check_instrumented_schema(binary, browser)
    offer = {"messages":[QUESTION],"tools":[TOOL]}
    paired = dict(offer, messages=[QUESTION,{"role":"assistant","tool_calls":[
        {"id":"abc","type":"function","function":{"name":"catalog_list","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"abc","content":"returned"}])
    cited = {"messages":[{"role":"user","content":PROMPT}]}
    lookup = deepcopy(TOOL)
    lookup["function"]["parameters"] = {"type":"object","properties":{"item":{"type":"string"}},"required":["item"]}
    declines = [span(1, offer, DECLINE), span(2, offer, DECLINE)]
    exclude = [span(3, dict(offer, tool_choice="none"), DECLINE), span(4, offer, DECLINE, proposed=True),
               span(5, dict(offer, tools=[lookup]), DECLINE), span(6, offer, "I will explain the records."),
               span(7, dict(paired, tools=[lookup]), DECLINE), span(8, cited, "The passage says (ref-abc123)."),
               span(9, cited, "The passage says (ref-ef7777)."),
               span(10, {"messages":[{"role":"user","content":PROMPT.replace("## Citation examples", "More text")}]}, ANSWER),
               span(11, {"messages":[{"role":"system","content":"ref-ff9999: another passage"}, *cited["messages"]]}, ANSWER)]
    instruction = "Use only the supplied documents."
    supplied = "https://docs.example/source"
    added = "https://docs.example/other"
    link_prompt = instruction + "\nFiscalité [source](" + supplied + ")"
    link_reply = f"Résumé\nSource 1: [source]({supplied})\nReference 2: [details]({added})"
    def source_request(text):
        return {"messages":[{"role":"user","content":text}]}
    links = span(17, source_request(link_prompt), link_reply)
    exclude.extend([
        span(18, source_request(link_prompt + " " + added), link_reply),
        span(19, source_request("Do not " + link_prompt), link_reply),
        span(20, dict(source_request(link_prompt), web_search_options={}), link_reply),
        span(21, {"messages":[{"role":"user","content":[{"type":"text","text":link_prompt}]}]}, link_reply),
        span(22, source_request(link_prompt + " " + added + "-longer"), link_reply),
    ])
    target = span(12, cited, ANSWER)
    contract = dict(offer, tools=[lookup])
    missing = span(16, contract, "", proposed=True)
    # No cross-user or changed-catalog example may be returned to the dev report.
    foreign = span(13, paired, "OK", user="another-user")
    changed = span(14, dict(paired,tools=[dict(TOOL,revision=2)]), "OK")
    match = span(15, paired, "OK", env="stage")
    flags = ("--capture-content","--metadata","deployment.environment.name","--retain-days","365")
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "claims.sqlite"
        with server(binary, db, *flags) as base:
            batch = export(*declines, *exclude, target, foreign, changed, missing, links)
            send_traces(base, batch)
            send_traces(base, batch)
            def card(kind, **scope):
                row, = get(base, "findings", kind=kind, user="usr", **scope)["rows"]
                return row
            link_card = card("reference_link")
            assert link_card["occurrences"] == 1 and link_card["evidence"]["call_id"] == links["spanId"]
            detail = link_card["evidence"]["detail"]
            seen, novel = detail["links"]
            def fragment(text, interval):
                a,b = interval
                return text.encode()[a:b].decode()
            assert fragment(link_prompt,detail["instruction_bytes"]) == detail["instruction"]
            assert fragment(link_prompt,seen["input"]["bytes"]) == seen["url"] == supplied
            assert novel["input"] is None and novel["url"] == added
            assert all(fragment(link_reply,r["output_bytes"]) == r["url"] for r in detail["links"])
            proposal = card("missing_tool_argument")
            witness = proposal["evidence"]["detail"]
            assert proposal["occurrences"] == 1 and witness["check"]["argument_pointer"] == "/item"
            def check_args(tool, args, catalog=None):
                return send(base, "/api/sidecar/check-proposal", {
                    "request": {"tools": [tool] if catalog is None else catalog},
                    "tool": "catalog_list", "arguments": args})[1]
            assert check_args(lookup, {}) == witness["check"]
            for value in ({"item":None}, '{"item":0}'):
                assert check_args(lookup, value)["status"] == "no_missing_field_observed"
            for value in (None, "incomplete", []):
                assert check_args(lookup, value)["status"] == "unassessed"
            assert check_args(lookup, {}, [lookup,lookup])["status"] == "unassessed"
            sibling = {"type":"function","name":"search","parameters":{"properties":{"tag":{"type":"string"}}}}
            result = check_args(lookup, {"tag":"x"}, [lookup,sibling])
            assert result["other_declarations"] == [{"field":"tag","tool":"search","pointer":"/tools/1/parameters/properties/tag"}]
            assert check_args(lookup, {"tag":"x"}, [lookup,sibling,sibling])["other_declarations"] == []
            nested = {"properties":{"batches":{"items":{"properties":{"opts":{"required":["a~/b"]}}}}}}
            for tool, path in [
                ({"type":"function","name":"catalog_list","parameters":nested},"parameters"),
                ({"name":"catalog_list","input_schema":nested},"input_schema"),
            ]:
                issue = check_args(tool, {"batches":[{},{"opts":{"other":123}}]})
                assert issue["schema_pointer"] == "/tools/0/" + path + "/properties/batches/items/properties/opts/required/0"
                assert issue["argument_pointer"] == "/batches/1/opts/a~0~1b" and issue["supplied_fields"] == ["other"]
            report = card("capability_claim")
            assert report["occurrences"] == report["threads"] == 2 and report["discovery_example"] is None
            evidence = report["evidence"]["detail"]
            assert evidence["pointer"] == "/tools/0/function" and evidence["reply"] == DECLINE
            send_traces(base, export(match))
            comparison = card("capability_claim")["discovery_example"]
            assert comparison["trace"] == "otlp:" + match["traceId"] and comparison["result"] == "/messages/2"
            assert card("capability_claim", meta_key="deployment.environment.name", meta_value="dev")["discovery_example"] is None
            citation = card("example_citation")
            assert citation["occurrences"] == 1 and citation["evidence"]["trace_id"] == "otlp:" + target["traceId"]
            detail = citation["evidence"]["detail"]
            assert detail["label_count"] == 2 and detail["label_examples"] == ["ref-abc123","ref-dab456"]
            for field, value in [("input_bytes",PROMPT),("output_bytes",ANSWER)]:
                start, end = detail[field]
                assert value.encode()[start:end].decode() == detail["key"] == "ref-ff9999"
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind IN ('example_citation','capability_claim','missing_tool_argument')")
            con.execute("DROP TABLE discovery_uses")
            con.execute("PRAGMA user_version=36")
        with server(binary, db, *flags) as base:
            assert card("missing_tool_argument") == proposal
            assert card("example_citation") == citation
            assert card("capability_claim")["discovery_example"] == comparison
            if browser:
                script = Path(__file__).with_name("context-claims-browser.mjs")
                subprocess.run(["node", script, base, "policy-workflow", "policy-workflow", "policy-workflow", "policy-workflow"], check=True)
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind='missing_tool_argument'")
            con.execute("PRAGMA user_version=37")
        with server(binary, db, *flags) as base:
            assert card("missing_tool_argument") == proposal
            assert card("capability_claim")["discovery_example"] == comparison
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind='reference_link'")
            con.execute("PRAGMA user_version=38")
        with server(binary, db, *flags) as base:
            assert card("reference_link") == link_card
        wrapped = deepcopy(TOOL)
        description = "Returns a list of available collections."
        wrapped["function"]["description"] = "catalog_list() -> list[str]\n\n" + description
        signed = dict(offer, tools=[wrapped])
        with server(binary, db, *flags) as base:
            send_traces(base, export(span(30, signed, DECLINE, user="wrapped")))
            rejected = deepcopy(wrapped)
            rejected["function"]["description"] = "other_tool() -> str\n" + description
            send_traces(base, export(span(31, dict(offer, tools=[rejected]), DECLINE, user="wrapped")))
            def wrapped_card():
                row, = get(base, "findings", kind="capability_claim", user="wrapped")["rows"]
                assert row["occurrences"] == 1 and row["evidence"]["detail"]["description"] == description
                return row
            expected = wrapped_card()
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind='capability_claim'")
            con.execute("PRAGMA user_version=40")
        with server(binary, db, *flags) as base:
            assert wrapped_card() == expected
        with server(binary, Path(tmp)/"redacted.sqlite") as base:
            send_traces(base, batch)
            assert not get(base,"findings")["rows"]
    print("Verified citation offsets, claim and catalog evidence, scope, retries, redaction and v36 migration.")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    check_user_request_locations(binary)
    check(binary, "--browser" in sys.argv[2:])
