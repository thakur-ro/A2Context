"""Check scoped application results through the normal OTLP and recommendation APIs."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send_traces, server

SCOPE = {"facility": "Café Nord", "batch": "2026-W07"}
CHECK = "intake.check"


def capture(number, *, expected="false", actual="true", reply_scope=SCOPE, check_scope=SCOPE,
            finish="stop", revision="intake-3", edit=None, duplicate=False, workflow="intake", clipped=False):
    target = json.dumps(SCOPE, ensure_ascii=False)
    result = json.dumps({"scope":check_scope}, ensure_ascii=False)[:-1] + ',"value":' + expected + "}"
    content = f"Référence\n{target}\n{result}"
    answer = json.dumps({"scope":reply_scope}, ensure_ascii=False)[:-1]
    answer += ',"can/accept":' + actual + (',"can/accept":false' if duplicate else "") + "}"
    output = '{"answer":' + answer + ',"explanation":"Inspect the recorded result."}'
    body = {"messages":[{"role":"user","content":content}]}
    item = span(number, body, output)
    values = {row["key"]:row["value"] for row in item["attributes"]}
    wire = values["a2context.request.body"]["stringValue"]
    messages = json.loads(values["gen_ai.output.messages"]["stringValue"])
    messages[0]["finish_reason"] = finish
    values["gen_ai.output.messages"]["stringValue"] = json.dumps(messages)

    target_at, result_at = len("Référence\n".encode()), len(f"Référence\n{target}\n".encode())
    fragment = lambda text, start: {"pointer":"/messages/0/content",
        "text_range":{"start_byte":start,"end_byte":start+len(text.encode())}}
    receipt = {"version":1,"check_id":CHECK,"check_version":revision,
        "request_sha256":sha256(wire.encode()).hexdigest(),"target":fragment(target,target_at),
        "result":fragment(result,result_at),"reply_scope":"/answer/scope","reply_value":"/answer/can~1accept"}
    if edit:
        edit(values, receipt)
    item["attributes"] += attrs({"a2context.answer.check":json.dumps(receipt)})
    if clipped:
        item["attributes"] += attrs({"a2context.runtime.prompt":json.dumps({"version":1,
            "request_sha256":receipt["request_sha256"],"rendered_tokens":180,"processed_tokens":120})})
    batch = export(item)
    batch["resourceSpans"][0]["resource"]["attributes"] = attrs({"service.name":workflow})
    return batch, content, result, output


def cards(base):
    return get(base, "findings", kind="answer_check")["rows"]


def truncate(_values, receipt):
    receipt["result"]["text_range"]["end_byte"] -= 1


def duplicate_input(values, receipt):
    wire = values["a2context.request.body"]["stringValue"]
    # Same resolved message through an ordinary last-member JSON parser.
    wire = wire.replace('"messages":', '"messages":[],"messages":', 1)
    values["a2context.request.body"]["stringValue"] = wire
    receipt["request_sha256"] = sha256(wire.encode()).hexdigest()


def verify(binary, browser=False):
    with TemporaryDirectory() as directory:
        db = Path(directory) / "answer-check.sqlite"
        options = ("--capture-content","--retain-days","365")
        with server(binary, db, *options) as base:
            batch, content, result, output = capture(801)
            send_traces(base, batch)
            send_traces(base, batch)
            [card] = cards(base)
            assert card["occurrences"] == 1
            d = card["evidence"]["detail"]
            assert d["reason"] == "value_mismatch"
            assert d["check_id"] == CHECK and d["check_version"] == "intake-3"
            assert d["target"]["scope"] == SCOPE and d["result"]["value"] == "false"
            assert d["reply"]["value"] == "true" and d["reply"]["text"] == output
            assert d["reply"]["value_pointer"] == "/answer/can~1accept"
            for where, expected_text in (("target",json.dumps(SCOPE,ensure_ascii=False)),("result",result)):
                loc = d[where]["fragment"]
                assert loc["pointer"] == "/messages/0/content"
                bounds = loc["text_range"]
                assert content.encode()[bounds["start_byte"]:bounds["end_byte"]].decode() == expected_text
            send_traces(base, capture(802)[0])
            [card] = cards(base)
            assert card["occurrences"] == card["threads"] == 2
            if browser:
                script = Path(__file__).with_name("answer-check-browser.mjs")
                subprocess.run(["node", script, base], check=True)
            quiet = [
                {"actual":"false"}, {"actual":"null","expected":"null"},
                {"expected":"9007199254740993","actual":"9007199254740993.00"},
                {"check_scope":dict(SCOPE, batch="2026-W06")},
                {"finish":"length"}, {"clipped":True}, {"edit":truncate},
                {"edit":lambda _, r: r.update(request_sha256="0"*64)},
                {"edit":lambda _, r: r.update(reply_value="/answer/other")},
                {"edit":duplicate_input}, {"duplicate":True},
            ]
            for n, kwargs in enumerate(quiet, 803):
                send_traces(base, capture(n, **kwargs)[0])
            assert cards(base) == [card]
            send_traces(base, capture(821,reply_scope=dict(SCOPE,batch="2026-W06"))[0])
            send_traces(base, capture(822,expected="9007199254740993",actual="9007199254740992",revision="intake-4")[0])
            send_traces(base, capture(823,workflow="other-intake")[0])
            captured = cards(base)
            assert sorted(c["occurrences"] for c in captured) == [1,1,1,2]
            assert sum(c["evidence"]["detail"]["reason"]=="scope_mismatch" for c in captured) == 1
            precise = next(c for c in captured if c["evidence"]["detail"]["check_version"]=="intake-4")
            assert precise["evidence"]["detail"]["result"]["value"] == "9007199254740993"
        with server(binary,db,*options) as base:
            assert cards(base)==captured
        with server(binary,Path(directory)/"redacted.sqlite","--retain-days","365") as base:
            send_traces(base,batch)
            assert not cards(base)


if __name__=="__main__":
    verify(Path(sys.argv[1]).resolve(),"--browser" in sys.argv)
