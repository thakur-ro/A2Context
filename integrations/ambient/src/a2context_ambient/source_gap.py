"""Check whether an approved record could fill a gap in a captured reply."""

import json
from math import isfinite
import re


PROMPT = (
    "Select one supplied record and scalar field that addresses a specific missing or incorrect "
    "fact in the delivered reply. The original task must ask for that fact. Check the entity, "
    "edition, time and scope. An archive cannot answer a live status question. If the reply "
    "already supplies the fact or the record only addresses a related question, abstain. "
    "Use none for both labels when abstaining."
)

VERIFY = (
    "Pick the one field whose value could directly answer an explicit part of the original task for "
    "this entity. Match the requested quantity, direction, time and edition. Pick none if the values "
    "only answer a related question. Then classify whether the delivered reply leaves that specific "
    "fact missing or incorrect, already supplies it, or is unclear. For a missing or incorrect fact, "
    "select a numbered excerpt that shows the problem."
)


def named(text, identity):
    return re.search(r"(?<!\w)" + re.escape(identity) + r"(?!\w)", text, re.I)


def text_values(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from text_values(item)
    elif isinstance(value, list):
        for item in value:
            yield from text_values(item)


def context(snapshot):
    boundary = snapshot.get("workflow_boundary") or {}
    task, reply = boundary.get("task"), boundary.get("response")
    requests = snapshot.get("request_receipts")
    if not (task and reply and requests and len(task["text"]) <= 1200 and len(reply["text"]) <= 2400):
        return None
    texts = []
    try:
        for row in requests:
            raw = row["request"]["body"]
            body = json.loads(raw)
            if not isinstance(body, dict):
                return None
            texts.extend(text_values(body))
            texts.append(raw)
    except (ValueError, RecursionError):
        return None
    if not any(task["text"] in text for text in texts):
        return None
    return task, reply, requests, texts


def select(request, response, reply, texts, model):
    if (not isinstance(response, dict) or response.get("request") != request
            or response.get("version") != request["version"]):
        return None
    rows = response.get("records")
    if not isinstance(rows, list) or len(rows) > request["limit"]:
        return None
    sources = {}
    for row in rows:
        if not isinstance(row, dict):
            return None
        identity, name, source = (row.get(key) for key in ("id", "name", "text"))
        if not all(isinstance(value, str) and value.strip() for value in (identity, name, source)):
            return None
        if len(identity) > 160 or len(name) > 100 or len(source) > 1200:
            return None
        if not named(request["task"], name) or any(source in text for text in texts):
            continue
        excerpts = reply_excerpts(reply, name)
        if not excerpts:
            continue
        try:
            fields = json.loads(source)
        except (ValueError, RecursionError):
            return None
        if not isinstance(fields, dict):
            return None
        fields = {k: v for k, v in fields.items() if 0 < len(k) <= 80 and (
            type(v) in (bool, int) or isinstance(v, float) and isfinite(v)
            or isinstance(v, str) and 0 < len(v) <= 160
        )}
        if fields:
            sources[str(len(sources) + 1)] = (row, fields, excerpts)
    if not sources:
        return None

    field_names = sorted({key for _, fields, _ in sources.values() for key in fields} - {"none"})
    result = model(PROMPT, {
        "original_task": request["task"], "delivered_reply": reply,
        "approved_records": {label: {"name": row["name"], "fields": fields}
                             for label, (row, fields, _) in sources.items()},
    }, {
        "type": "object",
        "properties": {
            "record": {"type": "string", "enum": ["none", *sources]},
            "field": {"type": "string", "enum": ["none", *field_names]},
        },
        "required": ["record", "field"],
        "additionalProperties": False,
    }, 80)
    label, field = result.get("record"), result.get("field")
    if not isinstance(label, str) or label not in sources or not isinstance(field, str):
        return None
    record, fields, excerpts = sources[label]
    if field == "none" or field not in fields:
        return None
    value = fields[field]
    pair = re.compile(re.escape(json.dumps(field, ensure_ascii=False)) + r"\s*:\s*" +
                      re.escape(json.dumps(value, ensure_ascii=False)) + r"(?=\s*[,}])")
    if any(pair.search(text) and named(text, record["name"]) for text in texts):
        return None
    quote = verify(request["task"], reply, record, field, excerpts, model)
    return (record, field, value, quote) if quote else None


def reply_excerpts(reply, name):
    """Offer exact excerpts that name the record, including sentences in longer lines."""
    excerpts = {}
    seen = set()
    for line in reply.split("\n"):
        fragments = re.split(r"(?<=[.!?]) +(?=[A-Z])", line)
        for fragment in (line, *fragments):
            text = fragment.strip()
            if not 6 <= len(text) <= 260 or text in seen or not named(text, name):
                continue
            seen.add(text)
            excerpts[str(len(excerpts) + 1)] = text
            if len(excerpts) == 8:
                return excerpts
    return excerpts


def verify(task, reply, record, field, excerpts, model):
    source = json.loads(record["text"])
    result = model(VERIFY, {
        "original_task": task, "delivered_reply": reply,
        "record_name": record["name"], "record_fields": source, "reply_excerpts": excerpts,
    }, {
        "type": "object",
        "properties": {
            "field": {"type": "string", "enum": ["none", *(key for key in source if key != "none")]},
            "reply_status": {"type": "string", "enum": ["answered", "unclear", "missing_or_incorrect"]},
            "excerpt": {"type": "string", "enum": ["none", *excerpts]},
        },
        "required": ["field", "reply_status", "excerpt"],
        "additionalProperties": False,
    }, 110)
    excerpt = result.get("excerpt")
    if (result.get("field") == field and result.get("reply_status") == "missing_or_incorrect"
            and isinstance(excerpt, str)):
        return excerpts.get(excerpt)
    return None
