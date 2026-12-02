"""Derive an empty passage section from actual request bytes across separate conversations."""
import json
from pathlib import Path
import sqlite3
import sys
import tempfile

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send_traces, server


def session(n, *, filled=False, user="usr", question=None, reply=None):
    question = question or f"Où est le quai {n}?"
    document = f"Le quai numéro {n} est ouvert."
    text = question + "\nPassages reçus\n" + (document + "\n" if filled else "") + "Fin."
    answer = reply if reply is not None else (f"Quai {n}" if filled else "Inconnu")
    model = span(n, {"messages": [{"role": "user", "content": text}]}, answer, user=user)
    start = int(model["startTimeUnixNano"])
    fields = {"openinference.span.kind": "RETRIEVER", "input.value": question,
              "gen_ai.conversation.id": f"thread-{n}", "a2context.user.id": user}
    if filled:
        fields["retrieval.documents.0.document.content"] = document
    source = dict(traceId=model["traceId"], spanId="3333333333333333", name="search",
                  startTimeUnixNano=str(start - 2000), endTimeUnixNano=str(start - 1000),
                  attributes=attrs(fields))
    return model, source


def verify(binary):
    with tempfile.TemporaryDirectory() as folder:
        db = Path(folder) / "slots.sqlite"
        def cards(base):
            return get(base, "findings", kind="retrieval_slot")["rows"]

        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            # Three identical questions count once. Other users cannot fill the missing quorum.
            for i in range(1, 6):
                send_traces(base, export(*session(i, filled=True)))
            for i in (6, 7, 8):
                send_traces(base, export(*session(i, question="Quel quai?")))
            for i in (9, 10, 11):
                send_traces(base, export(*session(i, user="other")))
            assert not cards(base)
            send_traces(base, export(*session(12)))
            model, source = session(13)
            send_traces(base, export(model))
            assert not cards(base)
            send_traces(base, export(source))
            card, = cards(base)
            detail = card["evidence"]["detail"]
            assert (card["traces"], detail["filled_same"], detail["filled"], detail["blank"]) == (3, 0, 5, 3)
            assert detail["byte"] == len((detail["question"] + "\nPassages reçus\n").encode())
            assert detail["peer"]["documents"] == 1 and detail["peer"]["bytes"][0] < detail["peer"]["bytes"][1]
            assert detail["peer"]["excerpt"].startswith("Le quai numéro")
            send_traces(base, export(source, model))
            assert cards(base) == [card]

        # Rebuild the index as an upgraded installation would.
        with sqlite3.connect(db) as stored:
            stored.execute("DELETE FROM retrieval_slot_inputs")
            stored.execute("DELETE FROM observations WHERE kind='retrieval_slot'")
            stored.execute("PRAGMA user_version=64")
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            assert cards(base) == [card]
            send_traces(base, export(*session(14, reply="Autre réponse")))
            assert not cards(base)

        with sqlite3.connect(db) as stored:
            stored.execute("UPDATE traces SET seen=0 WHERE id=?", ("otlp:" + session(14)[0]["traceId"],))
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            assert cards(base) == [card]
        with sqlite3.connect(db) as stored:
            stored.execute("UPDATE traces SET seen=0 WHERE id=?", (detail["peer"]["trace"],))
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            assert not cards(base)
            same = [item for n in range(20, 28) for item in session(n, filled=n<25, user="third", reply="Idem")]
            send_traces(base, export(*same))
            assert not cards(base)

        with server(binary, Path(folder) / "redacted.sqlite", "--retain-days", "365") as base:
            for i in range(1, 9):
                send_traces(base, export(*session(i, filled=i<=5)))
            assert not cards(base)
        with sqlite3.connect(Path(folder) / "redacted.sqlite") as stored:
            assert stored.execute("SELECT COUNT(*) FROM retrieval_slot_inputs").fetchone() == (0,)

if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve())
