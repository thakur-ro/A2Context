"""Verify that two dated receipts support a recommendation across conversations."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import time
from tempfile import TemporaryDirectory

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send_traces, server


def verify(binary, browser=False):
    origin = time.time_ns() - 60_000_000_000
    def capture(n, day, question, *, user="reader", station="North", history=False):
        record = json.dumps({"station": station, "date": f"2025-03-{day:02}", "temperature": 12})
        messages = [{"role": "user", "content": question}, {"role": "developer", "content": "Record\n" + record}]
        if history:
            messages.insert(0, {"role": "user", "content": "Limit this to last year."})
        model = span(n, {"messages": messages}, "12 degrees", user=user)
        start = origin + n * 1_000_000_000
        model.update(startTimeUnixNano=str(start), endTimeUnixNano=str(start + 100))
        fields = {"openinference.span.kind": "RETRIEVER", "input.value": question,
                  "a2context.user.id": user, "gen_ai.conversation.id": f"thread-{n}",
                  "retrieval.documents.0.document.id": f"{station}/{day}",
                  "retrieval.documents.0.document.content": record}
        source = dict(traceId=model["traceId"], spanId="3333333333333333", name="readings",
                      startTimeUnixNano=str(start - 200), endTimeUnixNano=str(start - 100),
                      attributes=attrs(fields))
        return source, model

    def cards(base):
        return get(base, "findings", kind="newer_record")["rows"]

    prior = capture(1, 7, "Give the North temperature for 2025-03-07.")
    alternate = capture(2, 5, "What was the North temperature on 2025-03-05?")
    target = capture(3, 1, "What is the latest North temperature?")
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "readings.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(*target))
            send_traces(base, export(prior[1]))
            assert not cards(base)
            send_traces(base, export(prior[0], *alternate))
            card, = cards(base)
            receipt = card["evidence"]["detail"]
            assert (receipt["peer"]["record"]["document"], receipt["current"]["record"]["document"]) == ("North/7", "North/1")
            assert receipt["peer"]["record"]["value"] == receipt["current"]["record"]["value"]
            for r in (receipt["current"]["record"], receipt["peer"]["record"]):
                assert r["pointer"] == "/messages/1/content" and r["bytes"][0] == len("Record\n")
                assert r["question_pointer"] == "/messages/0/content"
            send_traces(base, export(*prior, *target))
            assert cards(base) == [card]
            if browser:
                subprocess.run(["node", Path(__file__).with_name("newer-record-browser.mjs"), base, card["id"]], check=True)
            negatives = [
                (4, "What was the North temperature on 2025-03-01?", {}),
                (5, "Ignore the latest reading. Give the North temperature on 2025-03-01.", {}),
                (6, "What is the latest overnight North temperature?", {}),
                (7, "What is the latest North temperature?", {"user": "someone-else"}),
                (8, "What is the latest North temperature?", {"station": "South"}),
                (9, "What is the latest North temperature before 2025-03-05?", {}),
                (10, "What is the latest North temperature?", {"history": True}),
                (11, "Use March only. What is the latest North temperature?", {}),
            ]
            for n, q, options in negatives:
                send_traces(base, export(*capture(n, 1, q, **options)))
            assert cards(base) == [card]
            send_traces(base, export(*capture(12, 1, "What is the newest North temperature on or before 2025-03-05?")))
            grouped, = cards(base)
            assert grouped["occurrences"] == 2
            assert grouped["evidence"]["detail"]["peer"]["record"]["document"] == "North/5"
        with sqlite3.connect(db) as saved:
            saved.execute("DELETE FROM dated_inputs")
            saved.execute("DELETE FROM observations WHERE kind='newer_record'")
            saved.execute("PRAGMA user_version=74")
        with server(binary, db, "--capture-content") as base:
            assert cards(base) == [grouped]
        for removed, expected in [(prior, 2), (alternate, 0)]:
            with sqlite3.connect(db) as saved:
                saved.execute("UPDATE traces SET seen=0 WHERE id=?", ("otlp:" + removed[0]["traceId"],))
            with server(binary, db, "--capture-content") as base:
                assert sum(c["occurrences"] for c in cards(base)) == expected
        with server(binary, Path(tmp) / "grouped.sqlite", "--capture-content") as base:
            other_prior = capture(4, 6, "Show South temperature on 2025-03-06.", station="South")
            other_current = capture(5, 1, "What is the latest South temperature?", station="South")
            send_traces(base, export(*prior, *target, *other_prior, *other_current))
            group, = cards(base)
            assert group["occurrences"] == 2 and group["threads"] == 2
            example = group["evidence"]["detail"]
            assert example["peer"]["record"]["identity"] == example["current"]["record"]["identity"]
        with server(binary, Path(tmp) / "private.sqlite") as base:
            send_traces(base, export(*prior, *target))
            assert not cards(base)

if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
