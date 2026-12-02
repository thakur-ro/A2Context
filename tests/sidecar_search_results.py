"""Distinguish a reported empty search from an absent list through the live sidecar."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import attrs, case_span, export, get, send_traces, server


def search(n, user, documents):
    span = case_span("search-results", "undeclared", n, shift=0)
    fields = {"openinference.span.kind":"RETRIEVER", "session.id":f"session-{n}", "user.id":user}
    if documents is not None:
        fields["output.value"] = json.dumps({"documents":documents})
    span["attributes"] = attrs(fields)
    return span


def verify(binary, browser):
    empty = search(1, "alice", [])
    spans = [empty, search(2, "alice", [{"text":"private passage"}]), search(3, "alice", None),
             search(4, "bob", [])]
    trace_id = "otlp:" + empty["traceId"]
    with TemporaryDirectory() as folder:
        for content in (False, True):
            db = Path(folder) / f"{content}.sqlite"
            flags = ["--retain-days","365"] + (["--capture-content"] if content else [])
            with server(binary, db, *flags) as base:
                send_traces(base, export(*spans))
                send_traces(base, export(*spans))
                counts = get(base, "search-results", workflow="policy-workflow", user="alice")
                assert counts == {"empty":1, "nonempty":1, "unknown":1,
                                  "examples":[{"trace":trace_id,"call":empty["spanId"],"field":"output.value#/documents"}]}, counts
                assert get(base,"search-results",workflow="other")["empty"] == 0
                assert get(base,"search-results",trace=trace_id,call="other")["empty"] == 0
                assert get(base,"search-results",before="2020-01-01")["empty"] == 0
                summary = get(base,"summary",workflow="policy-workflow",user="alice")
                assert summary["search_results"] == {k:v for k,v in counts.items() if k != "examples"}
                if browser and not content:
                    subprocess.run(["node",Path(__file__).with_name("search-results-browser.mjs"),base,trace_id,empty["spanId"]],check=True)
            with sqlite3.connect(db) as stored:
                if not content:
                    assert all("private passage" not in raw for raw, in stored.execute("SELECT raw FROM traces"))
                # v80 omitted the normalized counts. Only retained source telemetry can restore one.
                stored.execute("DELETE FROM search_results")
                for tid,raw,run in list(stored.execute("SELECT id,raw,run FROM traces")):
                    saved = json.loads(run)
                    for call in saved["calls"]:
                        call["retrieval"].pop("reported_count",None)
                    archive = json.loads(raw)
                    for _,span in archive.values():
                        span.pop("retrieval_count",None)
                    stored.execute("UPDATE traces SET run=?,raw=? WHERE id=?",(json.dumps(saved),json.dumps(archive),tid))
                stored.execute("PRAGMA user_version=80")
            with server(binary,db,*flags) as base:
                restored=get(base,"search-results",user="alice")
                if content:
                    assert restored == counts
                else:
                    assert restored == {"empty":0,"nonempty":0,"unknown":3,"examples":[]}
            with sqlite3.connect(db) as stored:
                stored.execute("UPDATE traces SET seen=0 WHERE id=?",(trace_id,))
            with server(binary,db,*flags) as base:
                assert get(base,"search-results",user="alice")["empty"] == 0


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(),"--browser" in sys.argv)
