"""Locate a recorded reply immediately after a verified tool handoff."""

from datetime import datetime
from decimal import Decimal
import json
import math
import re


TOOL_MESSAGE_PARTS = {"tool_call", "tool_call_response"}


def context_role(item):
    kind = item["kind"]
    return kind if kind in TOOL_MESSAGE_PARTS or kind == "input_document" else item.get("role") or kind


def timestamp(value):
    try:
        if not isinstance(value, str):
            return None
        # OTLP can carry nine fractional digits. Keep the remainder for ordering
        # on Python versions that only parse microseconds.
        match = re.fullmatch(r"(.*:\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})", value)
        if not match:
            return None
        base, fraction, offset = match.groups()
        fraction = (fraction or "").ljust(9, "0")
        stamp = datetime.fromisoformat(
            base + "." + fraction[:6] + offset.replace("Z", "+00:00")
        )
        return stamp, fraction[6:]
    except ValueError:
        return None


def function_catalog(context):
    catalog = {}
    for item in context:
        if item["kind"] != "tool_definition" or not item.get("text"):
            continue
        try:
            definition = json.loads(item["text"])
        except ValueError:
            continue
        if not isinstance(definition, dict):
            continue
        function = definition.get("function", definition)
        if not isinstance(function, dict) or not isinstance(function.get("name"), str):
            continue
        if not function["name"].strip():
            continue
        name = function["name"]
        catalog[name] = (function, item)
    return catalog


def delivery_kind(returned, received):
    def identical(left, right):
        return json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)

    def unique_object(pairs):
        result = dict(pairs)
        if len(result) != len(pairs):
            raise ValueError("Duplicate JSON key")
        return result

    def number(value):
        decoded = float(value)
        if not math.isfinite(decoded) or Decimal(str(decoded)) != Decimal(value):
            raise ValueError("JSON number cannot be compared without loss")
        return decoded

    def decoded(value):
        if not isinstance(value, str):
            return value
        if len(value) > 512 * 1024:
            raise ValueError("JSON payload too large for comparison")
        return json.loads(value, object_pairs_hook=unique_object, parse_float=number, parse_constant=number)

    if identical(returned, received):
        return "exact"
    try:
        original, delivered = decoded(returned), decoded(received)
    except (ValueError, RecursionError):
        return None
    if isinstance(original, (dict, list)) and identical(original, delivered):
        return "equivalent_json"
    if (
        isinstance(original, dict)
        and isinstance(delivered, dict)
        and delivered
        and all(
            key in original and identical(original[key], value)
            for key, value in delivered.items()
        )
    ):
        return "matching_fields"
    return None


def after_tool(run):
    calls = run["calls"]
    if not calls:
        return None
    # Match the last captured call, including when a later retry came in a late batch.
    order = [(timestamp(call.get("started_at")), call) for call in calls]
    if any(stamp is None for stamp, _ in order):
        return None
    order.sort(key=lambda row: row[0])
    start, final = order[-1]
    finished = timestamp(final.get("ended_at"))
    if (
        len(order) < 2
        or start <= order[-2][0]
        or finished is None
        or finished < start
        or not final.get("span_id")
    ):
        return None
    decisions = final["decisions"]
    if len(decisions) != 1 or decisions[0]["kind"] != "model_output":
        return None
    reply = decisions[0]
    if not isinstance(reply.get("outcome"), str) or not reply["outcome"].strip():
        return None

    context = final["context"]
    users = [item for item in context if context_role(item) == "user"]
    if not users:
        return None
    user = users[-1]
    user_index = user["evidence"].get("message_index")
    if user_index is None or not user.get("text"):
        return None
    results = final["tool_results"]
    if not results:
        return None
    received = results[-1]
    anchor = received["evidence"]
    if (
        anchor.get("message_index") is None
        or anchor["message_index"] <= user_index
        or anchor["span_id"] != final["span_id"]
        or not received.get("tool_call_id")
        or received.get("outcome") is None
        or received["outcome"] == "__REDACTED__"
    ):
        return None

    # Invocation identifiers can recur. Require a unique executed result and an
    # matching captured input in the same conversation.
    invocation = received["tool_call_id"]
    if sum(item["tool_call_id"] == invocation for item in results) != 1:
        return None
    executed = [
        (call, decision, result)
        for call in calls
        if call is not final
        for decision in call["decisions"]
        if decision["kind"] == "tool_execution"
        for result in call["tool_results"]
        if result["tool_call_id"] == invocation
    ]
    if len(executed) != 1:
        return None
    execution, operation, returned = executed[0]
    end = timestamp(execution.get("ended_at"))
    conversations = run.get("span_conversations", {})
    if conversations and (
        not conversations.get(final["span_id"])
        or conversations.get(final["span_id"])
        != conversations.get(execution["span_id"])
    ):
        return None
    delivery = delivery_kind(returned["outcome"], received["outcome"])
    if (
        end is None
        or end > start
        or delivery is None
        or returned["evidence"] != operation["evidence"]
    ):
        return None
    proposals = [
        (call, decision)
        for call in calls
        if call is not final
        for decision in call["decisions"]
        if decision["kind"] == "tool_call"
        and decision.get("tool_call_id") == invocation
    ]
    if len(proposals) != 1:
        return None
    proposer, proposal = proposals[0]
    proposed_at = timestamp(proposer.get("ended_at"))
    executing_at = timestamp(execution.get("started_at"))
    if (
        proposed_at is None
        or executing_at is None
        or not proposed_at <= executing_at <= end
        or proposal["label"] != operation["label"]
    ):
        return None
    if conversations and conversations.get(
        proposer.get("span_id")
    ) != conversations.get(final["span_id"]):
        return None
    catalog = function_catalog(context)
    policies = [
        item["text"]
        for item in context
        if item.get("text")
        and (
            item.get("role") in {"system", "developer"}
            or item["kind"] == "system_instruction"
        )
    ]
    return dict(
        final=final,
        execution=execution,
        user=user,
        reply=reply,
        operation=operation,
        returned=returned,
        received=received,
        catalog=catalog,
        policies=policies,
        proposal=proposal,
        delivery=delivery,
    )
