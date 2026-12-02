"""Verify a selected tool argument against an operator-authorized reference."""

import json
import re

from .tool_sequence import sequences


PROMPT = (
    "Select one tool argument that identifies the entity named in the user's question and whose result "
    "appears in the recorded reply. Select a candidate only if the supplied reference lookup can resolve "
    "that entity. Copy the shortest exact user phrase identifying the entity. A year, filter, quantity, "
    "or default is not the entity. Choose quiet when the evidence does not support this check."
)


def parsed(value):
    if isinstance(value, str):
        try:
            return json.loads(value)
        except ValueError:
            pass
    return value


def scalars(value, depth=0):
    if depth >= 8:
        return
    if isinstance(value, (list, dict)):
        for child in (value.values() if isinstance(value, dict) else value):
            yield from scalars(child, depth + 1)
    elif type(value) in (str, int):
        yield value


def literal(value, text):
    token = re.escape(str(value))
    if type(value) is int:
        grouped = re.escape(f"{value:,}")
        return re.search(rf"(?<![\w.,])(?:{token}|{grouped})(?!\w|[.,]\d)", text)
    return re.search(rf"(?<!\w){token}(?!\w)", text, re.IGNORECASE)


def user_text(call):
    items = [item for item in call["context"] if item.get("role") == "user"
             and item["kind"] in {"text", "input_text"} and item["availability"] == "included"
             and item.get("text") and item.get("evidence", {}).get("message_index") is not None]
    return items[-1] if items and len(items[-1]["text"]) <= 600 else None


def candidates(run, lookup, sources):
    if not run["calls"]:
        return None, {}, None
    final = run["calls"][-1]
    outputs = final["decisions"]
    task = user_text(final)
    if (task is None or len(outputs) != 1 or outputs[0]["kind"] != "model_output"
            or not isinstance(reply := outputs[0].get("outcome"), str) or len(reply) > 4000):
        return None, {}, None
    selected = {}
    for sender, proposal, execution, receipt, delivery in sequences(run["calls"]):
        if not execution or not receipt or delivery != "exact" or receipt[0]["id"] != final["id"]:
            continue
        original_task = user_text(sender)
        definition = sources.get(sender["id"])
        arguments = parsed(proposal.get("outcome"))
        if (original_task is None or original_task["text"] != task["text"] or not definition
                or definition["task"] != task["text"]
                or lookup == proposal["label"] or not isinstance(arguments, dict)):
            continue
        returned = json.dumps(receipt[1].get("outcome"), ensure_ascii=False)
        if len(returned) > 24_000:
            continue
        submitted = {str(value).casefold() for value in scalars(arguments)}
        witness = next((match for value in scalars(parsed(receipt[1].get("outcome")))
                        if (type(value) is int or len(value) >= 6)
                        and str(value).casefold() not in submitted
                        and (match := literal(value, reply))), None)
        if witness is None:
            continue
        prior = [item["text"] for item in sender["context"] if item.get("role") in {"user", "system", "developer", "tool"}
                 and item["availability"] == "included" and item.get("text")]
        for key, value in arguments.items():
            if (type(value) not in (str, int) or not 1 <= len(str(value)) <= 100
                    or any(literal(value, text) for text in prior)):
                continue
            selected[f"C{len(selected)+1}"] = {
                "tool": proposal["label"], "argument": "/" + key.replace("~", "~0").replace("/", "~1"),
                "value": value, "quote": witness.group(),
                "reply_bytes": [len(reply[:witness.start()].encode()), len(reply[:witness.end()].encode())],
                "proposal": proposal["evidence"], "execution": execution[1]["evidence"],
                "received": receipt[1]["evidence"], "reply": outputs[0]["evidence"],
            }
            if len(selected) == 8:
                break
        if selected:
            return original_task, selected, definition
    return None, {}, None


def verify_reference(request, reference, version):
    if (not isinstance(reference, dict)
            or json.dumps(reference.get("request"), sort_keys=True) != json.dumps(request, sort_keys=True)
            or reference.get("version") != version or reference.get("status") != "matched"):
        return None
    expected, observed = reference.get("identifier"), reference.get("canonical_observed")
    original, source = request["observed"], reference.get("source")
    if (type(expected) is not type(original) or type(observed) is not type(original)
            or not 1 <= len(str(expected).strip()) <= 100 or not 1 <= len(str(observed).strip()) <= 100
            or (type(original) is int and observed != original)
            or not isinstance(source, str) or not 1 <= len(source.strip()) <= 300 or expected == observed):
        return None
    return {"expected": expected, "source": source, "version": version}


def inspect(run, trace, config, sources, call, schema, lookup):
    task, choices, definition = candidates(run, config["lookup_tool"], {r["call"]: r for r in sources})
    if not choices:
        return None
    pick = call(PROMPT, {"question": task["text"], "lookup_description": definition["description"],
                         "candidates": {key: {k: row[k] for k in ("tool", "argument", "value", "quote")}
                                        for key, row in choices.items()}},
                schema({"target": {"type": "string", "enum": ["quiet", *choices]},
                        "entity": {"type": "string"}}), 90)
    candidate = choices.get(pick.get("target"))
    entity = pick.get("entity")
    if (not candidate or not isinstance(entity, str) or not 1 <= len(entity.strip()) <= 120
            or task["text"].count(entity) != 1):
        return None
    request = {"workflow": config["workflow"], "trace": trace, "proposal": candidate["proposal"]["span_id"],
               "tool": candidate["tool"], "argument": candidate["argument"], "observed": candidate["value"],
               "entity": entity, "lookup": config["lookup_tool"], "version": config["version"]}
    reference = verify_reference(request, lookup(request), config["version"])
    if not reference:
        return None
    start = len(task["text"][:task["text"].index(entity)].encode())
    return {"id": "R1", "kind": "entity reference", "trace": trace, "call": candidate["reply"]["span_id"],
            "entity": entity, "task": definition["evidence"], "task_pointer": definition["task_pointer"],
            "lookup_pointer": definition["tool_pointer"], "entity_bytes": [start, start + len(entity.encode())],
            **candidate, "reference": reference}
