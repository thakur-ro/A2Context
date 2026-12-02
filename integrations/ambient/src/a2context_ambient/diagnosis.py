"""Screen one captured conversation for an engineer's next investigation."""

from collections import Counter
import json
import re

from .continuation import TOOL_MESSAGE_PARTS, context_role, function_catalog, timestamp
from .source_gap import text_values
from .tool_sequence import sequences


RETRIEVED_EXCERPT_CHARS = 700
EXCERPT_CHARS = 450
RESPONSE_TAIL_CHARS = 550
ENCODED_SOURCE_LOCATIONS = {"json_content_match", "html_entity_match"}
INSTRUCTION_BLOCK = re.compile(r"[^\n]+(?:\n(?![ \t]*(?:\n|[-*+][ \t]|#{1,6}[ \t]|\d+[.)][ \t]))[^\n]+)*")
PROMPT_ROLES = {"system", "developer", "user", "assistant", "tool", "tool_definition", "input_document",
                "retrieval_query", "retrieved_passage", "received_tool_result"}


def bounded_excerpt(text, location, limit):
    """Retain the complete encoded value or the verified literal prefix range."""
    if len(text) <= limit:
        return text, location
    excerpt = text[:limit]
    if location and (bounds := location.get("bytes")):
        start, end = bounds
        if location.get("status") in ENCODED_SOURCE_LOCATIONS:
            return excerpt, location
        if location.get("status") == "unique" and end - start == len(text.encode("utf-8")):
            location = {**location, "bytes": [start, start + len(excerpt.encode("utf-8"))]}
        else:
            location = {"status": "excerpt_position_unavailable", "pointer": location["pointer"]}
    return excerpt, location


def user_window(text, location, query):
    """Keep a verified query near the end of its containing user message in view."""
    if not isinstance(text, str) or len(text) <= EXCERPT_CHARS or not query:
        return text, location, False
    query_location = query["location"]
    bounds = location.get("bytes")
    query_bounds = query_location.get("bytes")
    if (location.get("status") != "unique" or query_location.get("status") != "unique"
            or location["pointer"] != query_location["pointer"] or not bounds or not query_bounds):
        return text, location, False
    begin, end = bounds
    lower, upper = query_bounds
    tail = text[-EXCERPT_CHARS:]
    tail_bytes = tail.encode("utf-8")
    start = end - len(tail_bytes)
    if (begin + len(text.encode("utf-8")) != end
            or upper <= begin + len(text[:EXCERPT_CHARS].encode("utf-8"))
            or not start <= lower < upper <= end
            or tail_bytes[lower - start:upper - start] != query["text"].encode("utf-8")):
        return text, location, False
    return tail, {**location, "bytes": [start, end]}, True


def declared_user_request(call):
    """Read a single application-declared task whose range the receiver resolved."""
    matches = [item for item in call["context"]
               if item["kind"] == "user_request" and item.get("role") == "user"
               and item.get("availability") == "included" and item.get("source_id")
               and item.get("request_fragment") and item.get("text")]
    return matches[0] if len(matches) == 1 else None


def tool_name_pattern(names):
    return re.compile(r"(?<![\w.-])(?:" + "|".join(map(re.escape, names)) + r")(?![\w-]|\.[\w-])")


def instruction_window(text, task, location, tools=()):
    """Keep a relevant instruction past the prefix, with its original byte range."""
    if (len(text) <= EXCERPT_CHARS or not (task or tools) or location.get("status") != "unique"
            or location.get("bytes") != [0, len(text.encode("utf-8"))]):
        return None
    words = re.compile(r"[^\W\d_]{4,}")
    terms = set(words.findall(task[:1200].casefold())) if task else set()
    counts = Counter(words.findall(text.casefold())) if terms else {}
    names = tool_name_pattern(tools) if tools else None
    best = None
    blocks = INSTRUCTION_BLOCK.finditer(text) if tools else re.finditer(r"[^\n]+", text)
    for line in blocks:
        line_text = line.group()
        previous = None
        for sentence in re.finditer(r".+?(?:[.!?](?=\s|$)|$)", line_text, re.DOTALL):
            start = sentence.start()
            if not tools and previous is not None and sentence.end() - previous <= EXCERPT_CHARS:
                # The preceding sentence can name the subject of a scope restriction.
                start = previous
            previous = sentence.start()
            fragment = line_text[start:sentence.end()]
            offset = line.start() + start
            if offset + len(fragment) <= EXCERPT_CHARS or len(fragment) > EXCERPT_CHARS:
                continue
            if names:
                score = len(set(names.findall(fragment)))
                if not score:
                    continue
            else:
                matches = set(words.findall(fragment.casefold())) & terms
                if len(matches) < 2:
                    continue
                score = sum(1 / counts[term] for term in sorted(matches))
            if best is None or score > best[0]:
                best = score, offset, fragment
    if best is None:
        return None
    score, start, fragment = best
    excerpt = fragment.strip()
    start += len(fragment) - len(fragment.lstrip())
    offset = len(text[:start].encode("utf-8"))
    return score, excerpt, {**location, "bytes": [offset, offset + len(excerpt.encode("utf-8"))]}


def reply_text(outcome, location):
    """Project a structured SDK response to its last captured assistant text part."""
    if (not location or location.get("field") != "output.value" or not isinstance(outcome, list)
            or len(outcome) != 1 or not isinstance(response := outcome[0], dict)
            or response.get("object") != "response" or not isinstance(items := response.get("output"), list)):
        return outcome, location
    for index in range(len(items) - 1, -1, -1):
        item = items[index]
        if (not isinstance(item, dict) or item.get("type") != "message" or item.get("role") != "assistant"
                or not isinstance(content := item.get("content"), list)):
            continue
        for part_index in range(len(content) - 1, -1, -1):
            part = content[part_index]
            if (isinstance(part, dict) and part.get("type") == "output_text"
                    and isinstance(text := part.get("text"), str) and text.strip()):
                return text, {**location, "field": f"output.value#/0/output/{index}/content/{part_index}/text"}
    return None, location


def receipts(run, retrieval, argument_handoffs=(), rendered_results=(), tool_contracts=(),
             user_messages=(), *, native_results=(), workflow_boundary=None, instruction_messages=()):
    """Index bounded excerpts with locators that come from the receiver."""
    entries = {}
    locations = {}
    repeated_inputs = set()
    order = {call["id"]: index for index, call in enumerate(run["calls"], start=1)}
    query = retrieval and retrieval.get("query")
    locations_by_item = {(item["call"], item["item"]): item for item in user_messages}
    instructions = {(item["call"], item["item"]): item for item in instruction_messages}
    original_question = ((workflow_boundary or {}).get("task") or {}).get("text") or (query or {}).get("text")
    focus = None
    action_windows = {}

    def add(call, role, text, location, request_location=None, *, label=None, link=False,
            source_origin=None, truncated=False, omitted_prefix=False, document_change=None):
        if text is None or text == "__REDACTED__" or not location:
            return
        if not location.get("span_id") or not location.get("field"):
            return
        if not isinstance(text, str):
            text = json.dumps(text, ensure_ascii=False, sort_keys=True)
        if not text.strip() and document_change is None:
            return
        position = None
        if request_location:
            position = (request_location["pointer"], tuple(request_location.get("bytes", ())))
        signature = (role, location["span_id"], location["field"], location.get("message_index"),
                     location.get("part_index"), position, text, document_change)
        if ref := locations.get(signature):
            if label:
                entries[ref]["label"] = label
            return ref
        if not link:
            if (role, text) in repeated_inputs:
                return
            repeated_inputs.add((role, text))
        limit = RETRIEVED_EXCERPT_CHARS if role == "retrieved_passage" else EXCERPT_CHARS
        excerpt, request_location = bounded_excerpt(text, request_location, limit)
        processing = calls[call].get("prompt_processing") or {}
        retention_unknown = (processing and processing["processed_tokens"] < processing["rendered_tokens"]
                             and (request_location or role in PROMPT_ROLES))
        ref = f"E{len(entries) + 1}"
        locations[signature] = ref
        entries[ref] = {
            "call": call, "step": order[call], "role": role, "excerpt": excerpt,
            "truncated": truncated or len(text) > limit, "location": location,
            **({"omitted_prefix": True} if omitted_prefix else {}),
            **({"label": label} if label else {}),
            **({"request_location": request_location} if request_location else {}),
            **({"runtime_retention": "unknown_after_truncation"} if retention_unknown else {}),
            **({"source_origin": source_origin} if source_origin else {}),
            **({"document_change": document_change} if document_change is not None else {}),
        }
        return ref

    def decision_ref(call, row, *, link=False):
        role = row["kind"]
        outcome, location = row.get("outcome"), row.get("evidence")
        if role == "model_output":
            outcome, location = reply_text(outcome, location)
        return add(call["id"], role, outcome, location,
                   label=row.get("label") if role != "model_output" else None, link=link)

    calls = {call["id"]: call for call in run["calls"]}
    rendered_contexts = set()
    native_messages = set()
    provider_inputs = {}
    for delivery, located in (("exact", native_results), ("exact_rendered_payload", rendered_results)):
        for receipt in located:
            reader, execution = calls.get(receipt["call"]), calls.get(receipt["execution"])
            if not reader or not execution or (start := timestamp(reader.get("started_at"))) is None:
                continue
            invocation = receipt["invocation"]
            result = next((r for r in execution["tool_results"] if r["tool_call_id"] == invocation
                           and r["evidence"] == receipt["execution_evidence"]), None)
            if result is None or result.get("outcome") is None:
                continue
            payload = result["outcome"]
            if delivery == "exact_rendered_payload":
                if not isinstance(payload, str):
                    continue
                payload = payload.strip()
                if context := receipt.get("received_context"):
                    rendered_contexts.add((reader["id"], context))
            else:
                native_messages.add((reader["id"], invocation))
            key = (execution["id"], invocation)
            current = provider_inputs.get(key)
            if current is None or start < current[0]:
                provider_inputs[key] = (start, reader, payload, receipt, delivery)

    for call in reversed(run["calls"][-4:]):
        cid = call["id"]
        proposed_tools = tuple(sorted({row["label"] for row in call["decisions"][-2:]
                                       if row["kind"] == "tool_call" and row.get("label")}))
        if error := call.get("tool_error"):
            add(cid, "tool_error", "The tool execution reported ERROR.", error)
        for row in call["decisions"][-2:]:
            decision_ref(call, row)
        for row in call["tool_results"][-2:]:
            if (row.get("evidence", {}).get("message_index") is not None
                    and (cid, row["tool_call_id"]) not in native_messages):
                add(cid, "received_tool_result", row.get("outcome"), row["evidence"])
        visible = [row for row in call["context"] if row.get("availability") == "included"
                   and row["kind"] not in TOOL_MESSAGE_PARTS
                   and not (query and row["kind"] == "retrieval_query"
                            and row.get("evidence") == query["origin"])
                   and (cid, row.get("id")) not in rendered_contexts]
        if task := declared_user_request(call):
            fragment = task["request_fragment"]
            span = fragment["text_range"]
            add(cid, "user", task["text"], task["evidence"], label="Application-declared task",
                request_location={"status": "unique", "pointer": fragment["pointer"],
                                  "bytes": [span["start_byte"], span["end_byte"]]})
        visible = [row for row in visible if row["kind"] != "user_request" or not row.get("request_fragment")]
        groups = (({"retrieval_query", "user"}, 2), ({"input_document"}, 2), ({"system", "developer"}, 2),
                  ({"tool_definition"}, 3), ({"assistant", "tool"}, 2))
        for roles, cap in groups:
            matching = [row for row in visible if context_role(row) in roles]
            for row in matching[-cap:]:
                role, text, evidence = context_role(row), row.get("text"), row.get("evidence")
                position = locations_by_item.get((cid, row["id"])) if role == "user" else None
                if position:
                    text = position.get("text", text)
                    origin = {**position["request_evidence"], "message_index": evidence.get("message_index")}
                    located_query = query if query and cid == retrieval["answer_call"] else None
                    excerpt, location, omitted = user_window(text, position["location"], located_query)
                    add(cid, role, excerpt, origin, location, label="User message in provider request",
                        truncated=omitted, omitted_prefix=omitted)
                elif (position := instructions.get((cid, row["id"]))) and text:
                    decoded = position.get("text", text)
                    origin = {**position["request_evidence"], "message_index": evidence.get("message_index"),
                              "part_index": evidence.get("part_index")}
                    location = position["location"]
                    if proposed_tools and (window := instruction_window(decoded, None, location, tools=proposed_tools)):
                        current = action_windows.get(cid)
                        if current is None or window[0] > current[0]:
                            score, excerpt, bounds = window
                            action_windows[cid] = score, role, excerpt, origin, bounds
                    if add(cid, role, decoded, origin, location) and (
                        window := instruction_window(decoded, original_question, location)
                    ):
                        score, excerpt, window_location = window
                        if focus is None or score > focus[0]:
                            focus = score, cid, role, excerpt, origin, window_location
                else:
                    add(cid, role, text, evidence)
    if focus:
        _, cid, role, excerpt, origin, location = focus
        add(cid, role, excerpt, origin, location, label="Task-related instruction in provider request",
            truncated=True, omitted_prefix=True)
    action_refs = {}
    for cid, (_, role, excerpt, origin, location) in list(action_windows.items())[:2]:
        action_refs[cid] = add(cid, role, excerpt, origin, location, label="Instruction naming a tool proposed on this call",
                               link=True, truncated=True, omitted_prefix=True)
    if retrieval:
        if query:
            add(retrieval["answer_call"], "retrieval_query", query["text"],
                retrieval["request_evidence"], query["location"], label="Search query in provider request")
        for passage in retrieval["passages"]:
            if passage["location"]["status"] in {"unique", *ENCODED_SOURCE_LOCATIONS}:
                add(retrieval["answer_call"], "retrieved_passage", passage["excerpt"],
                    retrieval["request_evidence"], passage["location"],
                    label="Retrieved passage in provider request", source_origin=passage["origin"],
                    truncated=passage.get("excerpt_truncated", False))
        for index, delivery in enumerate(retrieval.get("delivery_changes", ()), start=1):
            change = delivery.get("change")
            if not change or delivery["retrieval_call"] not in order:
                continue
            original, request = change["retrieved"], change["request"]
            source = add(delivery["retrieval_call"], "document_before_delivery", original["excerpt"],
                         delivery["retrieval_evidence"], label="Changed range in retrieved document",
                         link=True, truncated=original["truncated"], document_change=index)
            if source:
                entries[source]["document_bytes"] = original["bytes"]
            add(retrieval["answer_call"], "document_at_delivery", request["excerpt"],
                retrieval["request_evidence"], {**delivery["request_location"], "bytes": request["bytes"]},
                label="Corresponding range in provider request", link=True, truncated=request["truncated"],
                document_change=index)
    changes = {(row["proposal"]["span_id"], row["invocation"]): row for row in argument_handoffs
               if row["status"] == "changed"}
    contracts = {(row["call"], row["decision"]): row for row in tool_contracts}
    attempts = {(call["id"], decision.get("id")): (call, decision) for call in run["calls"]
                for decision in call["decisions"] if decision["kind"] == "tool_call"}
    paths = []
    for proposer, proposal, execution, received, delivery in sequences(run["calls"]):
        source = decision_ref(proposer, proposal, link=True)
        if source is None:
            continue
        path = {"tool": proposal["label"], "proposal": source}
        if (instruction := action_refs.get(proposer["id"])) and tool_name_pattern((proposal["label"],)).search(entries[instruction]["excerpt"]):
            path["request_instruction"] = instruction
        if definition := function_catalog(proposer["context"]).get(proposal["label"]):
            item = definition[1]
            if item.get("availability") == "included":
                path["definition"] = add(proposer["id"], "tool_definition", item["text"],
                                         item["evidence"], link=True)
        contract = contracts.get((proposer["id"], proposal.get("id")))
        if contract and contract["undeclared_count"]:
            schema = add(proposer["id"], "tool_definition", contract["schema"], contract["request_evidence"],
                         {"pointer": contract["schema_pointer"]}, label="Captured tool schema", link=True)
            if schema:
                mismatch = {"definition": schema, "undeclared_fields": contract["undeclared_fields"],
                            "undeclared_count": contract["undeclared_count"]}
                earlier_end = timestamp(proposer.get("ended_at"))
                for key, (later, retry) in attempts.items():
                    other = contracts.get(key)
                    if not other or other["tool"] != contract["tool"] or other["undeclared_count"]:
                        continue
                    later_start = timestamp(later.get("started_at"))
                    if (other["schema_sha256"] == contract["schema_sha256"]
                            and retry.get("tool_call_id") != proposal.get("tool_call_id")
                            and earlier_end and later_start and earlier_end <= later_start):
                        if witness := decision_ref(later, retry, link=True):
                            mismatch["later_proposal_without_undeclared_fields"] = witness
                        break
                path["closed_schema_mismatch"] = mismatch
        if execution:
            call, operation, _ = execution
            path["execution"] = decision_ref(call, operation, link=True)
            change = changes.get((proposer["span_id"], proposal["tool_call_id"]))
            arguments = call.get("executed_tool_arguments")
            if (change and arguments and change["execution_call"] == call["id"]
                    and change["execution"] == arguments["evidence"]):
                executed = add(call["id"], "executed_tool_arguments", arguments["value"], arguments["evidence"],
                               label=proposal["label"], link=True)
                if executed:
                    path["executed_arguments"] = executed
                    path["changed_argument_fields"] = change["changed_fields"]
            if error := call.get("tool_error"):
                path["execution_status"] = add(call["id"], "tool_error",
                                               "The tool execution reported ERROR.", error, link=True)
        provider = provider_inputs.get((execution[0]["id"], proposal["tool_call_id"])) if execution else None
        if received or provider:
            request_location = None
            if provider and (not received or provider[0] <= timestamp(received[0]["started_at"])):
                _, reader, payload, receipt, delivery = provider
                request_location = {"status": "unique", **receipt["received"]}
                origin = receipt["request_evidence"]
            else:
                reader, result = received
                origin = result["evidence"]
                payload = result.get("outcome")
            path["received"] = add(reader["id"], "received_tool_result", payload,
                                   origin, request_location, label=proposal["label"], link=True)
            if delivery and path.get("execution") and path["received"]:
                path["delivery"] = delivery
                if delivery in {"exact_rendered_payload", "exact", "equivalent_json"}:
                    entries[path["received"]]["copied_from_execution"] = execution[0]["id"]
            decisions = reader["decisions"]
            next_call = next((d for d in decisions if d["kind"] == "tool_call"), None)
            if next_call or decisions:
                path["next_output"] = decision_ref(reader, next_call or decisions[-1], link=True)
        paths.append({key: value for key, value in path.items() if value is not None})
    boundary = {}
    for identifier, field, label, step in (
        ("Q1", "task", "Original application task", 0),
        ("A1", "response", "Application response", len(order) + 1),
    ):
        if entry := (workflow_boundary or {}).get(field):
            text, location = entry["text"], entry["evidence"]
            if text != "__REDACTED__":
                boundary[identifier] = {
                    "call": location["span_id"], "step": step, "role": "application_" + field, "label": label,
                    "excerpt": text[:EXCERPT_CHARS], "truncated": len(text) > EXCERPT_CHARS, "location": location,
                }
                if field == "response" and len(text) > EXCERPT_CHARS:
                    start = max(EXCERPT_CHARS, len(text) - RESPONSE_TAIL_CHARS)
                    tail = text[start:]
                    end_byte = len(text.encode("utf-8"))
                    beginning = boundary[identifier]
                    beginning["excerpt_bytes"] = [0, len(beginning["excerpt"].encode("utf-8"))]
                    boundary["A2"] = {
                        **beginning, "label": "End of application response", "excerpt": tail,
                        "omitted_prefix": True, "excerpt_bytes": [end_byte - len(tail.encode("utf-8")), end_byte],
                    }
    return {**boundary, **entries}, paths


REPLY_ROLES = {"model_output", "application_response"}
OUTCOME_ROLES = REPLY_ROLES | {"tool_error", "tool_call", "tool_execution"}
REQUIREMENT_ROLES = {"user", "system", "developer", "application_task"}


def assessable(evidence, paths=(), final_choice=None):
    if final_choice and set(final_choice.values()) <= evidence.keys():
        return True
    for path in paths:
        mismatch = path.get("closed_schema_mismatch")
        if mismatch and {path["proposal"], mismatch["definition"]} <= evidence.keys():
            return True
    outcomes = [entry for entry in evidence.values()
                if entry["role"] in OUTCOME_ROLES and entry["role"] != "tool_call"]
    inputs = [entry for entry in evidence.values() if entry["role"] not in OUTCOME_ROLES]
    return any(outcome["excerpt"] != source["excerpt"] and not (
        source.get("copied_from_execution") is not None
        and source["copied_from_execution"] == outcome.get("call")
        and outcome["role"] in {"tool_execution", "tool_error"}
    ) for outcome in outcomes for source in inputs)


def final_tool_choice(run, findings, evidence):
    """Bind a receiver-verified mismatch on the last captured call in this scope."""
    if not run["calls"]:
        return None
    last = run["calls"][-1]
    for finding in findings:
        if finding["kind"] != "tool_choice" or finding["call_id"] != last["id"]:
            continue
        detail = finding["detail"]
        if "proposal_count" in detail:
            continue
        output = next((ref for ref, entry in evidence.items()
                       if entry["call"] == last["id"] and entry["location"] == detail["output_evidence"]), None)
        request = detail["request_evidence"]
        if output is None or request.get("span_id") != last.get("span_id"):
            continue
        source = f"E{len(evidence) + 1}"
        evidence[source] = {"call": last["id"], "step": evidence[output]["step"], "role": "request_contract",
                            "excerpt": json.dumps(detail["choice"], ensure_ascii=False), "truncated": False,
                            "location": request, "request_location": {"pointer": "/tool_choice"}}
        return {"request": source, "output": output}
    return None


def source_attribution(call, object_schema, run, evidence):
    """Compare attribution with instructions on the provider call that supplied the reply."""
    reply = evidence.get("A1")
    policy = next((entry for entry in evidence.values()
                   if entry.get("label") == "Task-related instruction in provider request"), None)
    if not reply or reply["truncated"] or not policy or policy.get("runtime_retention"):
        return None
    if not re.search(r"\b(?:cannot|can.t|no|not|only|without|unavailable|inaccessible)\b",
                     policy["excerpt"], re.I):
        return None
    text = reply["excerpt"]
    providers = set()
    for span in run["calls"]:
        for decision in span["decisions"]:
            outcome = decision.get("outcome")
            if decision["kind"] == "model_output" and outcome == text:
                providers.add(span["id"])
            elif decision["kind"] == "tool_call":
                try:
                    if isinstance(outcome, str) and len(outcome) <= 16 * 1024:
                        outcome = json.loads(outcome)
                    if isinstance(outcome, (dict, list)) and text in text_values(outcome):
                        providers.add(span["id"])
                except (ValueError, RecursionError):
                    pass
    if providers != {policy["call"]}:
        return None
    conflict = "claimed_source_explicitly_unavailable"
    result = call(
        "Identify one source the reply claims to have accessed. Do not treat words inside a quote, refusal or hypothetical as a claim. "
        "If there is such a source, decide whether the received instruction explicitly declares that source inaccessible. "
        "For a reply that makes no source claim, use no_access_claim. If the instruction leaves access unclear, use unclear. "
        "Only return claimed_source_explicitly_unavailable when the two statements directly disagree.",
        {"received_instruction": policy["excerpt"], "delivered_reply": text},
        object_schema({"verdict": {"type": "string", "enum": [
            conflict, "no_access_claim", "source_access_consistent", "unclear",
        ]}}), 60,
    )
    if result.get("verdict") == conflict:
        return policy, reply
    return None


def same_output_proposals(evidence, paths):
    """Group proposals that occupy distinct parts of one captured output message."""
    messages = {}
    for path in paths:
        ref = path["proposal"]
        location = evidence[ref]["location"]
        message = location.get("message_index")
        part = location.get("part_index")
        if location["field"] == "gen_ai.output.messages" and message is not None and part is not None:
            parts = messages.setdefault((location["span_id"], message), {})
            parts.setdefault(part, []).append(ref)
    return [
        [refs[0] for _, refs in sorted(parts.items())]
        for parts in messages.values()
        if len(parts) > 1 and all(len(refs) == 1 for refs in parts.values())
    ]


def candidate(call, object_schema, evidence, paths, final_choice=None):
    string = {"type": "string"}
    methods = {"inspect": "Inspect", "compare": "Compare", "replay": "Replay"}
    fields = {
        "status": {"type": "string", "enum": ["quiet", "investigate"]},
        "title": string, "observation": string, "question": string,
        "check": object_schema({"method": {"type": "string", "enum": list(methods)},
                                "target": string, "signal": string}),
        "support": {"type": "array", "items": {"type": "string", "enum": list(evidence)}, "maxItems": 4},
    }
    excerpts = {}
    document_changes = {}
    for ref, entry in evidence.items():
        # Evidence IDs identify excerpts in the prompt. Keep the full locators
        # on the host to verify and display any citations the model selects.
        excerpt = {key: entry[key] for key in ("step", "role", "excerpt", "truncated", "omitted_prefix", "label", "runtime_retention")
                   if key in entry}
        if match := entry.get("request_location", {}).get("status"):
            excerpt["request_match"] = match
        if entry.get("copied_from_execution"):
            excerpt["copied_tool_result"] = True
        if "document_change" in entry:
            document_changes.setdefault(entry["document_change"], []).append(ref)
        excerpts[ref] = excerpt
    sample = {"captured_evidence": excerpts}
    application_replies = {ref for ref, entry in evidence.items() if entry["role"] == "application_response"}
    if paths:
        sample["tool_sequences"] = paths
    interpretation = (
        "Each tool sequence links an actual proposal to a captured execution and the earliest receipt in this sample by "
        "invocation ID. A missing stage means it was unobserved. The next output shows what the model "
        "recorded after receiving that result. A later proposal can show the workflow moved on from "
        "an earlier error. Treat a result and a receipt marked exact, exact_rendered_payload or equivalent_json "
        "as one observation. Check later observations before calling a failure unresolved. "
    ) if paths else ""
    if application_replies:
        interpretation += (
            "The application_response is the reply the application recorded returning to the user. "
            "The beginning and end may be separate excerpts of the same reply. "
            "Use them to check what the user saw. A provider message or tool proposal may differ from that reply. "
            "Check for real uncertainty in the returned reply before flagging an unsupported answer. "
            "A null field in an archive does not establish current state. A failed lookup does not establish whether "
            "another source has the answer. Cite the captured reply and the input establishing the boundary of knowledge. "
        )
        if paths:
            interpretation += (
                "Prioritize a problem that persisted into the application response. Check the final answer against "
                "the requested outcome and the last relevant received result. An earlier failure can explain a "
                "remaining problem, or can be followed by a successful result. For a tool investigation, cite "
                "the application response and explain the specific consequence that remained at completion. "
            )
    if any(e["role"] == "application_task" for e in evidence.values()):
        interpretation += (
            "The application_task records the user's task before retries and context assembly. "
            "Use it for scope. Use request evidence to establish what the provider received. "
        )
    if any("request_instruction" in path for path in paths):
        interpretation += (
            "Compare the proposed action with the task, its request_instruction and the observed outcome. "
            "For a tool that changes state, check whether the user requested the action and whether the "
            "captured history shows any prerequisite was met before execution. A reply confirming success "
            "can accompany an unintended action. Treat missing history as unknown. For an unintended "
            "action, cite the task, the applicable instruction and the observed effect. "
        )
    if any(entry.get("runtime_retention") for entry in evidence.values()):
        interpretation += (
            "The runtime shortened one or more prompts. Excerpts marked unknown_after_truncation establish "
            "what was sent. The retained text is unknown. Do not claim that the model read those excerpts or "
            "that any particular passage was removed. "
        )
    if any(e["role"] == "input_document" for e in evidence.values()):
        interpretation += "An input_document is captured context supplied to the model. Use it as source data. "
    if together := same_output_proposals(evidence, paths):
        sample["proposals_in_same_output_message"] = together
        interpretation += (
            "Each proposals_in_same_output_message group was emitted together. A proposal cannot have read "
            "another proposal's later execution result. Independent calls may be emitted together, and an "
            "argument can be computed in advance. Check the task, both arguments and recorded outcome before "
            "suggesting a dependency or a change to scheduling. "
        )
    if any("executed_arguments" in path for path in paths):
        interpretation += (
            "A linked argument change can be intentional normalization. Investigate it only when the captured "
            "request, tool contract or result establishes a specific scope change or consequence. "
        )
    if document_changes:
        sample["matched_document_change_ranges"] = list(document_changes.values())
        interpretation += (
            "Each matched_document_change_ranges pair shows the changed part of the same document "
            "before and after assembly. An empty excerpt marks a position with no text. Rendering may "
            "change the text intentionally. Investigate a change only when you can cite both parts "
            "and a specific mismatch with a later recorded outcome. A difference does not establish influence. "
        )
    if any("closed_schema_mismatch" in path for path in paths):
        interpretation += (
            "A closed_schema_mismatch names extra top-level arguments forbidden by the exact schema sent with "
            "that proposal. Cite the linked definition and proposal when describing this mismatch. A marked "
            "later proposal omitted the extra fields under the same schema. Investigate the observed "
            "consequence and check what followed the later attempt before attributing the final outcome. "
        )
    if final_choice:
        sample["final_tool_choice_mismatch"] = final_choice
        interpretation += (
            "The receiver verified a tool-choice mismatch on the last captured call. Focus on the linked "
            "request contract and output. Propose a new check of the endpoint or request mode using the same "
            "captured context, with an observable response to compare. Do not dispatch a proposal. Do not "
            "assume the mismatch explains the entire workflow. Cite both linked items or choose quiet. "
        )
    proposal = call(
        "Review a recorded LLM workflow for its engineer. Look for a specific obstacle in how the "
        "software assembled context, used a tool or interpreted a result. Do not solve the end user's task. "
        "A tool_call entry gives the proposed name and arguments. Use an execution or receipt entry to make "
        "a claim about what ran or what it returned. A missing execution span leaves execution unknown. "
        "Higher step numbers are later calls. An excerpt can be incomplete and different "
        "calls can contain different inputs. " + interpretation +
        "Select quiet for routine activity, appropriate refusals or "
        "insufficient evidence for a concrete investigation. To investigate, cite at least one captured "
        "outcome and one distinct input or received result. Copies of the same tool error are one fact. "
        "State their specific observable mismatch. Exclude "
        "generic advice, speculation about missing data and checks the workflow already performed. "
        "For the check, choose an operation. Name a target for the operation and the observable signal "
        "that would help distinguish explanations. Give one follow-up question about this evidence. "
        "Keep each text field to one sentence or shorter.",
        sample, object_schema(fields), 360,
    )
    if proposal.get("status") == "quiet":
        return "no_supported_recommendation", None
    unverified = "unverified_recommendation", None
    support = proposal.get("support")
    check = proposal.get("check")
    if (
        proposal.get("status") != "investigate"
        or not isinstance(support, list) or not 2 <= len(support) <= 4
        or any(not isinstance(ref, str) or ref not in evidence for ref in support)
        or any(not isinstance(proposal.get(key), str) or not proposal[key].strip()
               for key in ("title", "observation", "question"))
        or not isinstance(check, dict)
        or not isinstance(check.get("method"), str) or check["method"] not in methods
        or any(not isinstance(check.get(key), str) or not check[key].strip()
               for key in ("target", "signal"))
    ):
        return unverified
    selected = {ref: evidence[ref] for ref in support}
    if paths and application_replies and application_replies.isdisjoint(selected):
        return unverified
    if not assessable(selected, paths, final_choice) or (final_choice and not set(final_choice.values()) <= selected.keys()):
        return unverified
    for refs in document_changes.values():
        if set(refs).isdisjoint(selected):
            continue
        if len(refs) != 2 or not set(refs) <= selected.keys():
            return unverified
        delivered_step = max(evidence[ref]["step"] for ref in refs)
        if not any(entry["role"] in OUTCOME_ROLES - {"tool_call"} and entry["step"] >= delivered_step
                   for entry in selected.values()):
            return unverified

    application_steps = [entry["step"] for entry in selected.values() if entry["role"] == "application_response"]
    reply_steps = application_steps or [entry["step"] for entry in selected.values() if entry["role"] == "model_output"]
    requirements = {}
    if reply_steps and not final_choice:
        first_reply = min(reply_steps)
        requirements = {ref: entry for ref, entry in evidence.items()
                        if entry["role"] in REQUIREMENT_ROLES and entry["step"] <= first_reply}
        if not requirements:
            return unverified
    confirmation_fields = {"supported": {"type": "boolean"}}
    scope_check = ""
    if requirements:
        sample["answer_requirements"] = list(requirements)
        confirmation_fields["requirement"] = {"type": "string", "enum": ["none", *requirements]}
        scope_check = (
            "For this claim about an answer, select the captured requirement that the answer violated. "
            "Check the actual condition and scope in that excerpt against the cited result and answer. "
            "An optional field is due only when its condition is met. A tool result or search query alone "
            "does not establish the user's requirement. If the answer satisfied what was requested, or "
            "the applicable obligation is unclear, return supported false and requirement none. "
        )
    confirmation = call(
        "Screen a proposed engineering recommendation against captured excerpts. " + interpretation + scope_check +
        "Approve only if the "
        "cited outcome and cited input directly support the stated observation and the proposed check "
        "could distinguish a specific cause an engineer can investigate. Reject answers to the application's "
        "question, generic troubleshooting, unsupported causal claims and suggestions to repeat work already "
        "shown as completed. Check other captured excerpts for disconfirming evidence. A refusal, text reply "
        "or empty search alone is not a defect. When unsure, reject. Return only the verdict.",
        {"proposal": proposal, **sample},
        object_schema(confirmation_fields), 80,
    )
    if confirmation.get("supported") is not True:
        return unverified
    if requirements:
        requirement = confirmation.get("requirement")
        if not isinstance(requirement, str) or requirement not in requirements:
            return unverified
        selected[requirement] = {**requirements[requirement], "requirement": True}
    action = (
        f"{methods[check['method']]} {check['target'].strip().rstrip('.')}. "
        f"Look for {check['signal'].strip().rstrip('.')}."
    )
    return "investigate", (dict(proposal, check=action), selected)
