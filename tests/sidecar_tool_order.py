"""A tool result must match both the execution and the received message before replay."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from sidecar_tool_errors import pair
from check_sidecar import attrs, export, get, send_traces, server


def exchange(session, question, status=1, mismatch=False, description="Fetch offers", distinct=False):
    payload = '[ {"id":"a","price":70},\n{"id":"b","price":40} ]'
    if distinct:
        payload = payload.replace('"id":"a"', '"id":"c"')
    execution, receiver = pair(session, status=status, result=payload)
    body = json.loads(next(a["value"]["stringValue"] for a in receiver["attributes"]
                           if a["key"] == "a2context.request.body"))
    body["tools"] = [{"type":"function","function":{"name":"inventory","description":description,"parameters":{"type":"object"}}}]
    messages = body["messages"]
    messages.insert(0, {"role":"user","content":question})
    if mismatch:
        messages[-1]["content"] = payload.replace("70", "71")
    invocation = dict(type="tool_call", name="inventory", id="inv", arguments={})
    parts = [{"role":"user","parts":[{"type":"text","content":question}]},
             {"role":"assistant","parts":[invocation]},
             {"role":"tool","parts":[{"type":"tool_call_response","id":"inv","response":messages[-1]["content"]}]}]
    receiver["attributes"] = attrs({"gen_ai.operation.name":"chat", "gen_ai.request.model":"fixture",
                                "gen_ai.conversation.id":session, "a2context.request.body":json.dumps(body),
                                "gen_ai.input.messages":json.dumps(parts), "gen_ai.output.messages":json.dumps([
                                    {"role":"assistant","parts":[{"type":"text","content":"The quote is $70."}]}])})
    return execution, receiver


def check(binary):
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        db = folder / "sidecar.sqlite"
        worker = [binary,"review-tool-order",db,"policy-workflow","synthetic","6","--",sys.executable,__file__,"sample"]
        execution, receiver = exchange("regular", "What is the lowest quote?")
        controls = [exchange("ordered", "What is the first listed price?"),
                    exchange("failed", "What is the lowest quote?", status=2),
                    exchange("mismatch", "What is the lowest quote?", mismatch=True)]
        with server(binary,db,"--capture-content") as base:
            send_traces(base,export(receiver,*(s for pair in controls for s in pair)))
            assert json.loads(subprocess.check_output(worker))["reserved_proposals"] == 0
            send_traces(base,export(execution))
            subprocess.run(worker,check=True,capture_output=True)
            card, = get(base,"findings",kind="replay")["rows"]
            order = card["evidence"]["detail"]["tool_record_order"]
            assert (order["original"],order["reversed"],order["records"],order["trials"]) == (70,40,2,3)
            assert order["field_matches"]["original"]["pointer"] == "/0/price"
            assert order["field_matches"]["reversed"]["pointer"] == "/1/price"
            assert order["execution"] == execution["spanId"] and order["pointer"] == "/messages/2/content"
            previous = card["evidence"]["detail"]["previous_group"]
            group = card["id"]
            send_traces(base, export(*exchange("another", "Which quote is lowest?", distinct=True),
                                     *exchange("new-schema", "Which quote is lowest?", description="Fetch current offers")))
            worker[5] = "18"
            subprocess.run(worker,check=True,capture_output=True)
            cards = get(base,"findings",kind="replay")["rows"]
            assert sorted(c["threads"] for c in cards) == [1,2]
            merged, = [c for c in cards if c["id"] == group]
            assert merged["threads"] == merged["traces"] == 2
            assert merged["quote_checks"] == {"different":0,"matched":0,"unreviewed":2}
            occurrences = get(base,"occurrences",group=group,by_thread=1)["rows"]
            assert {row["thread"] for row in occurrences} == {"regular","another"}
            legacy, = get(base,"findings",group=previous)["rows"]
            assert legacy["id"] == previous and legacy["threads"] == 2
            assert {r["thread"] for r in get(base,"occurrences",group=previous)["rows"]} == {"regular","new-schema"}
            thread_key = next(r["thread_key"] for r in occurrences if r["thread"]=="regular")
            exact, = get(base,"findings",group=previous,thread=thread_key)["rows"]
            assert exact["evidence"]["thread"] == "regular" and exact["threads"] == 1
            record = [binary,"record-quote-reference",db]
            for row in occurrences:
                disagree = row["thread"] == "regular"
                ref = dict(trace=row["trace"],call=row["call"],replay=row["detail"]["measurement"]["replay_id"],
                           expected=40 if disagree else 70, pointer="/1/price" if disagree else "/0/price",basis="Synthetic offer inventory")
                invalid = subprocess.run(record,input=json.dumps({**ref,"expected":91}),text=True,capture_output=True)
                assert invalid.returncode != 0
                for _ in range(2):
                    subprocess.run(record,input=json.dumps(ref),text=True,check=True,capture_output=True)
            current, = get(base,"findings",group=group)["rows"]
            assert current["quote_checks"] == {"different":1,"matched":1,"unreviewed":0}
            scoped, = get(base,"findings",group=group,thread=thread_key)["rows"]
            assert scoped["quote_checks"] == {"different":1,"matched":0,"unreviewed":0}
            cards = get(base,"findings",kind="replay")["rows"]
        with sqlite3.connect(db) as conn:
            conn.execute("update observations set detail=json_remove(detail,'$.tool_record_order.field_matches') where kind='replay'")
            conn.execute("pragma user_version=54")
        with server(binary,db,"--capture-content") as base:
            assert json.loads(subprocess.check_output(worker))["reserved_proposals"] == 18
            assert get(base,"findings",kind="replay")["rows"] == cards


if __name__ == "__main__":
    if sys.argv[1] == "sample":
        request = json.load(sys.stdin)
        price = json.loads(request["messages"][-1]["content"])[0]["price"]
        print(json.dumps(dict(kind="model_output", label="Model answer", outcome=f"The quote is ${price}.")))
    else:
        check(Path(sys.argv[1]).resolve())
