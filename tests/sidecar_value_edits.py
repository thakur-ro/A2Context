"""Verify replay source and output coordinates through import, deduplication and upgrade."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import export, get, send, send_traces, server
from sidecar_tool_order import exchange


def check(binary):
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        db = folder / "sidecar.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(*exchange("quote", "What is the quoted price?")))
            with sqlite3.connect(db) as stored:
                run, = (json.loads(raw) for raw, in stored.execute("SELECT run FROM traces"))
            call, = [c for c in run["calls"] if c.get("recorded_request")]
            decision, = call["decisions"]
            item, = [i for i in call["context"] if i["kind"] == "tool_call_response"]
            body = json.loads(call["recorded_request"]["body"])
            idx = len(body["messages"]) - 1
            original = body["messages"][idx]["content"]
            added = '{"id":"Montréal","price":89}'
            edited = original.rstrip()[:-1] + ", " + added + "]"
            case = dict(version=1, id="appended-quote", runner_id="synthetic", samples=3,
                        location=dict(run_id=run["id"], call_id=call["id"], decision_id=decision["id"]),
                        request=body, match_rule={"kind":"text_capture", "pattern":r"\$([0-9]+)"},
                        interventions=[dict(context_id=item["id"], pointer=f"/messages/{idx}/content",
                                            replacement=edited)])
            def save(name, value):
                (folder / name).write_text(json.dumps(value))
            def cli(*args):
                subprocess.run([binary, *args], cwd=folder, check=True, capture_output=True)
            save("run.json", [run])
            save("case.json", case)
            cli("plan-replay", "run.json", "case.json", "plan.json")
            plan = json.loads((folder / "plan.json").read_text())
            batch = dict(version=1, plan_id=plan["plan_id"], conditions=[])
            for arm in plan["conditions"]:
                quote = 89 if arm["context_ids"] else 70
                trials = [dict(status="completed", choice=dict(kind=decision["kind"], label=decision["label"],
                               outcome=f"Quote {i} was ${quote}.")) for i in range(3)]
                batch["conditions"].append(dict(context_ids=arm["context_ids"],
                                                request_sha256=arm["request_sha256"], trials=trials))
            save("batch.json", batch)
            cli("score-replay", "run.json", "case.json", "batch.json", "report.json")
            report = json.loads((folder / "report.json").read_text())
            for _ in range(2):
                status, _ = send(base, "/api/replay-reports", report, expected=None)
                assert status in (200, 201, 202)
            card, = get(base, "findings", kind="replay")["rows"]
            evidence = card["evidence"]["detail"]["value_edit"]
            assert (evidence["original"], evidence["replacement"], evidence["trials"]) == ("70", "89", 3)
            records = evidence["appended_record"]
            assert records["added"]["row"] == added and records["added"]["field"] == "price"
            assert original.encode()[slice(*records["original"]["bytes"])] == b"70"
            assert edited.encode()[slice(*records["added"]["bytes"])] == b"89"
            assert b"89" == b"Quote 0 was $89."[slice(*evidence["edited_output"]["bytes"])]
            assert card["occurrences"] == 1
        with sqlite3.connect(db) as stored:
            stored.execute("UPDATE observations SET detail=json_remove(detail,'$.value_edit') WHERE kind='replay'")
            stored.execute("PRAGMA user_version=61")
        with server(binary, db, "--capture-content") as base:
            assert get(base, "findings", kind="replay")["rows"] == [card]


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
