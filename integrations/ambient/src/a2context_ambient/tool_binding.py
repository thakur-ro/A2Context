"""Review a tool's reported handling of supplied arguments."""

import json

from .continuation import function_catalog
from .work_queue import issue_key


def candidates(run, handoffs, user_messages, rendered_results):
    calls = {row["id"]: row for row in run["calls"]}
    rendered = {(row["call"], row.get("received_context")) for row in rendered_results}
    positions = {(row["call"], row["item"]): row for row in user_messages
                 if (row["call"], row["item"]) not in rendered}
    selected = []
    seen = set()
    for row in handoffs:
        binding = row.get("binding")
        if row["status"] != "matched" or not binding or not binding["ignored"]:
            continue
        proposer = calls.get(row["proposal"]["span_id"])
        execution = calls.get(row["execution_call"])
        if not proposer or not execution:
            continue
        arguments = execution["executed_tool_arguments"]["value"]
        arguments = json.loads(arguments) if isinstance(arguments, str) else arguments
        tasks = [(item, positions[(proposer["id"], item["id"])]) for item in proposer["context"]
                 if (proposer["id"], item["id"]) in positions and item.get("text")]
        if not tasks:
            continue
        task, source = max(tasks, key=lambda pair: pair[0]["evidence"]["message_index"])
        task_text = source.get("text", task["text"])
        if len(task_text) > 1600:
            continue
        definition, _ = function_catalog(proposer["context"]).get(row["tool"], ({}, None))
        parameters = definition.get("parameters")
        properties = parameters.get("properties") if isinstance(parameters, dict) else None
        for field in binding["ignored"]:
            key = (row["tool"], field, task_text)
            if key in seen or field not in arguments:
                continue
            supplied = json.dumps({field: arguments[field]}, ensure_ascii=False)
            if len(supplied) > 450:
                continue
            seen.add(key)
            selected.append((row, field, supplied, task_text, source, definition,
                             isinstance(properties, dict) and field in properties))
            if len(selected) >= 3:
                return selected
    return selected


def review(call, schema, run, handoffs, user_messages, rendered_results=()):
    options = candidates(run, handoffs, user_messages, rendered_results)
    if not options:
        return None
    output = call(
        "Choose one dropped tool argument that matters to an explicit requirement in the captured user message. "
        "The tool receiver confirmed which field failed to reach the handler. That alone does not establish "
        "an incorrect answer or a defect. Leave routine or irrelevant omissions quiet by returning id 0. "
        "For a recommendation, quote the shortest exact phrase in the user message that establishes why "
        "the ignored field matters. Choose check_contract if this likely needs a tool that supports the "
        "requested constraint. Choose check_binding if the tool already promises to support it.",
        {"options": [{"id": index, "tool": row["tool"], "argument": supplied, "user_message": task,
                      "advertised_field": advertised}
                     for index, (row, _, supplied, task, _, _, advertised) in enumerate(options, 1)]},
        schema({"id": {"type": "integer", "enum": list(range(len(options) + 1))},
                "quote": {"type": "string"}, "action": {"type": "string", "enum": ["check_contract", "check_binding"]}}),
        130,
    )
    index, quote, action = output.get("id"), output.get("quote"), output.get("action")
    if type(index) is not int or not 1 <= index <= len(options) or action not in ("check_contract", "check_binding"):
        return None
    row, field, supplied, task, source, definition, advertised = options[index - 1]
    if not isinstance(quote, str) or not 4 <= len(quote.strip()) <= 280 or task.count(quote) != 1:
        return None
    excerpt = task if len(task) <= 280 else quote
    start = len(task[:task.index(excerpt)].encode("utf-8"))
    position = {**source["location"], "bytes": [start, start + len(excerpt.encode("utf-8"))]}
    tool = row["tool"]
    binding = row["binding"]
    check_contract = action == "check_contract" or not advertised
    return {
        "status": "investigate",
        **({"issue_key": issue_key("tool_argument_binding", tool, field, definition, check_contract)}
           if definition else {}),
        "title": f"{tool} dropped the {field} argument",
        "body": (f"Check the {tool} definition for {field} support before relying on this result."
                 if check_contract
                 else f"Inspect how {tool} binds {field}. Check that a call with this argument reaches the handler."),
        "observations": [f"The model proposed {field} and the dispatcher sent it. The tool reported that it was ignored."],
        "questions": [f"Where did {tool} drop {field}?"],
        "evidence": [{"id": "B1", "kind": "captured diagnosis", "trace": run["id"], "excerpts": [
            {"role": "user", "label": "Requirement in the model request", "excerpt": excerpt,
             "location": source["request_evidence"], "request_location": position},
            {"role": "tool_call", "label": "Argument proposed by the model", "excerpt": supplied,
             "location": row["proposal"]},
            {"role": "executed_tool_arguments", "label": "Argument sent by the dispatcher", "excerpt": supplied,
             "location": row["execution"]},
            {"role": "tool_binding", "label": "Tool binding receipt", "excerpt":
             json.dumps({"received": binding["received"], "ignored": binding["ignored"]}, ensure_ascii=False),
             "location": binding["evidence"]},
        ]}],
    }


def answer(brief, question):
    if question not in brief.get("questions", ()) or not any(
        excerpt.get("role") == "tool_binding"
        for evidence in brief.get("evidence", ()) for excerpt in evidence.get("excerpts", ())
    ):
        return None
    return {**brief, "title": "Where the argument stopped",
            "body": brief["observations"][0] + " The receipt locates the drop at the tool binding boundary.",
            "questions": []}
