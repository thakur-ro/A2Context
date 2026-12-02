"""Validate atomic tool swaps, the unrelated control and recommendation eligibility."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_reference_score import call
from check_sidecar import attrs, export, get, send, send_traces, server


def verify(binary, browser):
    names = ["details", "play", "search", "list"]
    tools = [{"type": "function", "function": {"name": name, "description": name,
              "parameters": {"type": "object"}}} for name in names]
    request = {"messages": [{"role": "user", "content": "Can you find it?"}], "tools": tools}
    output = [{"role": "assistant", "parts": [{"type": "tool_call", "id": "abc",
                                               "name": "play", "arguments": {}}]}]
    span = call(27)
    span["attributes"] += attrs({"gen_ai.tool.definitions": json.dumps(tools),
                                 "a2context.request.body": json.dumps(request),
                                 "gen_ai.output.messages": json.dumps(output)})
    query = dict(trace="otlp:" + span["traceId"], call=span["spanId"], alternative="search")
    with TemporaryDirectory() as folder:
        directory = Path(folder)
        with server(binary, directory / "store.db", "--capture-content", "--retain-days", "365") as base:
            send_traces(base, export(span))
            pack = get(base, "catalog-order-plan", **query)
            evidence = directory / "evidence.json"
            evidence.write_text(json.dumps(pack["evidence"]))
            spec = directory / "case.json"
            path = directory / "plan.json"
            cmd = [binary, "plan-replay", evidence, spec, path]
            for label in ("overlapping", "unbound", "partial"):
                bad = deepcopy(pack["case"])
                target, control = bad["interventions"]
                if label == "overlapping":
                    control["replacement"] = target["replacement"]
                elif label == "unbound":
                    target["pointer"] = control["pointer"]
                else:
                    target["replacement"] += "/function"
                spec.write_text(json.dumps(bad))
                assert subprocess.run(cmd, capture_output=True).returncode != 0, label
            spec.write_text(json.dumps(pack["case"]))
            subprocess.run(cmd, check=True)
            plan = json.loads(path.read_text())
            for arm, order in zip(plan["conditions"], [[0, 1, 2, 3], [0, 2, 1, 3], [3, 1, 2, 0]]):
                assert json.loads(arm["body"]) == dict(request, tools=[tools[i] for i in order])
            for stable in (False, True):
                case = dict(pack["case"], id="catalog-" + str(stable))
                spec.write_text(json.dumps(case))
                next_plan = directory / (case["id"] + ".plan")
                subprocess.run([*cmd[:-1], next_plan], check=True)
                batch = json.loads(next_plan.read_text())
                for arm, name in zip(batch["conditions"], ["play", "search", "play" if stable else "list"]):
                    del arm["body"]
                    arm["trials"] = [{"status": "completed", "choice": {
                        "kind": "tool_call", "label": name, "outcome": {}}}] * 3
                trials = directory / "trials.json"
                trials.write_text(json.dumps({k: batch[k] for k in ("version", "plan_id", "conditions")}))
                report = directory / (case["id"] + ".report")
                subprocess.run([binary, "score-replay", evidence, spec, trials, report], check=True)
                payload = json.loads(report.read_text())
                send(base, "/api/replay-reports", payload, expected=201)
                send(base, "/api/replay-reports", payload, expected=200)
                cards = get(base, "findings", kind="replay")["rows"]
                assert len(cards) == int(stable), cards
                if stable:
                    change = cards[0]["evidence"]["detail"]["catalog_order"]
                    assert change["original"] == "play" and change["alternative"] == "search"
                    assert change["control_pointers"] == ["/tools/0", "/tools/3"]
                    assert change["question_excerpt"] == "Can you find it?"
                    if browser:
                        subprocess.run(["node", Path(__file__).with_name("catalog-order-browser.mjs"),
                                        base, cards[0]["id"]], check=True)

            invocation = {"id": "previous", "type": "function", "function": {"name": "search", "arguments": "{}"}}
            for number, result_id in [(28, "previous"), (29, "unlinked")]:
                messages = request["messages"] + [
                    {"role": "assistant", "tool_calls": [invocation]},
                    {"role": "tool", "tool_call_id": result_id, "content": "Error: unavailable"},
                ]
                normalized = [{"role": "user", "parts": [{"type": "text", "content": "Can you find it?"}]},
                              {"role": "assistant", "parts": [{"type": "tool_call", "id": "previous",
                                                               "name": "search", "arguments": {}}]},
                              {"role": "tool", "parts": [{"type": "tool_call_response", "id": result_id,
                                                          "response": "Error: unavailable"}]}]
                # The provider sent earlier tool calls and results as conversation history.
                earlier = {"id":"earlier", "type":"function", "function":{"name":"list","arguments":"{}"}}
                messages[1:1] = [{"role":"assistant","tool_calls":[earlier]},
                                 {"role":"tool","tool_call_id":"earlier","content":"prior result"}]
                normalized[1:1] = [{"role":"assistant","parts":[{"type":"tool_call","id":"earlier","name":"list","arguments":{}}]},
                                   {"role":"tool","parts":[{"type":"tool_call_response","id":"earlier","response":"prior result"}]}]
                after = call(number)
                after["attributes"] += attrs({"gen_ai.tool.definitions": json.dumps(tools),
                                              "a2context.request.body": json.dumps(dict(request, messages=messages)),
                                              "gen_ai.input.messages": json.dumps(normalized),
                                              "gen_ai.output.messages": json.dumps(output)})
                send_traces(base, export(after))
            runner = "import sys,json; t=json.load(sys.stdin)['tools'][1]; print(json.dumps(dict(kind='tool_call',label=t['function']['name'],outcome={})))"
            def review(budget):
                result = subprocess.run([binary, "review-catalog-order", directory / "store.db", "policy-workflow",
                                         "fixture", str(budget), "--", sys.executable, "-c", runner],
                                        capture_output=True, text=True, check=True)
                return [json.loads(row) for row in result.stdout.splitlines()]
            assert review(8) == [{"reserved_proposals": 0, "budget": 8}]
            job, used = review(18)
            assert job["status"] == "finding" and job["proposals"] == 9
            assert used == {"reserved_proposals": 9, "budget": 18}
            assert review(18) == [used]
            after_card, = [row for row in get(base, "findings", kind="replay")["rows"]
                           if row["evidence"]["detail"]["runner"] == "fixture"]
            result = after_card["evidence"]["detail"]["catalog_order"]["previous_result"]
            assert result == {"tool": "search", "pointer": "/messages/4/content", "excerpt": "Error: unavailable"}


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
