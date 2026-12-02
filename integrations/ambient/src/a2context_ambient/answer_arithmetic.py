"""Check explicit percentages in a delivered reply against the received operands."""

import csv
from fractions import Fraction
from io import StringIO
import re

from .work_queue import issue_key


PERCENTAGE = re.compile(
    r"\\frac\{(?P<numerator>[0-9]{1,12})\}\{(?P<denominator>[0-9]{1,12})\}"
    r"\s*\\times\s*100\s*(?:\\approx|=)\s*(?P<reported>[0-9]{1,3}(?:\.[0-9]{1,6})?)\\%"
)
PLAIN_PERCENTAGE = re.compile(
    r"(?<![\w.,/+-])(?P<numerator>[0-9]{1,12})\s*/\s*(?P<denominator>[0-9]{1,12})"
    r"\s*[×*]\s*100\s*[≈=]\s*(?P<reported>[0-9]{1,3}(?:\.[0-9]{1,6})?)%"
)
CONTEXT_EXCLUDES = re.compile(r"(?i)\b(incorrect|wrong|mistake|example|correction)\b")


def operands_in_table(payload, numerator, denominator):
    if not isinstance(payload, str) or len(payload) > 2048 or "__REDACTED__" in payload:
        return False
    try:
        header, *rows = csv.reader(StringIO(payload), strict=True)
    except (csv.Error, ValueError):
        return False
    if (len(header) < 2 or len(set(header)) != len(header) or not all(header)
            or not rows or any(len(row) != len(header) for row in rows)):
        return False
    return sum(row.count(numerator) == row.count(denominator) == 1 for row in rows) == 1


def check(trace, run, snapshot):
    boundary = snapshot.get("workflow_boundary") or {}
    response = boundary.get("response")
    if not response or boundary.get("error") or not run["calls"]:
        return None
    text = response["text"].rstrip()
    final = run["calls"][-1]
    output = [d["outcome"] for d in final["decisions"] if d["kind"] == "model_output"]
    if (len(final["decisions"]) != 1 or len(output) != 1 or not isinstance(output[0], str)
            or (final.get("completed_choice") or {}).get("reason") != "stop"
            or final.get("inference_error") or not (answer := output[0].strip())
            or len(answer) > 8192 or not text.endswith(answer)
            or "```" in answer or CONTEXT_EXCLUDES.search(answer)):
        return None
    processing = final.get("prompt_processing") or {}
    if processing and processing["processed_tokens"] < processing["rendered_tokens"]:
        return None
    receipts = [receipt for receipt in snapshot.get("native_tool_results", ()) if receipt["call"] == final["id"]]
    calls = {call["id"]: call for call in run["calls"]}
    matches = [*PERCENTAGE.finditer(answer), *PLAIN_PERCENTAGE.finditer(answer)]
    for match in sorted(matches, key=lambda found: found.start()):
        numerator, denominator, reported = match.group("numerator", "denominator", "reported")
        if not 0 <= int(numerator) < int(denominator):
            continue
        places = len(reported.partition(".")[2])
        calculated = Fraction(int(numerator) * 100, int(denominator))
        if abs(calculated - Fraction(reported)) <= Fraction(1, 10 ** places):
            continue
        sources = []
        for receipt in receipts:
            execution = calls.get(receipt["execution"])
            if not execution or execution.get("tool_error"):
                continue
            for result in execution["tool_results"]:
                if (result["tool_call_id"] == receipt["invocation"] and result["evidence"] == receipt["execution_evidence"]
                        and operands_in_table(result.get("outcome"), numerator, denominator)):
                    sources.append((receipt, result["outcome"]))
        if len(sources) != 1:
            continue
        receipt, payload = sources[0]
        decoded = len(text[:-len(answer)].encode())
        begin = decoded + len(answer[:match.start()].encode())
        excerpt = match.group()
        return {
            "status": "investigate",
            "issue_key": issue_key("explicit_percentage", receipt["tool"]),
            "title": "The reported percentage disagrees with its calculation",
            "body": "Check where the reply computed the percentage from the recorded counts. Use the cited operands to reproduce the calculation.",
            "observations": [f"The reply gave {reported}%. Its displayed calculation, {numerator} ÷ {denominator} × 100, gives {float(calculated):.{places}f}%."],
            "questions": [],
            "evidence": [{"id": "D1", "kind": "captured diagnosis", "trace": trace, "excerpts": [
                {"role": "application_response", "label": "Calculation in the delivered reply", "excerpt": excerpt,
                 "location": response["evidence"], "excerpt_bytes": [begin, begin + len(excerpt.encode())]},
                {"role": "received_tool_result", "label": "Tool result in the final request", "excerpt": payload,
                 "location": receipt["request_evidence"], "request_location": receipt["received"]},
            ]}],
        }
    return None
