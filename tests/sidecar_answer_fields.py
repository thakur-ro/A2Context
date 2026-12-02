"""Follow the question and the returned scalar to two exact cells in the captured message."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send_traces, server


def pair(number, rows, question, answer, *, retrieval=False):
    document = [json.dumps(row, ensure_ascii=False) if isinstance(row, dict) else row for row in rows]
    lines = [f"Row {i} {v}" if retrieval else v for i, v in enumerate(document, 1)]
    text = "\n".join([*lines, question])
    call = span(number, {"messages": [{"role": "user", "content": text}]}, answer)
    if not retrieval:
        return text, [call]
    fields = {"openinference.span.kind":"RETRIEVER", "input.value":question,
              "gen_ai.conversation.id":f"thread-{number}", "a2context.user.id":"usr"}
    for i, line in enumerate(lines):
        fields[f"retrieval.documents.{i}.document.id"] = f"source-{i}"
        fields[f"retrieval.documents.{i}.document.content"] = line
    start = int(call["startTimeUnixNano"])
    ret = dict(traceId=call["traceId"], spanId="3333333333333333", name="search",
               startTimeUnixNano=str(start-1000), endTimeUnixNano=str(start-500), attributes=attrs(fields))
    return text, [ret, call]


def verify(binary, browser=False):
    with tempfile.TemporaryDirectory() as folder:
        db = Path(folder) / "fields.sqlite"
        q = "Which café had the largest floor area?"
        record = {"Café":'Jardin "Été"', "Area":"84 m²"}
        rows = [record, {"Café":"Le port", "Area":"48 m²"}]
        cards = lambda base: get(base, "findings", kind="answer_field")["rows"]
        with server(binary, db, "--capture-content", "--retain-days","365") as base:
            for n, retrieval in enumerate([True, False],1):
                text, spans = pair(n,rows,q,"84 m²",retrieval=retrieval)
                send_traces(base,export(*spans))
                send_traces(base,export(*spans))
                c=next(c for c in cards(base) if c["evidence"]["trace_id"]=="otlp:"+spans[-1]["traceId"])
                d=c["evidence"]["detail"]
                def part(bounds):return text.encode()[slice(*bounds)].decode()
                assert d["question_pointer"]==d["cell"]["pointer"]=="/messages/0/content"
                assert part(d["question_bytes"])=="café" and d["requested"]=="Café"
                assert json.loads(part(d["cell"]["bytes"]))==d["answer"]=="84 m²"
                assert json.loads(part(d["cell"]["neighbor_bytes"]))==record["Café"]
                assert d["cell"]["document"]==("source-0" if retrieval else None)
                assert c["occurrences"]==1
            excluded = [
                ([{"College":"College of Northport","Enrollment":715}],"What was the College of Northport’s enrollment?","715"),
                (rows,q,"Le port"), (rows,q,"42"), (rows,"How large is the café?","84 m²"),
                ([*rows,record],q,"84 m²"), ([*rows,{"Other":"x"}],q,"84 m²"),
                ([{"Café":"West","Café (owner)":"Pierre"}],q,"Pierre"),
                ([{"Café":"84 M²","Area":"84 m²"}],q,"84 m²"),
                (['{"Café":"East","Café":"West","Area":"84 m²"}'],q,"84 m²"),
            ]
            for n, (docs,question,reply) in enumerate(excluded,5):
                send_traces(base,export(*pair(n,docs,question,reply)[1]))
            before=cards(base)
            assert len(before)==2 and all(c["occurrences"]==1 for c in before)
            browser_check = ["node", Path(__file__).with_name("answer-field-browser.mjs")]
            if browser:
                first = before[0]
                evidence = first["evidence"]
                subprocess.run([*browser_check, base, first["id"], evidence["trace_id"], evidence["call_id"]], check=True)
            completed = get(base, "health")["coverage"]["with_request_and_output"]
            _, (full,) = pair(20, rows, q, "Le port")
            partial = dict(full, attributes=[a for a in full["attributes"] if a["key"] != "gen_ai.output.messages"])
            send_traces(base, export(partial))
            coverage = get(base, "health")["coverage"]
            assert coverage["with_request"] == completed + 1
            assert coverage["with_request_and_output"] == completed
            # Once exported, a span is immutable. A later call in the trace can finish normally.
            full = dict(full, spanId="2222222222222222")
            for _ in range(2):
                send_traces(base, export(full))
                coverage = get(base, "health")["coverage"]
                assert coverage["with_request_and_output"] == completed + 1
                assert coverage["with_request"] == completed + 2
        if browser:
            with server(binary, Path(folder)/"stream.sqlite", "--capture-content", "--retain-days", "365") as base:
                send_traces(base, export(partial))
                subprocess.run([*browser_check, base], check=True)
        with sqlite3.connect(db) as stored:
            stored.execute("DELETE FROM observations WHERE kind='answer_field'")
            stored.execute("ALTER TABLE traces DROP COLUMN paired_outputs")
            stored.execute("PRAGMA user_version=65")
        with server(binary,db,"--capture-content","--retain-days","365") as base:
            assert cards(base)==before
            assert get(base, "health")["coverage"]["with_request_and_output"] == completed + 1
        with server(binary, Path(folder)/"metadata.sqlite","--retain-days","365") as base:
            send_traces(base,export(*pair(1,rows,q,"84 m²")[1]))
            assert not cards(base)
            assert get(base, "health")["coverage"]["with_request_and_output"] == 0

if __name__=="__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
