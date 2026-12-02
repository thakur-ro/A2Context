"""Exercise a controlled tool follow-through replay through OTLP and the dashboard API."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_errors import pair
from check_sidecar import attrs, export, get, send_traces, server


def exchange(case, received='{"warehouse":"A"}'):
    execution, reply = pair(case, status=1, result='{"warehouse":"A","controls_url":"/view"}')
    fields = {a["key"]: a["value"]["stringValue"] for a in reply["attributes"]}
    body = json.loads(fields["a2context.request.body"])
    body["messages"][:0] = [
        {"role":"system","content":"Read warehouse records using the available tools."},
        {"role":"user","content":"How much stock is held locally?"},
    ]
    body["messages"][-1]["content"] = received
    definitions = [{"type":"function","function":{"name":name,"parameters":{"type":"object"}}}
                   for name in ("inventory", "check_stock")]
    body["tools"] = definitions
    parts = [{"role":m["role"],"parts":[{"type":"text","content":m["content"]}]} for m in body["messages"][:2]]
    parts += [{"role":"assistant","parts":[{"type":"tool_call","id":"inv","name":"inventory","arguments":{}}]},
              {"role":"tool","parts":[{"type":"tool_call_response","id":"inv","response":received}]}]
    fields.update({"a2context.request.body":json.dumps(body), "gen_ai.input.messages":json.dumps(parts),
                   "gen_ai.tool.definitions":json.dumps(definitions)})
    reply["attributes"] = attrs(fields)
    return execution, reply


def replay_rows(base):
    return [row for row in get(base,"findings",kind="replay")["rows"]
            if "follow_through" in row["evidence"]["detail"]]


def check(binary):
    with TemporaryDirectory() as tmp:
        database = Path(tmp) / "replay.sqlite"
        with server(binary,database,"--capture-content") as base:
            bad = exchange("invalid-result", '{"warehouse":"wrong"}')
            execution, reply = exchange("observed")
            send_traces(base,export(*bad,reply))
            scope = {"trace":"otlp:"+reply["traceId"], "call":reply["spanId"]}
            assert get(base,"proposal-experiments",**scope) == {"experiments":[]}
            worker = [binary,"review-follow-through",database,"policy-workflow","fixture","4",
                      "--",sys.executable,__file__,"sample"]
            assert json.loads(subprocess.check_output(worker))["reserved_proposals"] == 0
            send_traces(base,export(execution))
            plans = get(base,"proposal-experiments",**scope)
            experiment, = plans["experiments"]
            assert experiment["kind"] == "follow_through" and experiment["proposal_limit"] == 4
            assert experiment["case"]["location"]["run_id"] == scope["trace"]
            assert experiment["case"]["location"]["call_id"] == scope["call"]
            assert plans["evidence"][0]["id"] == scope["trace"]
            checked = subprocess.check_output(worker).splitlines()
            assert json.loads(checked[0])["status"] == "finding"
            assert json.loads(checked[1])["reserved_proposals"] == 4
            card, = replay_rows(base)
            change = card["evidence"]["detail"]["follow_through"]
            assert (change["baseline_proposals"],change["edited_proposals"],change["tool"]) == (0,2,"check_stock")
            assert change["delivery"] == "matching_fields"
            assert change["execution"]["call"] == execution["spanId"]
            assert change["received"]["evidence"]["message_index"] == 3
            assert change["instruction_source"]["message_index"] == 0
            assert json.loads(subprocess.check_output(worker))["reserved_proposals"] == 4

            repeated = [*worker[:4], "repeat-proposal", *worker[5:-1], "repeat"]
            assert json.loads(subprocess.check_output(repeated).splitlines()[0])["status"] == "inconclusive"
            assert replay_rows(base) == [card]

            # A late follow-up means the replay no longer describes the last recorded reply.
            later = deepcopy(reply)
            later["spanId"] = "0000000000000003"
            for key in ("startTimeUnixNano","endTimeUnixNano"):
                later[key] = str(int(later[key]) + 1000)
            send_traces(base,export(later))
            assert not replay_rows(base)
            assert not get(base,"findings",kind="replay")["rows"]


if __name__ == "__main__":
    mode = sys.argv[1]
    if mode in {"sample", "repeat"}:
        body = json.load(sys.stdin)
        if "issue its tool call" in body["messages"][0]["content"]:
            name, args = ("inventory", {}) if mode == "repeat" else ("check_stock", {"warehouse":"A"})
            print(json.dumps(dict(kind="tool_call",label=name,outcome=args)))
        else:
            print(json.dumps(dict(kind="model_output",label="Model answer",outcome="I can check the stock.")))
    else:
        check(Path(mode).resolve())
