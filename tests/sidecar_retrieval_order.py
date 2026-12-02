"""Exercise replay budgeting, deduplication, observed order effects and their request evidence."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send, send_traces, server

ROWS = ['Résumé {"city":"Lyon","population":"300"}', 'Fiche {"city":"Paris","population":"500"}']
QUESTION = "How many cities are in this district?"


def conversation(n, docs=ROWS, separator="\n", question=QUESTION):
    text = "Records\n" + separator.join(docs) + "\n" + question
    message = {"role": "user", "content": text}
    model = span(n, {"messages": [message]}, "300")
    model["attributes"] += attrs({"gen_ai.input.messages": json.dumps([
        {"role": "user", "parts": [{"type": "text", "content": text}]}])})
    start = int(model["startTimeUnixNano"])
    fields = {"openinference.span.kind": "RETRIEVER", "input.value": question, "gen_ai.conversation.id": f"thread-{n}"}
    for i, doc in enumerate(docs):
        fields[f"retrieval.documents.{i}.document.id"] = f"city-{i}"
        fields[f"retrieval.documents.{i}.document.content"] = doc
    retrieval = {"traceId": model["traceId"], "spanId": "abcde00000000001", "name": "Search",
                 "startTimeUnixNano": str(start - 2000), "endTimeUnixNano": str(start - 1000),
                 "attributes": attrs(fields)}
    return model, retrieval


def verify_document_change(binary, folder, browser):
    model, retrieval = conversation(220)
    removed = "Vérification required. "
    source_field = "retrieval.documents.0.document.content"
    next(a for a in retrieval["attributes"] if a["key"] == source_field)["value"]["stringValue"] = removed + ROWS[0]
    model["attributes"] = [a for a in model["attributes"] if a["key"] != "gen_ai.output.messages"]
    model["attributes"] += attrs({"input.documents.0.document.id": "city-0",
                                  "input.documents.0.document.content": ROWS[0]})
    query = {"id": "otlp:" + model["traceId"], "call": model["spanId"]}
    with server(binary, folder / "document-change.sqlite", "--capture-content") as base:
        send_traces(base, export(retrieval, model))
        evidence = get(base, "trace", **query)
        inference = next(c for c in evidence["trace"]["calls"] if c["id"] == model["spanId"])
        assert not inference.get("decisions")
        pair, = evidence["retrieval_evidence"]["delivered_documents"]
        assert pair["document_identity"] == "city-0" and not pair["text_matches"]
        assert pair["retrieval_evidence"]["span_id"] == retrieval["spanId"]
        assert pair["request_location"]["pointer"] == "/messages/0/content"
        assert pair["change"] == {
            "retrieved": {"bytes": [0, len(removed.encode())], "excerpt": removed, "truncated": False},
            "request": {"bytes": [8, 8], "excerpt": "", "truncated": False},
        }
        assert not get(base, "findings")["rows"]
        if browser:
            subprocess.run(["node", Path(__file__).with_name("retrieval-order-browser.mjs"),
                            base, "thread-220", "document-change"], check=True)
    with server(binary, folder / "redacted-change.sqlite") as base:
        send_traces(base, export(retrieval, model))
        evidence = get(base, "trace", **query)
        assert not evidence["retrieval_evidence"].get("delivered_documents")
        assert removed not in json.dumps(evidence, ensure_ascii=False)


def verify_text_readout(binary, base, folder, db, trace, browser):
    with sqlite3.connect(db) as conn:
        run = json.loads(conn.execute("SELECT run FROM traces WHERE id=?", (trace,)).fetchone()[0])
        report, = conn.execute("SELECT body FROM reports WHERE trace_id=? AND kind='replay-reports'", (trace,)).fetchone()
    evidence, original, rule, scored = [folder / name for name in ("evidence.json","original.json","rule.json","scored.json")]
    evidence.write_text(json.dumps([run]))
    original.write_text(report)
    rule.write_text(json.dumps({"kind":"text_capture","pattern":"^([35])00$"}))
    subprocess.run([binary,"rescore-replay",evidence,original,rule,"first-digit",scored],check=True,capture_output=True)
    code, _ = send(base,"/api/replay-reports",json.loads(scored.read_text()),expected=None)
    assert code in (200,201,202)
    card, = [c for c in get(base,"findings",kind="replay")["rows"] if "passage_order" in c["evidence"]["detail"]]
    order = card["evidence"]["detail"]["passage_order"]
    assert [(r["id"],r["before"],r["after"]) for r in order["moved"]] == [("city-1",2,1),("city-0",1,2)]
    for arm, text in (("baseline","300"),("variant","500")):
        quote = order["readout"][arm]
        assert text.encode()[slice(*quote["bytes"])].decode() == quote["value"] == text[0]
        assert quote["before"] + quote["value"] + quote["after"] == text
    if browser:
        subprocess.run(["node",Path(__file__).with_name("retrieval-order-browser.mjs"),base,card["id"],"passages"],check=True)


def verify_omission(binary, base, folder, plan, runner, endpoint, browser, calls):
    case = plan["case"]
    case["id"] = "omit-first-record"
    case["match_rule"] = {"kind":"text_capture", "pattern":"^([35])00$"}
    case["samples"] = 3
    text = case["request"]["messages"][0]["content"]
    case["interventions"][0]["replacement"] = text.replace(ROWS[0], "")
    spec, report = folder / "omit.json", folder / "omit-report.json"
    spec.write_text(json.dumps(case))
    runner_args = ["--", sys.executable, runner, endpoint, "--seeds", "2", "7", "11"]
    baseline = subprocess.run([binary, "replay", "--baseline-only", folder / "evidence.json", spec, *runner_args],
                              capture_output=True, text=True, check=True)
    assert json.loads(baseline.stdout)["baseline_summary"]["completed"] == 3
    assert calls[-3:] == [2, 7, 11]
    subprocess.run([binary, "replay", folder / "evidence.json", spec, report, *runner_args], check=True, capture_output=True)
    assert calls[-6:] == [2, 2, 7, 7, 11, 11]
    code, _ = send(base,"/api/replay-reports",json.loads(report.read_text()),expected=None)
    assert code in (200,201,202)
    candidates = get(base,"findings",kind="replay")["rows"]
    cards = [c for c in candidates if "passage_omission" in c["evidence"]["detail"]]
    assert len(cards)==1, ([sorted(c["evidence"]["detail"]) for c in candidates], json.loads(report.read_text())["baseline"])
    card, = cards
    omission = card["evidence"]["detail"]["passage_omission"]
    assert omission["omitted"]["id"] == "city-0"
    assert omission["omitted"]["excerpt"] == ROWS[0] and not omission["omitted"]["truncated"]
    assert text.encode()[slice(*omission["omitted"]["bytes"])].decode() == ROWS[0]
    assert [omission["readout"][arm]["value"] for arm in ("baseline","variant")] == ["3","5"]
    if browser:
        subprocess.run(["node",Path(__file__).with_name("retrieval-order-browser.mjs"),base,card["id"],"omission"],check=True)


def check(binary, browser):
    with TemporaryDirectory() as tmp:
        path = Path(tmp)
        verify_document_change(binary, path, browser)
        db = path / "store.sqlite"
        calls = []
        class LocalInference(BaseHTTPRequestHandler):
            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                calls.append(request.get("seed"))
                text = request["messages"][0]["content"]
                value = "300" if "Lyon" in text and text.index("Lyon") < text.index("Paris") else "500"
                response = {"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":value}}]}
                self.send_response(200)
                self.end_headers()
                self.wfile.write(json.dumps(response).encode())

            def log_message(self, *_):
                pass

        mock = ThreadingHTTPServer(("127.0.0.1", 0), LocalInference)
        thread = Thread(target=mock.serve_forever, daemon=True)
        thread.start()
        endpoint = f"http://127.0.0.1:{mock.server_port}/v1/chat/completions"
        runner = Path(__file__).resolve().parents[1] / "examples/runners/chat_completion.py"
        def command(budget):
            return [binary, "review-retrieval-order", db, "policy-workflow", "synthetic", str(budget),
                    "--", sys.executable, runner, endpoint, "--seeds", "37", "41", "43"]
        flags = ("--capture-content", "--retain-days", "365")
        first, retrieval = conversation(18)
        query = dict(trace="otlp:" + first["traceId"], call=first["spanId"])
        with server(binary, db, *flags) as base:
            send_traces(base, export(first))
            assert send(base, "/api/sidecar/retrieval-order-plan?trace=" + query["trace"] + "&call=" + query["call"], expected=None)[0] == 404
            exclusions = [conversation(19, [ROWS[0], ROWS[0]]), conversation(20, separator=" Source 2: "),
                          conversation(21, question="How many cities are listed?")]
            send_traces(base, export(retrieval, *(s for pair in exclusions for s in pair)))
            plan = get(base, "retrieval-order-plan", **query)
            inventory = get(base, "proposal-experiments", **query)
            assert inventory == {"experiments":[{"kind":"retrieval_order", "case":plan["case"],
                "proposal_limit":6}], "evidence":plan["evidence"]}
            assert not calls
            original = plan["case"]["request"]["messages"][0]["content"]
            edit, = plan["case"]["interventions"]
            assert edit["replacement"] == original.replace("\n".join(ROWS), "\n".join(reversed(ROWS)))
            subprocess.run(command(5), check=True, capture_output=True)
            assert not calls
            workers = [subprocess.Popen(command(6), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) for _ in range(2)]
            for process in workers:
                out, err = process.communicate(timeout=30)
                assert process.returncode == 0, (out, err)
            assert sorted(calls) == [37,37,41,41,43,43]
            card, = get(base, "findings", kind="replay")["rows"]
            detail = card["evidence"]["detail"]["retrieval_order"]
            assert (detail["original"], detail["reversed"], detail["trials"]) == (300,500,3)
            assert [d["excerpt"] for d in detail["documents"]] == ROWS
            for arm, expected in [("original","300"),("reversed","500")]:
                witness = detail["field_matches"][arm]
                assert witness["field"] == "population"
                assert json.loads(original.encode()[slice(*witness["bytes"])]) == expected
            if browser:
                subprocess.run(["node", Path(__file__).with_name("retrieval-order-browser.mjs"),base,card["id"]],check=True)
        with sqlite3.connect(db) as con:
            con.execute("update observations set detail=json_remove(detail,'$.retrieval_order') where kind='replay'")
            con.execute("pragma user_version=51")
        with server(binary, db, *flags) as base:
            assert get(base, "findings", kind="replay")["rows"] == [card]
            subprocess.run(command(12), check=True, capture_output=True)
            assert len(calls) == 6
            verify_text_readout(binary, base, path, db, query["trace"], browser)
            verify_omission(binary, base, path, plan, runner, endpoint, browser, calls)
        with server(binary, path/"redacted.sqlite") as base:
            send_traces(base,export(first,retrieval))
            assert send(base, "/api/sidecar/retrieval-order-plan?trace=" + query["trace"] + "&call=" + query["call"], expected=None)[0] == 404
            assert send(base, "/api/sidecar/proposal-experiments?trace=" + query["trace"] + "&call=" + query["call"], expected=None)[0] == 404

        mock.shutdown()
        thread.join()
        mock.server_close()

if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
