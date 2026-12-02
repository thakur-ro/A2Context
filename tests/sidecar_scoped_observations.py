"""Check exact observation scope, decimal comparison, and grouped recommendation evidence."""
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send_traces, server


SCOPE = {"location": "Café Sud", "week": "2026-W07", "unit": "kg"}


def trace(number, *, source="1255", reply="null", scope=SCOPE, unit="t", reply_unit=None,
          scale=3, places=2, duplicate=False, omit_source=False, finish="stop", schema="inventory"):
    target = "Request " + json.dumps({"scope": SCOPE, "display": {
        "unit": unit, "scale_power": scale, "decimal_places": places}}, ensure_ascii=False)
    record = "Observation " + json.dumps({"scope": SCOPE}, ensure_ascii=False)[:-1] + ',"value":' + source + "}"
    reply_text = json.dumps({"scope": scope | {"unit": reply_unit or unit}}, ensure_ascii=False)[:-1] + ',"value":' + reply + "}"
    content = target if omit_source else record + "\n" + target
    if duplicate:
        content = record + "\n" + content
    request = {
        "messages": [{"role": "user", "content": content}],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": schema, "strict": True, "schema": {"type": "object"},
        }},
    }
    call = span(number, request, reply_text)
    output = next(a for a in call["attributes"] if a["key"] == "gen_ai.output.messages")
    messages = json.loads(output["value"]["stringValue"])
    messages[0]["finish_reason"] = finish
    output["value"]["stringValue"] = json.dumps(messages)
    start = int(call["startTimeUnixNano"])
    inherited = {a["key"]: a["value"]["stringValue"] for a in call["attributes"]
                 if a["key"] in ("gen_ai.conversation.id", "a2context.user.id")}
    retrieval = dict(traceId=call["traceId"], spanId="3333333333333333", name="Read inventory",
                     startTimeUnixNano=str(start - 1000), endTimeUnixNano=str(start - 500),
                     attributes=attrs({**inherited, "openinference.span.kind": "RETRIEVER",
                                       "input.value": target,
                                       "retrieval.documents.0.document.id": "inventory-id",
                                       "retrieval.documents.0.document.content": record}))
    return export(retrieval, call), content, target, record, reply_text


def cards(base):
    return get(base, "findings", kind="scoped_observation")["rows"]


def test(binary):
    with TemporaryDirectory() as directory:
        database = Path(directory) / "observation.sqlite"
        options = ("--capture-content", "--retain-days", "365")
        with server(binary, database, *options) as base:
            first, text, target, source, reply = trace(701)
            send_traces(base, first)
            send_traces(base, first)
            [card] = cards(base)
            assert card["occurrences"] == 1
            detail = card["evidence"]["detail"]
            assert detail["reason"] == "false_unavailable"
            assert detail["expected"]["value"] == "1.26" and detail["source"]["value"] == "1255"
            assert detail["reply"]["value"] is None and detail["reply"]["text"] == reply
            assert detail["reply"]["evidence"]["field"] == "gen_ai.output.messages"
            for member, expected in (("target", target), ("source", source)):
                location = detail[member]["location"]["location"]
                assert location["pointer"] == "/messages/0/content"
                assert text.encode()[slice(*location["bytes"])].decode() == expected
            group = card["id"]
            send_traces(base, trace(702)[0])
            [card] = cards(base)
            assert card["id"] == group and card["threads"] == 2 and card["occurrences"] == 2

            inactive = [
                {"source": "null"}, {"source": "0", "reply": "0"},
                {"reply": "126e-2"}, {"source": "-1255", "reply": "-1.26"},
                {"reply": "1255", "scale": 0, "places": None},
                {"source": "9007199254740993", "reply": "9007199254740993", "scale": 0, "places": None},
                {"source": "1e-60", "reply": "0"}, {"omit_source": True},
                {"duplicate": True}, {"finish": "length"},
            ]
            for n, kwargs in enumerate(inactive, 703):
                send_traces(base, trace(n, **kwargs)[0])
            assert cards(base) == [card]
            send_traces(base, trace(730, source="9007199254740993", reply="9007199254740992",
                                    scale=0, places=None)[0])
            send_traces(base, trace(731, source="null", reply="0")[0])
            send_traces(base, trace(732, reply="1.26", scope=SCOPE | {"week": "2026-W08"})[0])
            send_traces(base, trace(735, reply_unit="kg")[0])
            assert {c["evidence"]["detail"]["reason"] for c in cards(base)} == {
                "false_unavailable", "false_available", "scope_mismatch", "unit_mismatch", "value_mismatch",
            }

            other = deepcopy(trace(733)[0])
            other["resourceSpans"][0]["resource"]["attributes"] = attrs({"service.name": "other-workflow"})
            send_traces(base, other)
            send_traces(base, trace(734, schema="forecast")[0])
            unavailable = [c for c in cards(base) if c["evidence"]["detail"]["reason"] == "false_unavailable"]
            assert sorted(c["occurrences"] for c in unavailable) == [1, 1, 2]
            assert {c["evidence"]["workflow"] for c in unavailable} == {"policy-workflow", "other-workflow"}
            before = cards(base)

        with sqlite3.connect(database) as stored:
            stored.execute("DELETE FROM observations WHERE kind='scoped_observation'")
            stored.execute("PRAGMA user_version=106")
        with server(binary, database, *options) as base:
            assert cards(base) == before
        with server(binary, database, *options) as base:
            assert cards(base) == before
        with server(binary, Path(directory) / "redacted.sqlite", "--retain-days", "365") as base:
            send_traces(base, first)
            assert not cards(base)


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve())
