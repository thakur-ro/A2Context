"""Check a quoted extremum against records in the model request."""
import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_order import exchange
from check_sidecar import attrs, export, get, send_traces, server


def receiver(case, reply, rows, *, question="What is the largest file in bytes?", gap=False):
    _, span = exchange(case, question)
    fields = {a["key"]: a["value"]["stringValue"] for a in span["attributes"]}
    body = json.loads(fields["a2context.request.body"])
    parts = json.loads(fields["gen_ai.input.messages"])
    payload = json.dumps(rows)
    body["messages"][-1]["content"] = "[]" if gap else payload
    parts[-1]["parts"][0]["response"] = payload
    fields.update({"a2context.request.body":json.dumps(body), "gen_ai.input.messages":json.dumps(parts),
                   "gen_ai.output.messages":json.dumps([{"role":"assistant","parts":[{"type":"text","content":reply}]}])})
    span["attributes"] = attrs(fields)
    return span


def check(binary):
    rows = [{"file":{"Bytes":n}} for n in [21,37]]
    wrong = "The largest café file is 52 bytes."
    exact = receiver("absent",wrong,rows)
    controls = [receiver("present",wrong.replace("52","37"),rows),
                receiver("bounded","The largest file is under 52 bytes.",rows),
                receiver("estimated","The largest file is ~52 bytes.",rows),
                receiver("decimal","The largest file is 4.52 bytes.",rows),
                receiver("unit only in parent",wrong,[{"bytes":{"sampleCount":12}}]),
                receiver("ambiguous",wrong,[{"Bytes":21,"file":{"Bytes":21}}]),
                receiver("missing",wrong,[*rows,{"file":{}}]),
                receiver("echo",wrong,rows,question="Which file under 52 bytes is largest?"),
                receiver("changed payload",wrong,rows,gap=True)]
    with TemporaryDirectory() as tmp:
        db = Path(tmp)/"content.sqlite"
        with server(binary, db, "--capture-content") as base:
            send_traces(base, export(*controls, exact))
            send_traces(base, export(exact))
            card, = get(base,"findings",kind="missing_quantity")["rows"]
            claim = card["evidence"]["detail"]["claim"]
            assert card["occurrences"] == 1 and card["evidence"]["thread"] == "absent"
            assert claim["claimed"] == 52 and claim["values"] == [21,37] and not claim["present"]
            a,b = claim["bytes"]
            assert wrong.encode()[a:b] == b"52" and claim["field"] == "/file/Bytes"
            assert claim["pointer"] == "/messages/2/content"
        with sqlite3.connect(db) as con:
            con.execute("delete from observations where kind='missing_quantity'")
            con.execute("pragma user_version=56")
        with server(binary, db, "--capture-content") as base:
            assert get(base,"findings",kind="missing_quantity")["rows"] == [card]
        with server(binary, Path(tmp)/"metadata.sqlite") as base:
            send_traces(base, export(exact))
            assert not get(base,"findings",kind="missing_quantity")["rows"]


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
