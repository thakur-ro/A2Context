"""Associate tool stages using captured invocation IDs and span order."""

from collections import defaultdict

from .continuation import delivery_kind, timestamp


def sequences(calls):
    proposals = defaultdict(list)
    executions = defaultdict(list)
    inputs = defaultdict(list)
    for call in calls:
        operations = [row for row in call["decisions"] if row["kind"] == "tool_execution"]
        for decision in call["decisions"]:
            if decision["kind"] == "tool_call" and (invocation := decision.get("tool_call_id")):
                proposals[invocation].append((call, decision))
        for result in call["tool_results"]:
            invocation, origin = result["tool_call_id"], result["evidence"]
            if not invocation or origin.get("span_id") != call.get("span_id"):
                continue
            if origin.get("message_index") is not None:
                inputs[invocation].append((call, result))
            elif len(operations) == 1 and origin == operations[0]["evidence"]:
                executions[invocation].append((call, operations[0], result))

    recent = [*proposals.items()][-3:]
    for invocation, versions in reversed(recent):
        if len(versions) != 1:
            continue
        proposer, proposal = versions[0]
        proposed = timestamp(proposer.get("ended_at"))
        if proposed is None:
            continue
        execution = None
        when = proposed
        if len(executions[invocation]) == 1:
            call, operation, returned = executions[invocation][0]
            start, end = timestamp(call.get("started_at")), timestamp(call.get("ended_at"))
            if start and end and proposed <= start <= end and operation["label"] == proposal["label"]:
                execution = (call, operation, returned)
                when = end
        later_inputs = []
        for call, result in inputs[invocation]:
            start = timestamp(call.get("started_at"))
            if start is not None and when <= start and call["id"] != proposer["id"]:
                later_inputs.append((start, call, result))
        later_inputs.sort(key=lambda entry: entry[0])
        # Old tool results often reappear in every later prompt. Use the first observed input.
        received = None
        delivery = None
        if later_inputs and (len(later_inputs) == 1 or later_inputs[0][0] < later_inputs[1][0]):
            _, reader, result = later_inputs[0]
            received = (reader, result)
            if execution and result.get("outcome") is not None and execution[2].get("outcome") is not None:
                delivery = delivery_kind(execution[2]["outcome"], result["outcome"])
                delivery = delivery or "different_payload"
        yield proposer, proposal, execution, received, delivery
