"""Verify request-bound prompt processing receipts through the OTLP receiver."""

from hashlib import sha256
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import ROOT, attrs, case_span, export, get, send, send_traces, server


FIELD = "a2context.runtime.prompt"
BODY = ' {"model":"fixture","messages":[{"role":"user","content":"Compare café records."}]}'


def span(number, *, processed=2050, include_request=True, receipt=True, length_stop=False, **overrides):
    item = case_span("prompt-processing", "undeclared", number)
    item.pop("parentSpanId")
    fields = {
        "gen_ai.operation.name": "chat",
        "gen_ai.request.model": "fixture",
        "gen_ai.conversation.id": f"thread-{number}",
    }
    if include_request:
        fields["a2context.request.body"] = BODY
    if receipt:
        fields[FIELD] = json.dumps({
            "version": 1, "request_sha256": sha256(BODY.encode()).hexdigest(),
            "rendered_tokens": 6142, "processed_tokens": processed, **overrides,
        })
    item["attributes"] = attrs(fields)
    if length_stop:
        item["attributes"].append({"key": "gen_ai.response.finish_reasons", "value": {
            "arrayValue": {"values": [{"stringValue": "length"}]},
        }})
    return item


def recorded(base, item):
    response = get(base, "trace", id="otlp:" + item["traceId"])
    call, = [c for c in response["trace"]["calls"] if c["id"] == item["spanId"]]
    return call.get("prompt_processing")


def verify(binary, browser):
    affected = span(0, length_stop=True)
    full, missing = span(1, processed=6142, length_stop=True), span(2, receipt=False)
    wrong_bytes = sha256(BODY.strip().encode()).hexdigest()
    invalid = [
        span(3, request_sha256=wrong_bytes),
        span(4, processed=6143),
        span(5, version=2),
        span(6, include_request=False),
    ]
    late = span(7, processed=0)
    early = span(7, receipt=False)
    batch = export(affected, full, missing, *invalid, early)
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "runtime.sqlite"
        flags = ("--capture-content", "--retain-days", "365")
        with server(binary, db, *flags) as base:
            send_traces(base, batch)
            send_traces(base, batch)
            row, = get(base, "findings", kind="prompt_truncation")["rows"]
            assert row["occurrences"] == row["traces"] == 1
            assert row["paired_limits"] == 1
            finish, = row["evidence"]["detail"]["finish_evidence"]
            assert finish == {"span_id": affected["spanId"], "field": "gen_ai.response.finish_reasons",
                              "message_index": 0, "part_index": None}
            output, = get(base, "findings", kind="output_limit")["rows"]
            assert output["occurrences"] == 1 and output["evidence"]["call_id"] == full["spanId"]
            exact = recorded(base, affected)
            assert exact["rendered_tokens"] == 6142 and exact["processed_tokens"] == 2050
            assert exact["request"]["span_id"] == exact["receipt"]["span_id"] == affected["spanId"]
            assert exact["request"]["field"] == "a2context.request.body" and exact["receipt"]["field"] == FIELD
            assert row["evidence"]["detail"]["prompt_processing"] == exact
            assert recorded(base, full)["processed_tokens"] == 6142
            assert all(recorded(base, item) is None for item in [missing, *invalid, early])
            if browser:
                subprocess.run(["node", ROOT / "tests/prompt-processing-browser.mjs", base], check=True)
            send(base, "/v1/traces", export(late), expected=400)
            late["spanId"] = "8888888888888888"
            send_traces(base, export(late))
            assert recorded(base, late)["processed_tokens"] == 0
            row, = get(base, "findings", kind="prompt_truncation")["rows"]
            assert row["occurrences"] == row["traces"] == 2
            assert row["paired_limits"] == 1 and row["evidence"]["call_id"] == affected["spanId"]
        with sqlite3.connect(db) as conn:
            conn.execute("PRAGMA user_version=96")
            conn.execute("UPDATE observations SET detail=json_remove(detail,'$.finish_evidence') WHERE kind='prompt_truncation'")
        with server(binary, db, *flags) as base:
            row, = get(base, "findings", kind="prompt_truncation")["rows"]
            assert row["traces"] == 2 and recorded(base, late)["processed_tokens"] == 0
            assert row["paired_limits"] == 1 and row["evidence"]["detail"]["finish_evidence"] == [finish]
        with server(binary, Path(tmp) / "redacted.sqlite", "--retain-days", "365") as base:
            send_traces(base, batch)
            assert recorded(base, affected) is None
            assert get(base, "findings", kind="prompt_truncation")["rows"] == []
            row, = get(base, "findings", kind="output_limit")["rows"]
            assert row["occurrences"] == 2
    print("Verified prompt processing receipts, exact request binding, recurrence, late capture, and redaction.")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv[2:])
