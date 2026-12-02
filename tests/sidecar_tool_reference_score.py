"""Check the recorded tool-reference score against distinct traces sent through OTLP."""
import json
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from check_sidecar import attrs, case_span, export, get, send_traces, server


def call(n, messages=None, user="alice", normalized=None):
    span = case_span("tool-reference-score", "undeclared", n, shift=0)
    fields = {"gen_ai.operation.name": "chat", "gen_ai.request.model": "fixture",
              "a2context.user.id": user, "gen_ai.conversation.id": f"thread-{n}"}
    if messages is not None:
        fields["a2context.request.body"] = json.dumps({"messages": messages})
    if normalized:
        fields["gen_ai.input.messages"] = json.dumps(normalized)
    span["attributes"] = attrs(fields)
    return span


def verify(binary):
    invoke = {"role": "assistant", "tool_calls": [{"id": "read", "type": "function",
              "function": {"name": "lookup", "arguments": "{}"}}]}
    result = {"role": "tool", "tool_call_id": "read", "content": "value"}
    user_msg = {"role": "user", "content": "look it up"}
    valid = [user_msg, invoke, result]
    orphan = [user_msg, result]
    affected = call(2, orphan)
    unresolved = [{"role": "tool", "parts": [{"type": "tool_call_response", "id": "read", "response": "value"}]}]
    spans = [call(1, valid), affected, call(3, normalized=unresolved), call(4), call(5, [user_msg]),
             call(6, [invoke, invoke, result], user="bob")]
    late = call(1)
    late["traceId"] = spans[0]["traceId"]
    late["spanId"] = "7777777777777777"
    second_failure = call(2, orphan)
    second_failure["traceId"] = affected["traceId"]
    second_failure["spanId"] = "8888888888888888"
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "score.sqlite"
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            assert get(base, "tool-reference-score")["pass_pct"] is None
            send_traces(base, export(*spans))
            send_traces(base, export(*spans))
            score = get(base, "tool-reference-score", user="alice")
            assert [score[k] for k in ("clear", "affected", "unresolved", "outside", "unknown_applicability")] == [1, 1, 1, 1, 1], score
            assert score["pass_pct"] == 50 and abs(score["coverage_pct"] - 200 / 3) < 1e-8
            assert abs(score["lower_pct"] - 100 / 3) < 1e-8 and abs(score["upper_pct"] - 200 / 3) < 1e-8
            ref, = score["examples"]
            assert ref["pointer"] == "/messages/1" and ref["trace"] == "otlp:" + affected["traceId"]
            detail = get(base, "trace", id=ref["trace"], call=ref["call"])["tool_reference_issue"]
            assert detail == {"pointer": ref["pointer"], "has_invocation_id": True, "matching_prior_calls": 0}
            assert get(base, "tool-reference-score", user="bob")["affected"] == 1
            card, = get(base, "findings", user="alice", kind="tool_reference")["rows"]
            assert card["evidence"]["detail"]["reference"] == detail
            assert card["evidence"]["call_id"] == ref["call"] and card["evidence"]["trace_id"] == ref["trace"]
            assert "tool history" in card["action"]["title"]
            send_traces(base, export(late, second_failure))
            end = get(base, "tool-reference-score", user="alice")
            assert (end["clear"], end["affected"], end["unresolved"]) == (0, 1, 2), end
        with sqlite3.connect(db) as sql:
            sql.execute("DROP TABLE tool_reference_scores")
            sql.execute("DELETE FROM observations WHERE kind='tool_reference'")
            sql.execute("PRAGMA user_version=35")
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            assert get(base, "tool-reference-score", user="alice") == end
            assert len(get(base, "findings", user="alice", kind="tool_reference")["rows"]) == 1
        with server(binary, Path(tmp) / "redacted.sqlite", "--retain-days", "365") as base:
            send_traces(base, export(*spans))
            score = get(base, "tool-reference-score")
            assert score["pass_pct"] is None and not score["examples"], score
    print("Verified trace counts, missing evidence, scoped witnesses, retries, late spans, redaction and schema 35 recovery.")


def verify_response_items(binary):
    def response(n, items, **state):
        span = call(n)
        span["attributes"].extend(attrs({
            "a2context.request.body": json.dumps({"input": items, **state})
        }))
        return span

    invoke = {"type": "function_call", "id": "fc_1", "call_id": "call_1",
              "name": "lookup", "arguments": "{}"}
    result = {"type": "function_call_output", "call_id": "call_1", "output": "value"}
    after_missing = response(8, [result, invoke])
    missing_id = response(9, [{"type": "function_call_output", "output": "value"}])
    duplicate = response(10, [invoke, invoke, result])
    spans = [
        response(7, [{"role": "user", "content": "Look up the value"}, invoke, result]),
        after_missing, missing_id, duplicate,
        response(11, [result], previous_response_id="resp_1"),
        response(12, [result], conversation={"id": "conv_1"}),
        response(13, [{"type": "item_reference", "id": "fc_1"}, result]),
        response(14, [{"type": "function_call_output", "call_id": "call_1"}]),
        response(15, "Look up the value"),
        response(16, "Continue", previous_response_id="resp_1"),
        response(17, [invoke, {**result, "output": [{"type": "input_text", "text": "value"}]}]),
        response(18, [invoke, {**result, "call_id": "fc_1"}]),
    ]
    expected = {after_missing["traceId"]: ("/input/0", 0),
                missing_id["traceId"]: ("/input/0", None),
                duplicate["traceId"]: ("/input/2", 2),
                spans[-1]["traceId"]: ("/input/1", 0)}
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "responses.sqlite"
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            send_traces(base, export(*spans))
            send_traces(base, export(*spans))
            score = get(base, "tool-reference-score", user="alice")
            assert score["check"] == "request-tool-result-reference-v2"
            assert [score[k] for k in ("clear", "affected", "unresolved", "outside", "unknown_applicability")] == [2, 4, 4, 1, 1], score
            assert abs(score["pass_pct"] - 100 / 3) < 1e-8 and score["coverage_pct"] == 60
            for ref in score["examples"]:
                pointer, matches = expected[ref["trace"].removeprefix("otlp:")]
                assert ref["pointer"] == pointer
                witness = get(base, "trace", id=ref["trace"], call=ref["call"])["tool_reference_issue"]
                assert witness == {"pointer": pointer, "matching_prior_calls": matches,
                                   "has_invocation_id": matches is not None}
            assert len(score["examples"]) == len(expected)
            cards = get(base, "findings", kind="tool_reference")["rows"]
            assert len(cards) == 3, cards
            assert {card["evidence"]["detail"]["reason"] for card in cards} == {
                "missing_id", "missing_invocation", "ambiguous_invocation"}
        with sqlite3.connect(db) as sql:
            sql.execute("ALTER TABLE tool_reference_scores DROP COLUMN pointer")
            sql.execute("UPDATE tool_reference_scores SET status='unknown_applicability', call_id=NULL, message_index=NULL")
            sql.execute("DELETE FROM observations WHERE kind='tool_reference'")
            sql.execute("PRAGMA user_version=97")
        with server(binary, db, "--capture-content", "--retain-days", "365") as base:
            assert get(base, "tool-reference-score", user="alice") == score
            assert len(get(base, "findings", kind="tool_reference")["rows"]) == 3
    print("Verified same-request function results, stateful uncertainty, and Responses score backfill.")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    verify(binary)
    verify_response_items(binary)
