"""Exercise the background and interactive paths without an external model."""

from copy import deepcopy
from html import escape
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from urllib.parse import urlsplit

sys.path.insert(
    0, str(Path(__file__).resolve().parents[1] / "integrations/ambient/src")
)
from a2context_ambient.analyst import Analyst, AnalystError, finding_observation, object_schema
from a2context_ambient.answer_arithmetic import check as check_answer_arithmetic
from a2context_ambient.continuation import after_tool, delivery_kind
from a2context_ambient.diagnosis import assessable, candidate, final_tool_choice, receipts, source_attribution
from a2context_ambient.entity_reference import inspect as inspect_entity_reference
from a2context_ambient.retrieval_probe import compare, request_context
from a2context_ambient.source_gap import select as select_source_gap
from a2context_ambient.tool_binding import review as review_tool_binding


def tool_exchange():
    def call(span, start, end, **fields):
        return (
            dict(
                id=span,
                span_id=span,
                context=[],
                decisions=[],
                tool_results=[],
                started_at=f"2026-01-01T00:00:00.{start:09}Z",
                ended_at=f"2026-01-01T00:00:00.{end:09}Z",
            )
            | fields
        )

    result = {"count": 4, "diagnostic": "detail"}
    execution_source = {"span_id": "execute", "field": "gen_ai.tool.call.result"}
    received_source = {
        "span_id": "reply",
        "field": "gen_ai.input.messages",
        "message_index": 3,
    }
    definition = json.dumps({"name": "lookup", "description": "Read a value by its ID"})
    return {
        "calls": [
            call(
                "propose",
                1,
                2,
                decisions=[
                    {
                        "kind": "tool_call",
                        "label": "lookup",
                        "tool_call_id": "x",
                        "outcome": {"id": "A"},
                        "evidence": {"span_id": "propose", "field": "gen_ai.output.messages"},
                    }
                ],
            ),
            call(
                "execute",
                3,
                4,
                decisions=[
                    {
                        "kind": "tool_execution",
                        "label": "lookup",
                        "outcome": result,
                        "evidence": execution_source,
                    }
                ],
                tool_results=[
                    {
                        "tool_call_id": "x",
                        "outcome": result,
                        "evidence": execution_source,
                    }
                ],
            ),
            call(
                "reply",
                5,
                6,
                context=[
                    {
                        "id": "input:1:0",
                        "kind": "text",
                        "role": "user",
                        "availability": "included",
                        "text": "How many?",
                        "evidence": {"span_id": "reply", "field": "gen_ai.input.messages", "message_index": 1},
                    },
                    {
                        "kind": "tool_definition",
                        "text": definition,
                        "evidence": {"span_id": "reply", "part_index": 0},
                    },
                ],
                decisions=[
                    {
                        "kind": "model_output",
                        "outcome": "I'll look it up.",
                        "evidence": {
                            "span_id": "reply",
                            "field": "gen_ai.output.messages",
                        },
                    }
                ],
                tool_results=[
                    {
                        "tool_call_id": "x",
                        "outcome": {"count": 4},
                        "evidence": received_source,
                    }
                ],
            ),
        ]
    }


class AnalystTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.config = SimpleNamespace(
            sidecar=urlsplit("http://localhost:8040"),
            endpoint=urlsplit("http://localhost:8041/model"),
            model=["test"],
            ambient_state=Path(directory.name) / "state.sqlite",
            daily_calls=8,
        )
        self.analyst = Analyst(self.config)
        self.index = {
            "T1": {"kind": "conversation sample", "trace": "a"},
            "T2": {"kind": "conversation sample", "trace": "b"},
        }
        self.workflows = ["example"]
        self.reads = []
        self.epoch = "before"
        self.activity = []
        self.add_activity("a")

        def read(route, **filters):
            if route == "workflows":
                return {"workflows": self.workflows}
            if route == "trace-activity":
                after = filters["after"] if filters["epoch"] == self.epoch else 0
                return {"epoch": self.epoch, "rows": [r for r in self.activity if r["revision"] > after][:32]}
            if route == "search-results":
                return {"empty": 0, "unknown": 0, "nonempty": 0}
            self.reads.append(filters["id"])
            current = next(row for row in reversed(self.activity) if row["trace"] == filters["id"])
            return {"trace": tool_exchange(), "revision": current["revision"]}

        self.analyst.read = read
        self.analyst.inventory = lambda workflow: self.index
        self.inspected = []

        def inspect(entry):
            self.inspected.append(entry["trace"])
            return entry

        self.analyst.inspect = inspect
        self.citation = "T2"
        self.proposal = {"status": "quiet", "title": "", "observation": "", "check": "", "question": "", "support": []}
        self.supported = False
        self.messages = []

        def complete(endpoint, method, path, body, key):
            data = json.loads(body["messages"][1]["content"])
            self.messages.append(data)
            if "captured_evidence" in data:
                value = {"supported": self.supported} if "proposal" in data else self.proposal
                if candidates := data.get("answer_requirements"):
                    value["requirement"] = candidates[0] if self.supported else "none"
                return {"choices": [{"message": {"content": json.dumps(value)}}]}
            value = (
                {
                    "inspect": ["T2" if "T2" in data["available"] else "T1"],
                    "investigation": "What did the sampled call receive?",
                }
                if "available" in data
                else {
                    "status": "quiet",
                    "title": "Routine activity",
                    "body": "The sampled call completed.",
                    "citations": [self.citation],
                    "questions": ["What context reached the tool?"],
                }
            )
            return {"choices": [{"message": {"content": json.dumps(value)}}]}

        self.service = patch("a2context_ambient.analyst.exchange", side_effect=complete)
        self.service.start()
        self.addCleanup(self.service.stop)

    def add_activity(self, trace):
        self.activity.append(dict(trace=trace, workflow="example", revision=len(self.activity) + 1, seen=1))

    def test_source_gap_publishes_once_with_exact_evidence_and_no_replay(self):
        self.config.source_gap = {"workflow": "example", "endpoint": "http://localhost:8070/source", "version": "v1"}
        task = "Which depot handled shipment 142?"
        reply = "The depot for shipment 142 is unavailable."
        body = json.dumps({"messages": [{"role": "user", "content": task}]})
        task_evidence = {"span_id": "app", "field": "a2context.application.task"}
        reply_evidence = {"span_id": "app", "field": "a2context.application.response"}
        request_evidence = {"span_id": "call", "field": "a2context.request.body"}
        boundary = {"task": {"text": task, "evidence": task_evidence},
                    "response": {"text": reply, "evidence": reply_evidence}}
        read = self.analyst.read

        def receipts(route, **filters):
            value = read(route, **filters)
            if route == "trace":
                value["workflow_boundary"] = boundary
                if filters.get("request_receipts") == "true":
                    value["request_receipts"] = [{"call": "call", "request": {"body": body, "evidence": request_evidence}}]
            return value

        self.analyst.read = receipts
        record = {"id": "shipments/142", "name": "142", "text": '{"number":142,"depot":"Dublin"}'}

        def exchange(endpoint, method, path, payload, key=None, **limits):
            if path == "/source":
                self.assertEqual(payload, {"workflow": "example", "trace": "a", "version": "v1",
                                           "task": task, "limit": 5})
                return {"request": payload, "version": "v1", "records": [record]}
            model_input = json.loads(payload["messages"][1]["content"])
            self.assertNotIn("tools", payload)
            if "reply_excerpts" in model_input:
                self.assertEqual(set(model_input),
                                 {"original_task", "delivered_reply", "record_name", "record_fields", "reply_excerpts"})
                self.assertEqual(model_input["reply_excerpts"], {"1": reply})
                answer = {"field": "depot", "reply_status": "missing_or_incorrect", "excerpt": "1"}
            else:
                self.assertEqual(set(model_input), {"original_task", "delivered_reply", "approved_records"})
                answer = {"record": "1", "field": "depot"}
            return {"choices": [{"message": {"content": json.dumps(answer)}}]}

        with patch("a2context_ambient.analyst.exchange", side_effect=exchange) as service:
            self.assertTrue(self.analyst.tick())
            self.assertFalse(self.analyst.tick())
            self.assertEqual(service.call_count, 3)
        brief, = self.analyst.view("example")["briefs"]
        evidence, = brief["evidence"]
        self.assertEqual(evidence["record"]["value"], "Dublin")
        self.assertEqual(evidence["requests"], [request_evidence])
        self.assertEqual([row["location"] for row in evidence["excerpts"]], [task_evidence, reply_evidence])
        self.assertEqual(evidence["excerpts"][1]["excerpt"], reply)
        self.assertEqual(self.reads, ["a"])
        self.assertEqual(self.analyst.view("example")["calls_today"], 2)

    def test_source_gap_withholds_when_delivery_field_or_reply_evidence_does_not_support_it(self):
        request = {"task": "What is the refund on order 381?", "version": "v1", "limit": 5}
        reply = "The refund amount for order 381 is unavailable. The refund for order 382 was $1."
        record = {"id": "381", "name": "381", "text": '{"order":381,"refund":10}'}
        adapter = {"request": request, "version": "v1", "records": [record]}

        def model(*_):
            return {"record": "1", "field": "refund"}

        for text in (record["text"], '{ "refund" : 10, "order" : 381 }'):
            self.assertIsNone(select_source_gap(request, adapter, reply, [text], model))
        for field, status, excerpt in (("refund", "missing_or_incorrect", "3"),
                                       ("order", "missing_or_incorrect", "2"),
                                       ("refund", "answered", "2")):
            def disagree(prompt, data, schema, tokens):
                if "approved_records" in data:
                    return model()
                self.assertNotIn("The refund for order 382 was $1.", data["reply_excerpts"].values())
                return {"field": field, "reply_status": status, "excerpt": excerpt}
            self.assertIsNone(select_source_gap(request, adapter, reply, [], disagree))
        self.assertIsNone(select_source_gap(request, {**adapter, "version": "v2"}, reply, [], model))

    def test_source_gap_lets_the_proposer_choose_a_record_with_citable_reply_evidence(self):
        request = {"task": "What are the refunds for orders 381 and 382?", "version": "v1", "limit": 5}
        reply = "Order 382: Unknown"
        records = [{"id": str(n), "name": str(n), "text": json.dumps({"order": n, "refund": 10})}
                   for n in (381, 382)]
        adapter = {"request": request, "version": "v1", "records": records}

        def model(prompt, data, schema, tokens):
            if "approved_records" in data:
                self.assertEqual(list(data["approved_records"].values()), [{"name": "382", "fields": {
                    "order": 382, "refund": 10,
                }}])
                return {"record": "1", "field": "refund"}
            return {"field": "refund", "reply_status": "missing_or_incorrect", "excerpt": "1"}

        self.assertEqual(select_source_gap(request, adapter, reply, [], model),
                         (records[1], "refund", 10, reply))

    def test_model_choice_idle_restart_and_new_activity(self):
        self.analyst.tick()
        self.analyst.tick()
        self.assertEqual(self.reads, ["a"])
        saved = Analyst(self.config)
        saved.read = self.analyst.read
        self.assertFalse(saved.tick())
        view = saved.view("example")
        self.assertEqual(view["calls_today"], 1)
        self.assertEqual(view["briefs"][0]["evidence"][0]["trace"], "a")
        self.assertEqual(saved.view("elsewhere")["briefs"], [])
        self.add_activity("later")
        self.analyst.tick()
        self.assertEqual(self.reads, ["a", "later"])
        self.epoch = "replacement"
        self.activity.clear()
        self.analyst.tick()
        self.assertEqual(self.analyst.view("example")["briefs"], [])

    def test_handoff_links_projection_with_nanosecond_timestamps(self):
        trace = tool_exchange()
        handoff = after_tool(trace)
        self.assertEqual(handoff["delivery"], "matching_fields")
        self.assertEqual(handoff["received"]["outcome"], {"count": 4})
        self.assertEqual(handoff["execution"]["span_id"], "execute")
        trace["calls"][-1]["tool_results"][0]["outcome"]["count"] = 5
        self.assertIsNone(after_tool(trace))

    def test_handoff_links_equivalent_json_without_relabeling_tool_text_as_user(self):
        trace = tool_exchange()
        _, execute, reply = trace["calls"]
        tool_blocks = [{"type":"text","text":"Error: missing table","annotations":None}]
        executed = json.dumps(tool_blocks)
        execute["decisions"][0]["outcome"] = executed
        execute["tool_results"][0]["outcome"] = executed
        reply["tool_results"][0]["outcome"] = tool_blocks
        reply["context"].append({
            "kind":"tool_call_response","role":"user","text":json.dumps({"result":tool_blocks}),
            "evidence":reply["tool_results"][0]["evidence"],"availability":"included",
        })
        entries, (path,) = receipts(trace, None)
        self.assertEqual(path["delivery"], "equivalent_json")
        self.assertEqual(entries[path["received"]]["copied_from_execution"], "execute")
        self.assertFalse(any(e["role"]=="user" and "Error:" in e["excerpt"] for e in entries.values()))
        handoff = after_tool(trace)
        self.assertEqual(handoff["delivery"], "equivalent_json")
        self.assertEqual(handoff["user"], reply["context"][0])
        analyst = Analyst(self.config)
        analyst.read = lambda route, **filters: {"trace":trace}
        sample = analyst.inspect({"kind":"conversation sample","trace":"sample"})
        self.assertEqual(sample["calls"][-1]["question"], [
            {"role":"user","text":reply["context"][0]["text"]}
        ])
        self.assertEqual(sample["tool_handoff"]["delivery"], "equivalent_json")

    def test_json_delivery_withholds_changed_or_ambiguous_values(self):
        self.assertEqual(delivery_kind('[{"count": 4}]', [{"count":4}]), "equivalent_json")
        self.assertEqual(delivery_kind('[{"count": 4}]', '[{"count": 4}]'), "exact")
        for source, delivered in (
            ('[{"count":4}]', [{"count":5}]),
            ('[{"count":3,"count":4}]', [{"count":4}]),
            ('[{"ratio":0.10000000000000001}]', [{"ratio":0.1}]),
            ('[{"ratio":NaN}]', [{"ratio":0}]),
            ('[true]', [1]),
            ('[1, 2]', [2, 1]),
        ):
            with self.subTest(source=source, delivered=delivered):
                self.assertIsNone(delivery_kind(source, delivered))

    def test_diagnosis_separates_retry_from_old_result_in_conversation_history(self):
        trace = tool_exchange()
        reader = trace["calls"][-1]
        later = deepcopy(reader)
        later.update(id="later", span_id="later", started_at="2026-01-01T00:00:01Z")
        for result in later["tool_results"]:
            result["evidence"]["span_id"] = "later"
        retry = deepcopy(trace["calls"][0]["decisions"][0])
        retry.update(tool_call_id="y", evidence={"span_id": "reply", "field": "gen_ai.output.messages"})
        reader["decisions"].append(retry)
        trace["calls"].append(later)
        evidence, (new, previous) = receipts(trace, None)
        self.assertEqual(evidence[new["proposal"]]["call"], "reply")
        self.assertNotIn("execution", new)
        self.assertEqual(evidence[previous["execution"]]["call"], "execute")
        self.assertEqual(evidence[previous["received"]]["call"], "reply")
        self.assertEqual(previous["delivery"], "matching_fields")
        self.assertEqual(previous["next_output"], new["proposal"])

    def test_diagnosis_never_links_a_reused_id_or_an_early_execution(self):
        for bad_link in ("reused", "early"):
            with self.subTest(bad_link=bad_link):
                trace = tool_exchange()
                if bad_link == "reused":
                    trace["calls"][-1]["decisions"].append(trace["calls"][0]["decisions"][0])
                    self.assertEqual(receipts(trace, None)[1], [])
                else:
                    trace["calls"][1]["started_at"] = trace["calls"][0]["started_at"]
                    _, (path,) = receipts(trace, None)
                    self.assertNotIn("execution", path)
                    self.assertNotIn("delivery", path)

    def test_no_handoff_from_a_recovered_or_cross_conversation_run(self):
        for case in ("later_tool", "cross_conversation", "reused_id"):
            with self.subTest(case=case):
                trace = tool_exchange()
                if case == "later_tool":
                    retry = deepcopy(trace["calls"][1])
                    retry.update(id="retry", started_at="2026-01-01T00:00:01Z")
                    trace["calls"].append(retry)
                elif case == "cross_conversation":
                    trace["span_conversations"] = {
                        "propose": "one",
                        "execute": "one",
                        "reply": "two",
                    }
                else:
                    trace["calls"][0]["decisions"] *= 2
                self.assertIsNone(after_tool(trace))

    def test_model_and_evidence_receive_the_exact_handoff(self):
        analyst = Analyst(self.config)
        analyst.read = lambda route, **filters: {"trace": tool_exchange()}
        result = analyst.inspect({"kind": "conversation sample", "trace": "sample"})
        handoff = result["tool_handoff"]
        self.assertEqual(handoff["result_in_model_input"], '{"count": 4}')
        self.assertEqual(handoff["execution"]["span_id"], "execute")
        self.assertEqual(handoff["received"]["span_id"], "reply")
        self.assertEqual(handoff["recorded_reply"], "I'll look it up.")

    def test_retrieval_input_keeps_source_and_request_coordinates(self):
        retrieved = {
            "id": "retrieve",
            "context": [],
            "decisions": [],
            "retrieval": {
                "documents": [
                    {
                        "id": "doc:0",
                        "text": "The shipment was collected on Monday.",
                        "availability": "included",
                        "document_identity": {"id": "shipment"},
                    },
                    {
                        "id": "doc:1",
                        "text": "An unavailable source",
                        "availability": "redacted",
                    },
                ]
            },
        }
        answer = {
            "id": "reply",
            "decisions": [{"kind": "model_output", "outcome": "I cannot tell when."}],
            "tool_results": [],
            "context": [{"id": "in:0", "kind": "document", "availability": "included",
                         "text": "The shipment was collected on Tuesday."}],
        }
        trace = {"calls": [retrieved, answer]}
        receipt = {
            "request_evidence": {"span_id": "reply", "field": "a2context.request.body"},
            "sources": [
                {
                    "retrieval_call": "retrieve",
                    "item": key,
                    "origin": {"span_id": "retrieve", "field": key},
                    "location": {
                        "status": "unique",
                        "pointer": "/messages/1/content",
                        "bytes": [8, 45],
                    },
                }
                for key in ("doc:0", "doc:1")
            ],
            "delivered_documents": [{
                "document_identity": "shipment", "retrieval_call": "retrieve", "retrieval_item": "doc:0",
                "retrieval_evidence": {"span_id": "retrieve", "field": "doc:0"},
                "received_item": "in:0", "received_evidence": {"span_id": "reply", "field": "in:0"},
                "request_location": {"status": "unique", "pointer": "/messages/1/content", "bytes": [8, 46]},
                "text_matches": False,
            }],
        }
        analyst = Analyst(self.config)
        with patch.object(
            analyst,
            "read",
            side_effect=[
                {"trace": trace},
                {"retrieval_evidence": receipt},
            ],
        ) as reader:
            result = analyst.inspect(
                {"kind": "conversation sample", "trace": "example"}
            )
        reader.assert_called_with("trace", id="example", call="reply")
        grounding = result["retrieval_input"]
        (passage,) = grounding["passages"]
        self.assertEqual(passage["id"], "shipment")
        self.assertEqual(passage["location"]["bytes"], [8, 45])
        self.assertEqual(grounding["request_evidence"]["span_id"], "reply")
        self.assertEqual(passage["origin"]["span_id"], "retrieve")
        (delivery,) = grounding["delivery_changes"]
        self.assertEqual(delivery["received_text"], "The shipment was collected on Tuesday.")
        self.assertEqual(delivery["request_location"]["bytes"], [8, 46])
        self.assertEqual(delivery["retrieved_text"], "The shipment was collected on Monday.")

        retrieved["tool_results"] = []
        retrieved["retrieval"]["documents"][0]["text"] = "é" * 500 + "A signature is required."
        answer["context"][0]["text"] = "é" * 500
        receipt["sources"][0]["location"] = {"status": "no_literal_match"}
        delivery = receipt["delivered_documents"][0]
        delivery["request_location"]["bytes"] = [8, 1008]
        delivery["change"] = {
            "retrieved": {"bytes": [1000, 1024], "excerpt": "A signature is required.", "truncated": False},
            "request": {"bytes": [1008, 1008], "excerpt": "", "truncated": False},
        }
        grounding = analyst.retrieval_input("example", trace, "reply", read=lambda *_args, **_kwargs: {
            "retrieval_evidence": receipt,
        })
        self.assertEqual(grounding["delivery_changes"], [delivery])
        entries, paths = receipts(trace, grounding)
        before, sent = entries.values()
        self.assertEqual(before["excerpt"], "A signature is required.")
        self.assertEqual(before["document_bytes"], [1000, 1024])
        self.assertEqual(sent["excerpt"], "")
        self.assertEqual(sent["request_location"]["bytes"], [1008, 1008])
        self.assertFalse(assessable(entries, paths))

    def test_retrieval_excerpt_preserves_qualifying_text_and_its_two_locations(self):
        qualification = "The enhanced requirement only applies at Level AAA's conformance threshold."
        content = "café " * 100 + qualification + " café" * 100
        start = 17
        origin = {"span_id": "retrieve", "field": "doc:0"}
        trace = {"calls": [
            {"id": "retrieve", "context": [], "decisions": [], "tool_results": [],
             "retrieval": {"documents": [{"id": "doc:0", "text": content, "availability": "included"}]}},
            {"id": "reply", "context": [], "tool_results": [],
             "decisions": [{"kind": "model_output", "outcome": "I could not find it."}]},
        ]}
        receipt = {"request_evidence": {"span_id": "reply", "field": "a2context.request.body"},
                   "sources": [{"retrieval_call": "retrieve", "item": "doc:0", "origin": origin,
                                "location": {"status": "unique", "pointer": "/messages/0/content",
                                             "bytes": [start, start + len(content.encode())]}}]}
        retrieval = self.analyst.retrieval_input(
            "example", trace, None, read=lambda *_args, **_kwargs: {"retrieval_evidence": receipt}
        )
        (passage,) = retrieval["passages"]
        self.assertEqual(passage["excerpt"], content[:700])
        self.assertEqual(passage["location"]["bytes"], [start, start + len(content[:700].encode())])
        entries, _ = receipts(trace, retrieval)
        (entry,) = entries.values()
        self.assertEqual(entry["excerpt"], content[:700])
        self.assertIn(qualification, entry["excerpt"])
        self.assertEqual(entry["location"], receipt["request_evidence"])
        self.assertEqual(entry["source_origin"], origin)
        self.assertEqual(entry["request_location"]["bytes"], [start, start + len(content[:700].encode())])

        for status, encoded in (("json_content_match", json.dumps(content)), ("html_entity_match", escape(content))):
            with self.subTest(status=status):
                location = receipt["sources"][0]["location"]
                location.update(status=status, bytes=[start, start + len(encoded.encode())])
                retrieval = self.analyst.retrieval_input(
                    "example", trace, None, read=lambda *_args, **_kwargs: {"retrieval_evidence": receipt}
                )
                entries, _ = receipts(trace, retrieval)
                (entry,) = entries.values()
                self.assertEqual(entry["excerpt"], content[:700])
                self.assertTrue(entry["truncated"])
                self.assertEqual(entry["request_location"], location)
                self.assertEqual(entry["source_origin"], origin)

    def test_entity_reference_requires_bound_reply_and_current_mismatched_record(self):
        run = tool_exchange()
        sender, execution, final = run["calls"]
        for call in (sender, final):
            call["context"] = [{
                "id": "task", "kind": "text", "role": "user", "availability": "included",
                "text": "Show the count for Café Atlas.",
                "evidence": {"span_id": call["id"], "field": "gen_ai.input.messages", "message_index": 0},
            }]
        final["tool_results"][0]["outcome"] = execution["tool_results"][0]["outcome"]
        final["decisions"][0]["outcome"] = "Café Atlas has 4 records."
        config = {"workflow": "atlas", "lookup_tool": "find_name", "version": "v2"}
        sources = [{"call": sender["id"], "task": sender["context"][0]["text"], "description": "",
                    "task_pointer": "/messages/0/content", "tool_pointer": "/tools/1/function",
                    "evidence": {"span_id": sender["id"], "field": "a2context.request.body"}}]
        requests = []

        def lookup(request):
            requests.append(request)
            return {"request": request, "version": "v2", "status": "matched",
                    "identifier": "B", "canonical_observed": "A", "source": "catalog/B"}

        def inspect(adapter, entity="Café Atlas"):
            return inspect_entity_reference(
                run, "trace", config, sources, lambda *_: {"target": "C1", "entity": entity},
                lambda fields: fields, adapter,
            )

        result = inspect(lookup)
        self.assertEqual(result["reference"]["expected"], "B")
        self.assertEqual(result["entity_bytes"], [19, 30])
        self.assertEqual(result["quote"], "4")
        self.assertEqual(requests[0]["argument"], "/id")
        self.assertIsNone(inspect(lambda request: {**lookup(request), "version": "old"}))
        self.assertIsNone(inspect(lambda request: {**lookup(request), "identifier": "A"}))
        self.assertIsNone(inspect(lambda request: {**lookup(request), "request": {}}))
        self.assertIsNone(inspect(lambda request: self.fail("unbound phrase reached the adapter"), "Outside"))
        final["decisions"][0]["outcome"] = "I couldn't confirm the count."
        self.assertIsNone(inspect(lambda request: self.fail("a discarded result reached the adapter")))

    def test_retrieval_probe_requires_exact_captured_positions(self):
        retrieval = {
            "id": "search",
            "context": [
                {"id": "query", "kind": "retrieval_query", "text": "How many items?"}
            ],
            "retrieval": {
                "documents": [
                    {
                        "id": "doc",
                        "text": "The record contains ten items.",
                        "document_identity": {"id": "listed"},
                        "availability": "included",
                    }
                ],
                "reported_count": {"value": 1},
            },
        }
        reply = {
            "id": "reply",
            "decisions": [
                {"kind": "model_output", "outcome": "ABSTAIN", "evidence": {}}
            ],
        }
        trace = {"calls": [retrieval, reply]}
        receipt = {
            "request_evidence": {"span_id": "reply"},
            "sources": [
                {
                    "item": key,
                    "retrieval_call": "search",
                    "location": {"status": "unique"},
                }
                for key in ["query", "doc"]
            ],
        }

        def read(_, **params):
            return {"trace": trace, "retrieval_evidence": receipt}

        result = request_context(read, "sample", "ABSTAIN")
        self.assertEqual(result["question"], "How many items?")
        self.assertEqual(result["original"][0]["id"], "listed")
        receipt["sources"][1]["location"]["status"] = "no_literal_match"
        self.assertIsNone(request_context(read, "sample", "ABSTAIN"))

    def test_retrieval_probe_verifies_rank_bytes_and_exact_answer(self):
        source = "Café stock has twelve jars remaining in the main store."
        rows = [{"id": str(i), "text": "No stock count."} for i in range(1, 6)]
        rows.append({"id": "stock", "text": source})
        captured = {
            "question": "How many jars?",
            "original": [{"id": "misc", "text": "No stock count."}],
        }
        occurrence = {
            "id": 2,
            "quote": "stock has twelve jars remaining in the main store.",
            "answer_span": "twelve jars",
        }
        result = compare(captured, rows, lambda *args: occurrence)
        a, b = result["bytes"]
        self.assertEqual(source.encode()[a:b].decode(), occurrence["quote"])
        self.assertEqual(result["rank"], 6)
        occurrence["answer_span"] = "eleven jars"
        self.assertIsNone(compare(captured, rows, lambda *args: occurrence))

    def test_retrieval_probe_checks_new_passages_after_reranking(self):
        sent = [{"id": "stock", "text": "The store keeps jars by the counter."},
                {"id": "shipping", "text": "The supplier delivers on Fridays."}]
        earlier = {"id": "arrival", "text": "Café stock has twelve jars remaining in the main store."}
        captured = {"question": "How many jars?", "original": sent}
        rows = [sent[1], {"id": "new-label", "text": sent[0]["text"]}, earlier, sent[0]]
        model = unittest.mock.Mock(return_value={
            "id": 3, "quote": earlier["text"], "answer_span": "twelve jars",
        })
        result = compare(captured, rows, model)
        self.assertEqual(result["id"], earlier["id"])
        self.assertEqual(result["rank"], 3)
        model.reset_mock()
        self.assertIsNone(compare(captured, [rows[0], rows[1], rows[3]], model))
        model.assert_not_called()

    def test_measurement_identifies_the_changed_input(self):
        fact, renderer = finding_observation(
            {
                "kind": "render_omission",
                "evidence": {
                    "detail": {
                        "pointer": "/instructions",
                        "control": "/messages/0/content",
                        "renderer": "fixture",
                        "request": {"field": "a2context.request.body"},
                    }
                },
            }
        )
        self.assertIn("/instructions", fact)
        self.assertIn("/messages/0/content", fact)
        self.assertNotIn("a2context.request.body", fact)
        self.assertEqual(renderer, "fixture")

    def test_unread_citation_never_published(self):
        self.citation = "T1"
        with self.assertRaises(AnalystError):
            self.analyst.answer("example", "What was captured?")
        self.assertEqual(self.analyst.view("example")["briefs"], [])

    def test_background_requires_an_outcome_and_input_and_checks_the_claim(self):
        self.proposal = {
            "status": "investigate", "title": "Check why the lookup stopped",
            "observation": "The model received a count and said it would look it up.",
            "check": {"method": "replay", "target": "the final request",
                      "signal": "a structured tool call after the result"},
            "question": "Which tool result reached the final call?", "support": ["E1", "E2"],
        }
        self.analyst.tick()
        rejected = self.analyst.view("example")["briefs"][0]
        self.assertEqual(rejected["status"], "quiet")
        self.assertEqual(rejected["assessment"], "unverified_recommendation")
        self.assertEqual(len(self.messages), 2)
        self.supported = True
        self.add_activity("new")
        self.analyst.tick()
        brief = self.analyst.view("example")["briefs"][0]
        self.assertEqual(brief["status"], "investigate")
        self.assertEqual(brief["body"], "Replay the final request. Look for a structured tool call after the result.")
        (evidence,) = brief["evidence"]
        self.assertEqual(evidence["trace"], "new")
        reply, result, requirement = evidence["excerpts"]
        self.assertEqual(reply["location"]["field"], "gen_ai.output.messages")
        self.assertEqual(result["location"]["message_index"], 3)
        self.assertEqual(requirement["excerpt"], "How many?")
        self.assertTrue(requirement["requirement"])
        self.proposal["support"] = ["E1", "E1"]
        self.add_activity("bad-references")
        self.analyst.tick()
        view = self.analyst.view("example")
        self.assertEqual(view["briefs"][0]["status"], "investigate")
        self.assertEqual(view["trace_work"]["unverified_recommendation"], 2)
        self.assertEqual(len(self.messages), 5)
        self.add_activity("new")
        self.analyst.tick()
        self.assertEqual(self.analyst.view("example")["briefs"][0]["status"], "quiet")

    def test_answer_claim_requires_a_confirmed_earlier_obligation(self):
        evidence = {
            "E1": {"role": "model_output", "excerpt": "Four units", "step": 2},
            "E2": {"role": "received_tool_result", "excerpt": "Four units", "step": 2},
            "E3": {"role": "retrieval_query", "excerpt": "Display four units", "step": 1},
            "E4": {"role": "user", "excerpt": "Now include the time", "step": 3},
        }
        proposal = {"status": "investigate", "title": "Timestamp missing",
                    "observation": "The answer has a count without a timestamp.",
                    "question": "Should this include a timestamp?",
                    "check": {"method": "inspect", "target": "the report", "signal": "the time field"},
                    "support": ["E1", "E3"]}
        confirmation = {"supported": True, "requirement": "E4"}
        samples = []

        def complete(_instruction, sample, _schema, _tokens):
            samples.append(dict(sample))
            return confirmation if "proposal" in sample else proposal

        self.assertEqual(candidate(complete, object_schema, evidence, []), ("unverified_recommendation", None))
        self.assertEqual(len(samples), 1)
        evidence["E5"] = {"role": "user", "excerpt": "Include the time for this report.", "step": 2}
        self.assertEqual(candidate(complete, object_schema, evidence, []), ("unverified_recommendation", None))
        self.assertEqual(samples[-1]["answer_requirements"], ["E5"])
        confirmation["requirement"] = "E5"
        status, (_, cited) = candidate(complete, object_schema, evidence, [])
        self.assertEqual(status, "investigate")
        self.assertTrue(cited["E5"]["requirement"])
        self.assertNotIn("requirement", evidence["E5"])

    def test_sdk_output_keeps_assistant_text_and_its_exact_output_path(self):
        run = tool_exchange()
        call = run["calls"][-1]
        call["decisions"] = [{"kind": "model_output", "evidence": {"span_id": "reply", "field": "output.value"},
            "outcome": [{"object": "response", "output": [
                {"type": "reasoning", "summary": ["Internal metadata"]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Four units"}]},
            ]}]}]
        entries, _ = receipts(run, None)
        reply, = [entry for entry in entries.values() if entry["role"] == "model_output"]
        self.assertEqual(reply["excerpt"], "Four units")
        self.assertEqual(reply["location"]["field"], "output.value#/0/output/1/content/0/text")
        call["decisions"][0]["outcome"][0]["output"].pop()
        entries, _ = receipts(run, None)
        self.assertFalse(any(entry["role"] == "model_output" for entry in entries.values()))

    def test_delivered_percentage_uses_the_exact_tool_receipt(self):
        run = tool_exchange()
        execution, reply = run["calls"][-2:]
        tool = execution["tool_results"][0]
        tool["outcome"] = "Region,Submitted,Accepted\nNorth,80,51\nSouth,200,80"
        reply["completed_choice"] = {"reason": "stop"}
        receipt = {"call": "reply", "execution": "execute", "invocation": tool["tool_call_id"],
                   "tool": "query", "execution_evidence": tool["evidence"], "received": {"pointer": "/messages/3/content"},
                   "request_evidence": {"span_id": "reply", "field": "a2context.request.body"}}
        response = {"evidence": {"span_id": "root", "field": "a2context.application.response"}}
        snapshot = {"workflow_boundary": {"response": response}, "native_tool_results": [receipt]}

        def assess(formula):
            answer = f"Café audit. {formula}"
            reply["decisions"][0]["outcome"] = answer
            response["text"] = "Report prêt.\n" + answer
            return check_answer_arithmetic("trace", run, snapshot)

        formula = "51 / 80 × 100 = 65%"
        result = assess(formula)
        self.assertEqual(result["status"], "investigate")
        answer, received = result["evidence"][0]["excerpts"]
        start, end = answer["excerpt_bytes"]
        self.assertEqual(response["text"].encode()[start:end].decode(), formula)
        self.assertEqual(received["request_location"]["pointer"], "/messages/3/content")
        self.assertIsNone(assess(r"\frac{51}{80} \times 100 \approx 63.75\%"))
        self.assertIsNone(assess("51 / 80 × 100 ≈ 64%"))
        self.assertIsNone(assess("51 / 200 × 100 = 35%"))
        self.assertIsNone(assess("Wrong calculation: " + formula))
        tool["outcome"] += "\nWest,80,51"
        self.assertIsNone(assess(formula))
        tool["outcome"] = "Region,Submitted,Accepted\nNorth,80,51"
        snapshot["native_tool_results"].clear()
        self.assertIsNone(assess(formula))
        snapshot["native_tool_results"].append(receipt)
        reply["prompt_processing"] = {"rendered_tokens": 2000, "processed_tokens": 1000}
        self.assertIsNone(assess(formula))

    def test_background_cites_the_explicit_application_response(self):
        original = self.analyst.read
        task = {"text": "How many units are in the original request?", "evidence": {
            "span_id": "root", "field": "a2context.application.task",
        }}
        response = {"text": "There are five units.", "evidence": {
            "span_id": "root", "field": "a2context.application.response",
        }}

        def read(route, **filters):
            payload = original(route, **filters)
            if route == "trace" and filters.get("workflow_boundary") == "true":
                payload["workflow_boundary"] = {"task": task, "response": response}
            return payload

        self.analyst.read = read
        self.proposal = {
            "status": "investigate", "title": "Check the delivered count",
            "observation": "The tool reported four units and the application returned five.",
            "check": {"method": "inspect", "target": "the response formatter",
                      "signal": "where it sets the count"},
            "question": "Where was the delivered count set?", "support": ["A1", "E2"],
        }
        self.supported = True
        self.analyst.tick()
        evidence = self.messages[0]["captured_evidence"]
        self.assertEqual(evidence["Q1"]["role"], "application_task")
        self.assertEqual(evidence["Q1"]["excerpt"], task["text"])
        self.assertEqual(evidence["A1"]["role"], "application_response")
        self.assertEqual(evidence["E1"]["role"], "model_output")
        self.assertIn("answer_requirements", self.messages[1])
        brief = self.analyst.view("example")["briefs"][0]
        self.assertEqual(brief["status"], "investigate")
        delivered = brief["evidence"][0]["excerpts"][0]
        self.assertEqual(delivered["location"], response["evidence"])
        self.assertEqual(delivered["excerpt"], response["text"])
        self.assertEqual(brief["evidence"][0]["excerpts"][-1]["location"], task["evidence"])

    def test_application_response_is_the_requirement_cutoff(self):
        evidence = {
            "E1": {"role": "model_output", "excerpt": "The lookup has not started.", "step": 1},
            "E2": {"role": "user", "excerpt": "Compare with the live status.", "step": 2},
            "E3": {"role": "received_tool_result", "excerpt": "Archive only", "step": 3},
            "A1": {"role": "application_response", "excerpt": "The live status is closed.", "step": 4},
        }

        def respond(_instruction, sample, _schema, _limit):
            if "proposal" in sample:
                self.assertEqual(sample["answer_requirements"], ["E2"])
                return {"supported": True, "requirement": "E2"}
            return {"status": "investigate", "title": "Check the live status claim",
                    "observation": "The application stated a live status after reading archive data.",
                    "question": "Which source supplies live status?",
                    "check": {"method": "inspect", "target": "the status lookup", "signal": "a live source"},
                    "support": ["E1", "E3", "A1"]}

        status, (_, cited) = candidate(respond, object_schema, evidence, [])
        self.assertEqual(status, "investigate")
        self.assertTrue(cited["E2"]["requirement"])

    def test_tool_investigation_requires_the_captured_application_outcome(self):
        text = "The lookup needed another attempt. " * 50 + "Café inventory shows five units."
        origin = {"span_id": "root", "field": "a2context.application.response"}
        entries, paths = receipts(tool_exchange(), None, workflow_boundary={
            "task": {"text": "How many units are in the inventory?",
                     "evidence": {"span_id": "root", "field": "a2context.application.task"}},
            "response": {"text": text, "evidence": origin},
        })
        for ref in ("A1", "A2"):
            part = entries[ref]
            start, end = part["excerpt_bytes"]
            self.assertEqual(text.encode()[start:end].decode(), part["excerpt"])
            self.assertEqual(part["location"], origin)
        self.assertIn("Café inventory shows five units.", entries["A2"]["excerpt"])
        self.assertTrue(entries["A2"]["omitted_prefix"])
        self.assertLess(entries["A1"]["excerpt_bytes"][1], entries["A2"]["excerpt_bytes"][0])

        path, = paths
        proposal = {"status": "investigate", "title": "Check the count in the application reply",
                    "observation": "The received result contains four units.",
                    "question": "Where did the application get five?",
                    "check": {"method": "inspect", "target": "the response formatter", "signal": "the count source"}}
        early = unittest.mock.Mock(return_value={**proposal, "support": ["Q1", path["execution"]]})
        self.assertEqual(candidate(early, object_schema, entries, paths), ("unverified_recommendation", None))
        self.assertEqual(early.call_count, 1)

        outcome = unittest.mock.Mock(side_effect=[
            {**proposal, "support": [path["received"], "A2"]},
            {"supported": True, "requirement": "Q1"},
        ])
        status, (_, cited) = candidate(outcome, object_schema, entries, paths)
        self.assertEqual(status, "investigate")
        self.assertEqual(cited["A2"]["excerpt_bytes"], entries["A2"]["excerpt_bytes"])

    def test_document_in_user_message_is_a_source_not_a_requirement(self):
        call = tool_exchange()["calls"][-1]
        call["context"] = [{"id": "doc", "kind": "input_document", "role": "user", "availability": "included",
                            "text": "The archive covers the previous quarter.",
                            "evidence": {"span_id": "reply", "field": "input.documents.0.document.content"}}]
        entries, paths = receipts({"calls": [call]}, None)
        response, = [ref for ref, entry in entries.items() if entry["role"] == "model_output"]
        source, = [ref for ref, entry in entries.items() if entry["role"] == "input_document"]
        propose = unittest.mock.Mock(return_value={
            "status": "investigate", "title": "Check which quarter was used", "observation": "The archive has a time limit.",
            "question": "Which quarter did the task ask for?", "support": [response, source],
            "check": {"method": "inspect", "target": "archive scope", "signal": "the requested quarter"},
        })
        self.assertEqual(candidate(propose, object_schema, entries, paths), ("unverified_recommendation", None))
        self.assertEqual(propose.call_count, 1)

    def test_two_copies_of_a_tool_error_do_not_support_a_diagnosis(self):
        duplicate = {"E1": {"role": "tool_execution", "excerpt": "No such table"},
                     "E2": {"role": "received_tool_result", "excerpt": "No such table"}}
        self.assertFalse(assessable(duplicate))
        duplicate["E3"] = {"role": "model_output", "excerpt": "The table lookup worked."}
        self.assertTrue(assessable(duplicate))

    def test_document_change_requires_both_ranges_and_a_later_outcome(self):
        evidence = {
            "E1": {"role": "document_before_delivery", "document_change": 1, "excerpt": "Signature required.", "step": 1},
            "E2": {"role": "document_at_delivery", "document_change": 1, "excerpt": "", "step": 2},
            "E3": {"role": "user", "excerpt": "List the required documents.", "step": 2},
            "E4": {"role": "model_output", "excerpt": "No signature required.", "step": 2},
            "E5": {"role": "tool_execution", "excerpt": "Found a form.", "step": 1},
        }
        proposal = {"status": "investigate", "title": "Check the missing signature condition",
                    "observation": "The reply omits the signature requirement absent from the provider input.",
                    "question": "Where was the signature condition removed?",
                    "check": {"method": "compare", "target": "request assembly with the condition preserved",
                              "signal": "whether the reply lists the signature"}}
        for support, expected in ((["E1", "E4"], "unverified_recommendation"),
                                  (["E1", "E2", "E5"], "unverified_recommendation"),
                                  (["E1", "E2", "E4"], "investigate")):
            with self.subTest(support=support):
                replies = [{**proposal, "support": support}, {"supported": True, "requirement": "E3"}]
                model = unittest.mock.Mock(side_effect=replies)
                status, result = candidate(model, object_schema, evidence, [])
                self.assertEqual(status, expected)
                self.assertEqual(model.call_args_list[0].args[1]["matched_document_change_ranges"], [["E1", "E2"]])
                self.assertEqual(model.call_count, 2 if result else 1)
                if result:
                    self.assertEqual(set(result[1]), {"E1", "E2", "E3", "E4"})

    def test_proposal_only_trace_does_not_call_the_model_to_infer_execution(self):
        run = tool_exchange()
        proposer = run["calls"][0]
        proposer["decisions"][0]["outcome"] = {}
        run["calls"] = [proposer]
        previous = self.analyst.read

        def read(route, **filters):
            sample = previous(route, **filters)
            return {**sample, "trace": run} if route == "trace" else sample

        self.analyst.read = read
        self.analyst.tick()
        self.assertEqual(self.messages, [])
        self.assertEqual(self.analyst.view(None)["trace_work"]["insufficient_capture"], 1)

        run["calls"] = tool_exchange()["calls"]
        self.add_activity("a")
        self.analyst.tick()
        self.assertEqual(len(self.messages), 1)
        self.assertEqual(self.analyst.view(None)["trace_work"]["no_supported_recommendation"], 1)

        entries = {"P": {"role": "tool_call", "excerpt": "{}"}, "C": {"role": "tool_definition", "excerpt": "{} schema"}}
        self.assertFalse(assessable(entries))
        self.assertTrue(assessable(entries, final_choice={"output": "P", "request": "C"}))
        self.assertTrue(assessable(entries, [{"proposal": "P", "closed_schema_mismatch": {"definition": "C"}}]))

    def test_verified_rendered_receipt_counts_as_one_fact_with_execution(self):
        run = tool_exchange()
        _, execution, reply = run["calls"]
        payload = 'Inventory lookup returned no rows'
        result = execution["tool_results"][0]
        result["outcome"] = execution["decisions"][0]["outcome"] = payload
        execution["tool_error"] = {"span_id": "execute", "field": "status"}
        reply["tool_results"] = []
        reply["context"].append({"id": "input:3:0", "kind": "text", "role": "user",
                                 "availability": "included", "text": "Result\n" + payload,
                                 "evidence": {"span_id": "reply", "field": "gen_ai.input.messages"}})
        position = {"pointer": "/messages/3/content", "bytes": [7, 7 + len(payload)]}
        receipt = {"call": "reply", "execution": "execute", "invocation": "x", "received_context": "input:3:0",
                   "execution_evidence": result["evidence"], "received": position,
                   "request_evidence": {"span_id": "reply", "field": "a2context.request.body"}}
        entries, (path,) = receipts(run, None, rendered_results=[receipt])
        self.assertEqual(path["delivery"], "exact_rendered_payload")
        self.assertEqual(entries[path["received"]]["request_location"], {"status": "unique", **position})
        self.assertEqual(entries[path["next_output"]]["excerpt"], "I'll look it up.")
        self.assertEqual([r["excerpt"] for r in entries.values() if r["role"] == "user"], ["How many?"])
        self.assertFalse(assessable({ref: entries[ref] for ref in
                                     (path["execution"], path["received"], path["execution_status"])}))
        self.assertTrue(assessable({ref: entries[ref] for ref in (path["next_output"], path["received"])}))

        del receipt["received_context"]
        reply["context"].clear()
        entries, (path,) = receipts(run, None, rendered_results=[receipt])
        self.assertEqual(entries[path["received"]]["request_location"], {"status": "unique", **position})
        self.assertEqual(path["delivery"], "exact_rendered_payload")

    def test_verified_native_receipt_uses_the_request_position(self):
        for legacy_capture in (True, False):
            with self.subTest(legacy_capture=legacy_capture):
                run = tool_exchange()
                _, execution, reply = run["calls"]
                result = execution["tool_results"][0]
                if not legacy_capture:
                    reply["tool_results"].clear()
                position = {"pointer": "/messages/3/content"}
                receipt = {"call": "reply", "execution": "execute", "invocation": "x",
                           "execution_evidence": result["evidence"], "received": position,
                           "request_evidence": {"span_id": "reply", "field": "a2context.request.body"}}
                entries, (path,) = receipts(run, None, native_results=[receipt])
                self.assertEqual(path["delivery"], "exact")
                received, = [row for row in entries.values() if row["role"] == "received_tool_result"]
                self.assertEqual(received, entries[path["received"]])
                self.assertEqual(received["request_location"], {"status": "unique", **position})
                self.assertEqual(received["copied_from_execution"], "execute")
                self.assertEqual(entries[path["next_output"]]["excerpt"], "I'll look it up.")

    def test_identical_tool_result_values_keep_their_own_request_positions(self):
        run = tool_exchange()
        proposal, execution, reply = run["calls"]
        second = deepcopy(execution)
        second["id"] = second["span_id"] = "other"
        second["decisions"][0]["evidence"]["span_id"] = "other"
        second["tool_results"][0].update(tool_call_id="y", evidence=second["decisions"][0]["evidence"])
        proposal["decisions"].append({**proposal["decisions"][0], "tool_call_id": "y"})
        run["calls"].insert(2, second)
        expected = {c["id"]: f"/messages/{i}/content" for i, c in enumerate((execution, second), 3)}
        located = [{"call": "reply", "execution": c["id"], "invocation": c["tool_results"][0]["tool_call_id"],
                    "execution_evidence": c["tool_results"][0]["evidence"],
                    "received": {"pointer": expected[c["id"]]},
                    "request_evidence": {"span_id": "reply", "field": "a2context.request.body"}}
                   for c in (execution, second)]
        entries, paths = receipts(run, None, native_results=located)
        observed = {entries[p["received"]]["copied_from_execution"]:
                        entries[p["received"]]["request_location"]["pointer"] for p in paths}
        self.assertEqual(observed, expected)

    def test_final_tool_choice_requires_both_exact_references(self):
        original = self.analyst.read
        run = tool_exchange()
        output = run["calls"][-1]["decisions"][0]["evidence"]
        finding = {"kind": "tool_choice", "call_id": "reply",
                   "detail": {"choice": "required", "output_evidence": output,
                              "request_evidence": {"span_id": "reply", "field": "a2context.request.body"}}}
        entries, _ = receipts(run, None)
        self.assertIsNone(final_tool_choice(run, [{**finding, "call_id": "propose"}], entries))
        pair = final_tool_choice(run, [finding], entries)
        self.assertEqual(entries[pair["request"]]["request_location"], {"pointer": "/tool_choice"})

        def read(route, **filters):
            sample = original(route, **filters)
            return {**sample, "findings": [finding]} if route == "trace" else sample

        self.analyst.read = read
        self.supported = True
        self.proposal = {"status": "investigate", "title": "Required tool call missing",
                         "observation": "The provider returned text under a required tool-choice setting.",
                         "question": "Does the endpoint honor the tool choice?",
                         "check": {"method": "replay", "target": "the final request",
                                   "signal": "a tool call under the same contract"},
                         "support": ["E1", "E2"]}
        self.analyst.tick()
        self.assertEqual(len(self.messages), 1)
        self.assertEqual(self.messages[0]["final_tool_choice_mismatch"], pair)
        self.assertEqual(self.analyst.view(None)["briefs"][0]["status"], "quiet")
        self.proposal["support"] = list(pair.values())
        self.add_activity("new")
        self.analyst.tick()
        self.assertEqual(len(self.messages), 3)
        for message in self.messages:
            for entry in message["captured_evidence"].values():
                self.assertIn("excerpt", entry)
                self.assertIn("step", entry)
                self.assertNotIn("call", entry)
                self.assertNotIn("location", entry)
                self.assertNotIn("request_location", entry)
        brief = self.analyst.view(None)["briefs"][0]
        self.assertEqual(brief["status"], "investigate")
        self.assertEqual(brief["evidence"][0]["excerpts"][0]["request_location"], {"pointer": "/tool_choice"})

    def test_declared_task_keeps_its_own_location_and_does_not_hide_the_wrapper(self):
        run = tool_exchange()
        reply = run["calls"][-1]
        wrapper = {"id": "input:1:0", "kind": "text", "role": "user", "availability": "included",
                   "text": "Use the reporting workflow. How many?",
                   "evidence": {"span_id": "reply", "field": "gen_ai.input.messages", "message_index": 1}}
        task = {**wrapper, "id": "request-source:task", "kind": "user_request", "text": "How many?",
                "source_id": "app/task", "evidence": {"span_id": "reply", "field": "a2context.request.body"},
                "request_fragment": {"pointer": "/messages/1/content", "text_range": {"start_byte": 28, "end_byte": 37}}}
        reply["context"] = [wrapper,task]
        entries, _ = receipts(run,None)
        self.assertIn(wrapper["text"], [entry["excerpt"] for entry in entries.values()])
        (labeled,) = [entry for entry in entries.values() if entry.get("label") == "Application-declared task"]
        self.assertEqual(labeled["excerpt"], "How many?")
        self.assertEqual(labeled["request_location"]["bytes"], [28,37])
        reply["context"].append({**task,"id":"request-source:another-task"})
        entries, _ = receipts(run,None)
        self.assertFalse(any(entry.get("label") == "Application-declared task" for entry in entries.values()))

    def test_verifies_user_message_against_exact_provider_field(self):
        run = tool_exchange()
        reply = run["calls"][-1]
        text = "café " * 100
        reply["context"] = [{"id": "input:1:0", "kind": "text", "role": "user", "availability": "included",
                            "text": text, "evidence": {"span_id": "reply", "field": "gen_ai.input.messages",
                                                       "message_index": 1}}]
        captured = {"span_id": "reply", "field": "a2context.request.body"}
        position = {"call": "reply", "item": "input:1:0", "request_evidence": captured,
                    "location": {"status": "unique", "pointer": "/messages/1/content",
                                 "bytes": [0, len(text.encode("utf-8"))]}}

        def user_receipt(positions):
            (entry,) = [entry for entry in receipts(run, None, user_messages=positions)[0].values()
                        if entry["role"] == "user"]
            return entry

        row = user_receipt([position])
        self.assertEqual(row["location"], {**captured, "message_index": 1})
        self.assertEqual(row["request_location"]["pointer"], "/messages/1/content")
        self.assertEqual(row["request_location"]["bytes"], [0, len(text[:450].encode("utf-8"))])
        self.assertTrue(row["truncated"])

        self.assertNotIn("request_location", user_receipt([]))
        self.assertNotIn("request_location", user_receipt([{**position, "call": "propose"}]))

    def test_retains_a_task_related_instruction_after_a_multibyte_prefix(self):
        run = tool_exchange()
        reply = run["calls"][-1]
        prefix = "Café instructions about formatting.\n" * 20
        scope = "Use the branch inventory export. It cannot verify current stock."
        policy = prefix + scope + "\nUse markdown tables for reports."
        request = {"span_id": "reply", "field": "a2context.request.body"}
        reply["context"] = [{"id": "developer", "kind": "text", "role": "developer", "availability": "included",
                            "text": json.dumps({"type": "text", "text": policy}),
                            "evidence": {"span_id": "reply", "field": "gen_ai.input.messages",
                                         "message_index": 0, "part_index": 0}}]
        position = {"call": "reply", "item": "developer", "text": policy, "request_evidence": request,
                    "location": {"status": "unique", "pointer": "/messages/0/content/0/text",
                                 "bytes": [0, len(policy.encode("utf-8"))]}}
        boundary = {"task": {"text": "What is the current inventory at this branch?",
                            "evidence": {"span_id": "app", "field": "a2context.application.task"}}}
        entries, _ = receipts(run, None, instruction_messages=[position], workflow_boundary=boundary)
        prefix_entry, focused = [entry for entry in entries.values() if entry["role"] == "developer"]
        self.assertEqual(prefix_entry["excerpt"], policy[:450])
        self.assertEqual(focused["excerpt"], scope)
        self.assertEqual(focused["location"], {**request, "message_index": 0, "part_index": 0})
        begin, end = focused["request_location"]["bytes"]
        self.assertEqual((begin, end), (len(prefix.encode()), len((prefix + scope).encode())))
        self.assertEqual(policy.encode()[begin:end].decode(), scope)
        entries, _ = receipts(run, None, workflow_boundary=boundary)
        self.assertFalse(any(entry.get("omitted_prefix") for entry in entries.values()))

    def test_source_attribution_requires_the_instruction_on_the_replys_provider_call(self):
        text = "I checked the live inventory and verified the count."
        reply = {"excerpt": text, "truncated": False}
        policy = {"call": "reply", "label": "Task-related instruction in provider request",
                  "excerpt": "Use the monthly inventory export. Live inventory is unavailable."}
        evidence = {"E4": policy, "A1": reply}
        run = {"calls": [{"id": "reply", "decisions": [{"kind": "tool_call",
                   "outcome": json.dumps({"rendered": {"text": text}})}]}]}

        def verify(prompt, data, schema, tokens):
            self.assertEqual(data, {"received_instruction": policy["excerpt"], "delivered_reply": text})
            return {"verdict": "claimed_source_explicitly_unavailable"}

        self.assertEqual(source_attribution(verify, object_schema, run, evidence), (policy, reply))
        run["calls"][0]["decisions"][0]["outcome"] = {"rendered": {"text": text}}
        self.assertEqual(source_attribution(verify, object_schema, run, evidence), (policy, reply))
        policy["runtime_retention"] = "unknown_after_truncation"
        self.assertIsNone(source_attribution(verify, object_schema, run, evidence))
        del policy["runtime_retention"]
        run["calls"].append({"id": "earlier", "decisions": [{"kind": "model_output", "outcome": text}]})
        self.assertIsNone(source_attribution(verify, object_schema, run, evidence))
        run["calls"][0]["decisions"].clear()
        self.assertIsNone(source_attribution(verify, object_schema, run, evidence))

    def test_tool_instruction_matches_the_proposing_request_and_keeps_runtime_uncertainty(self):
        run = tool_exchange()
        propose, _, reply = run["calls"]
        prefix = "Résumé format and housekeeping.\n" * 20
        clause = "- Call `lookup` only after the requester supplies the\n  invoice reference."
        text = prefix + "- Use `lookup_history` for old records.\n" + clause
        positions = []
        for call in (propose, reply):
            span = call["id"]
            call["context"].append({"id": "policy", "kind": "text", "role": "developer", "availability": "included",
                                    "text": text, "evidence": {"span_id": span, "field": "gen_ai.input.messages"}})
            positions.append({"call": span, "item": "policy", "text": text,
                              "request_evidence": {"span_id": span, "field": "a2context.request.body"},
                              "location": {"status": "unique", "pointer": "/messages/0/content",
                                           "bytes": [0, len(text.encode())]}})
        propose["prompt_processing"] = {"rendered_tokens": 4096, "processed_tokens": 2048}
        entries, paths = receipts(run, None, instruction_messages=positions)
        policy, = [key for key, entry in entries.items() if entry.get("label", "").startswith("Instruction naming")]
        excerpt = entries[policy]
        self.assertEqual(paths[0]["request_instruction"], policy)
        self.assertEqual(excerpt["call"], "propose")
        self.assertEqual(excerpt["excerpt"], clause)
        start, end = excerpt["request_location"]["bytes"]
        self.assertEqual(text.encode()[start:end].decode(), clause)
        self.assertEqual(excerpt["runtime_retention"], "unknown_after_truncation")
        self.assertTrue(all("runtime_retention" not in row for row in entries.values() if row["role"] == "tool_execution"))

        def screen(prompt, data, schema, tokens):
            self.assertIn("The retained text is unknown", prompt)
            self.assertIn("whether the user requested the action", prompt)
            self.assertIn("unknown_after_truncation", [row.get("runtime_retention") for row in data["captured_evidence"].values()])
            return {"status": "quiet"}

        self.assertEqual(candidate(screen, object_schema, entries, paths), ("no_supported_recommendation", None))

    def test_bound_query_keeps_the_exact_user_message_suffix(self):
        run = tool_exchange()
        reply = run["calls"][-1]
        question = "Did the café shipment arrive on Monday?"
        prefix = "café " * 120
        text = prefix + question
        receipt = {"span_id": "reply", "field": "a2context.request.body"}
        pointer = "/messages/1/content"
        reply["context"] = [{"id": "u1", "kind": "text", "role": "user", "availability": "included", "text": text,
                            "evidence": {"span_id": "reply", "field": "gen_ai.input.messages", "message_index": 1}}]
        full = {"status": "unique", "pointer": pointer, "bytes": [0, len(text.encode())]}
        positions = [{"call": "reply", "item": "u1", "request_evidence": receipt, "location": full}]
        query = {"text": question, "origin": {"span_id": "search", "field": "input.value"},
                 "location": {**full, "bytes": [len(prefix.encode()), full["bytes"][1]]}}
        retrieval = {"answer_call": "reply", "request_evidence": receipt, "query": query, "passages": []}

        def get_user():
            entries, _ = receipts(run, retrieval, user_messages=positions)
            user, = [row for row in entries.values() if row["role"] == "user"]
            return user

        user = get_user()
        lower, upper = user["request_location"]["bytes"]
        self.assertEqual(text.encode()[lower:upper].decode(), user["excerpt"])
        self.assertTrue(user["excerpt"].endswith(question))
        self.assertTrue(user["omitted_prefix"])
        self.assertTrue(user["truncated"])
        query["location"]["pointer"] = "/messages/2/content"
        self.assertEqual(get_user()["excerpt"], text[:450])
        self.assertNotIn("omitted_prefix", get_user())

    def test_search_query_keeps_receiving_span_and_its_own_role(self):
        run = tool_exchange()
        retrieved = run["calls"][0]
        query = {"id": "query", "kind": "retrieval_query", "availability": "included",
                 "text": "when was the parcel collected?",
                 "evidence": {"span_id": "propose", "field": "input.value"}}
        retrieved["context"] = [query]
        retrieved["retrieval"] = {"documents": [{"id": "doc", "text": "It shipped on Monday.",
                                                 "availability": "included"}]}
        captured = {"span_id": "reply", "field": "a2context.request.body"}
        position = {"status": "unique", "pointer": "/messages/1/content", "bytes": [78, 108]}
        bound = {"request_evidence": captured, "sources": [
            {"retrieval_call": retrieved["id"], "item": "doc",
             "origin": {"span_id": "propose", "field": "retrieval.documents.0.document.content"},
             "location": {"status": "unique", "pointer": "/messages/1/content", "bytes": [10, 31]}},
            {"retrieval_call": retrieved["id"], "item": "query", "origin": query["evidence"], "location": position},
        ]}
        read = lambda *_args, **_kwargs: {"retrieval_evidence": bound}
        retrieval = self.analyst.retrieval_input("test", run, None, read=read)
        (receipt,) = [entry for entry in receipts(run, retrieval)[0].values()
                      if entry.get("label") == "Search query in provider request"]
        self.assertEqual(receipt["role"], "retrieval_query")
        self.assertEqual(receipt["location"], captured)
        self.assertEqual(receipt["request_location"], position)
        position["status"] = "ambiguous"
        self.assertNotIn("query", self.analyst.retrieval_input("test", run, None, read=read))

    def test_argument_change_is_anchored_to_the_linked_execution(self):
        run = tool_exchange()
        location = {"span_id": "execute", "field": "gen_ai.tool.call.arguments"}
        run["calls"][1]["executed_tool_arguments"] = {"value": '{"id":"B"}', "evidence": location}
        change = {"status": "changed", "invocation": "x", "proposal": {"span_id": "propose"},
                  "execution_call": "execute", "execution": location, "changed_fields": ["/id"]}
        entries, (path,) = receipts(run, None, [change])
        source = entries[path["executed_arguments"]]
        self.assertEqual((source["excerpt"], source["location"]), ('{"id":"B"}', location))
        self.assertEqual(path["changed_argument_fields"], ["/id"])
        self.assertNotIn("executed_arguments", receipts(run, None, [{**change, "execution_call": "elsewhere"}])[1][0])
        self.assertNotIn("executed_arguments", receipts(run, None, [{**change, "status": "matched"}])[1][0])

    def test_only_distinct_parts_of_the_same_output_are_grouped(self):
        for message, part, grouped in ((0, 2, True), (1, 2, False), (0, 1, False), (0, None, False)):
            with self.subTest(message=message, part=part):
                run = tool_exchange()
                first = run["calls"][0]["decisions"][0]
                first["evidence"].update(message_index=0, part_index=1)
                second = {**first, "tool_call_id": "y", "outcome": {"id": "B"},
                          "evidence": {**first["evidence"], "message_index": message, "part_index": part}}
                run["calls"][0]["decisions"].append(second)
                entries, paths = receipts(run, None)
                with patch.object(self.analyst, "call", return_value={"status": "quiet"}) as model:
                    candidate(self.analyst.call, object_schema, entries, paths)
                prompt, sample = model.call_args.args[:2]
                if grouped:
                    [refs] = sample["proposals_in_same_output_message"]
                    self.assertEqual([entries[ref]["location"] for ref in refs], [first["evidence"], second["evidence"]])
                    self.assertIn("Independent calls may be emitted together", prompt)
                else:
                    self.assertNotIn("proposals_in_same_output_message", sample)

    def test_dropped_argument_card_requires_a_quote_and_links_the_binding(self):
        run = {"id": "a", **tool_exchange()}
        proposer, execute, _ = run["calls"]
        task = "Café inventory for the west region."
        quote = "west region"
        proposer["context"] = [{"id": "request", "kind": "text", "text": task,
                                "evidence": {"message_index": 1}}]
        action = {"span_id": "execute", "field": "gen_ai.tool.call.arguments"}
        binding = {"received": ["limit"], "ignored": ["region"],
                   "evidence": {"span_id": "execute", "field": "a2context.tool.binding"}}
        execute["executed_tool_arguments"] = {"value": {"limit": 2, "region": "west"}, "evidence": action}
        handoff = {"status": "matched", "tool": "lookup", "execution_call": "execute", "execution": action,
                   "proposal": proposer["decisions"][0]["evidence"], "binding": binding}
        messages = [{"call": "propose", "item": "request",
                     "request_evidence": {"span_id": "propose", "field": "a2context.request.body"},
                     "location": {"status": "unique", "pointer": "/messages/1/content", "bytes": [0, len(task.encode())]}}]
        snapshot = {"trace": run, "tool_argument_handoffs": [handoff], "user_messages": messages}

        with patch.object(self.analyst, "call", return_value={"id": 1, "quote": quote, "action": "check_contract"}) as model:
            brief = self.analyst.background(self.index, read=lambda *_args, **_kwargs: snapshot)
        model.assert_called_once()
        self.assertEqual(brief["title"], "lookup dropped the region argument")
        self.assertIn("definition for region support", brief["body"])
        excerpts = brief["evidence"][0]["excerpts"]
        start, end = excerpts[0]["request_location"]["bytes"]
        self.assertEqual(task.encode()[start:end].decode(), task)
        self.assertEqual(excerpts[-1]["location"], binding["evidence"])
        with patch.object(self.analyst.queue, "investigation", return_value=brief), patch.object(self.analyst, "analyze") as model:
            answer = self.analyst.answer("example", brief["questions"][0], trace="a")
        model.assert_not_called()
        self.assertIn("ignored", answer["body"])
        self.assertEqual(answer["evidence"], brief["evidence"])
        self.assertIsNone(review_tool_binding(lambda *_: {"id": 1, "quote": "invented request", "action": "check_contract"},
                                              object_schema, run, [handoff], messages))
        self.assertIsNone(review_tool_binding(lambda *_: self.fail("An accepted argument does not need model review"),
                                              object_schema, run, [{**handoff, "binding": {**binding, "ignored": []}}], messages))

        # A user-role wrapper carrying an earlier tool result is not the task.
        proposer["context"][0]["text"] = json.dumps({"type": "text", "text": task})
        proposer["context"].append({"id": "echo", "kind": "text", "text": "An earlier tool result.",
                                    "evidence": {"message_index": 3}})
        part = {**messages[0], "text": task, "location": {
            **messages[0]["location"], "pointer": "/messages/1/content/0/text"}}
        receipts = [part, {**part, "item": "echo", "text": "An earlier tool result."}]
        result = review_tool_binding(lambda *_: {"id": 1, "quote": quote, "action": "check_contract"},
                                     object_schema, run, [handoff], receipts,
                                     [{"call": "propose", "received_context": "echo"}])
        user = result["evidence"][0]["excerpts"][0]
        self.assertEqual(user["excerpt"], task)
        self.assertEqual(user["request_location"], part["location"])
        self.assertNotIn("issue_key", result)
        definition = {"name": "lookup", "parameters": {"properties": {"region": {"type": "string"}}}}
        proposer["context"].append({"id": "lookup-definition", "kind": "tool_definition", "text": json.dumps(definition)})
        keys = []
        for action in ("check_contract", "check_binding"):
            grouped = review_tool_binding(lambda *_: {"id": 1, "quote": quote, "action": action},
                                          object_schema, run, [handoff], [part])
            keys.append(grouped["issue_key"])
        self.assertNotEqual(*keys)

    def test_closed_schema_evidence_keeps_its_pointer_and_distinguishes_later_proposals(self):
        run = tool_exchange()
        first, _, last = run["calls"]
        proposal = first["decisions"][0]
        proposal["id"] = "initial"
        last["decisions"] = [{**proposal, "id": "retry", "tool_call_id": "y", "outcome": {},
                              "evidence": {"span_id": "reply", "field": "gen_ai.output.messages"}}]
        source = {"span_id": "propose", "field": "a2context.request.body"}
        schema = {"call": "propose", "decision": "initial", "tool": "lookup", "schema_sha256": "same",
                  "request_evidence": source, "schema": '{"additionalProperties":false,"properties":{}}',
                  "schema_pointer": "/tools/0/function/parameters", "undeclared_count": 1,
                  "undeclared_fields": ["id"]}
        later = {**schema, "call": "reply", "decision": "retry", "undeclared_count": 0, "undeclared_fields": []}
        entries, (_, path) = receipts(run, None, tool_contracts=[schema, later])
        mismatch = path["closed_schema_mismatch"]
        self.assertEqual(mismatch["undeclared_fields"], ["id"])
        self.assertEqual(entries[mismatch["definition"]]["location"], source)
        self.assertEqual(entries[mismatch["definition"]]["request_location"], {"pointer": "/tools/0/function/parameters"})
        self.assertEqual(entries[mismatch["later_proposal_without_undeclared_fields"]]["excerpt"], "{}")
        _, (_, path) = receipts(run, None, tool_contracts=[schema, {**later, "schema_sha256": "different"}])
        self.assertNotIn("later_proposal_without_undeclared_fields", path["closed_schema_mismatch"])

    def test_failed_scan_locks_only_the_failed_sample_during_cooldown(self):
        self.analyst.tick()
        self.add_activity("malformed")
        with patch("a2context_ambient.analyst.exchange", return_value={"choices": []}) as model:
            self.analyst.tick()
            self.assertIn("incomplete", self.analyst.status)
            self.assertFalse(self.analyst.tick())
            self.assertEqual(model.call_count, 1)
        self.assertEqual(self.analyst.view("example")["briefs"][0]["evidence"][0]["trace"], "a")
        self.add_activity("new")
        self.analyst.tick()
        self.assertEqual(self.analyst.view("example")["briefs"][0]["evidence"][0]["trace"], "new")

    def test_repeated_provider_failures_stop_after_three_attempts(self):
        with patch("a2context_ambient.analyst.exchange", return_value={"choices": []}) as model:
            for _ in range(3):
                self.assertTrue(self.analyst.tick())
                with self.analyst.db() as db:
                    db.execute("UPDATE trace_work SET ready=0")
            self.assertFalse(self.analyst.tick())
            self.assertEqual(model.call_count, 3)
        self.assertEqual(self.analyst.view(None)["trace_work"], {"analysis_error": 1})

    def test_followup_history_and_persistent_budget(self):
        self.config.daily_calls = 2
        history = [{"question": "Which tool?", "answer": "The lookup tool."}]
        reply = self.analyst.answer("example", "What did it receive?", history)
        self.assertEqual(reply["evidence"][0]["trace"], "b")
        self.assertTrue(all(msg["conversation"] == history for msg in self.messages))
        self.analyst.tick()
        self.assertIn("budget", self.analyst.status)
        self.assertFalse(self.analyst.tick())
        self.assertEqual(self.analyst.view("example")["trace_work"], {"pending": 1})
        self.assertEqual(Analyst(self.config).view(None)["calls_today"], 2)

    def test_model_usage_counts_reported_tokens_including_rejected_model_output(self):
        measured = {"usage": {"prompt_tokens": 8, "completion_tokens": 3}}
        empty = {"choices": [{"message": {"content": "{}"}}]}
        with patch("a2context_ambient.analyst.exchange", side_effect=[{**measured, **empty}, measured, empty]):
            self.analyst.call("Inspect", {}, {}, 12)
            with self.assertRaisesRegex(AnalystError, "incomplete analysis"):
                self.analyst.call("Inspect", {}, {}, 12)
            self.analyst.call("Inspect", {}, {}, 12)
        view = Analyst(self.config).view(None)
        self.assertEqual(view["calls_today"], 3)
        self.assertEqual(view["model_usage_today"], {
            "models": [{"model": "test", "reported_calls": 2, "input_tokens": 16, "output_tokens": 6}],
            "unreported_calls": 1,
        })

    def test_workflow_shows_several_investigations_and_followup_reads_the_selected_trace(self):
        self.workflows.append("other")
        for number in range(1, 7):
            self.add_activity(f"trace-{number}")
        self.add_activity("quiet")
        self.add_activity("other-trace")
        self.activity[-1]["workflow"] = "other"
        self.analyst.queue.receive(self.analyst.read)
        while job := self.analyst.queue.claim():
            trace = job[0]
            status = "quiet" if trace in {"a", "quiet"} else "investigate"
            self.analyst.queue.finish(job, status, {"status": status, "title": f"Review {trace}"})

        self.assertEqual([b["trace"] for b in self.analyst.view(None)["briefs"]], ["other-trace", "trace-6"])
        self.assertEqual([b["trace"] for b in self.analyst.view("example")["briefs"]],
                         ["trace-6", "trace-5", "trace-4", "trace-3", "trace-2"])
        self.assertEqual(self.analyst.view("example", "trace-1")["briefs"][-1]["trace"], "trace-1")
        self.assertTrue(all(b["analysis_lag_ms"] >= 0 for b in self.analyst.view("example")["briefs"]))
        with self.assertRaisesRegex(AnalystError, "no longer available"):
            self.analyst.answer("example", "What happened?", trace="other-trace")
        self.citation = "T1"
        answer = self.analyst.answer("example", "What happened?", trace="trace-3")
        self.assertEqual(self.inspected, ["trace-3"])
        self.assertEqual(answer["evidence"][0]["trace"], "trace-3")
        answer = self.analyst.answer("example", "Can we still inspect that run?", trace="trace-1")
        self.assertEqual(answer["evidence"][0]["trace"], "trace-1")

    def test_repeat_investigations_share_a_slot_and_keep_exact_trace_access(self):
        key = "verified-shared-fix"
        for index in range(1, 7):
            self.add_activity(f"repeat-{index}")
        self.add_activity("distinct-old")
        self.add_activity("distinct-new")
        self.add_activity("other-scope")
        self.activity[-1]["workflow"] = "other"
        self.analyst.queue.receive(self.analyst.read)
        while job := self.analyst.queue.claim():
            trace = job[0]
            status = "quiet" if trace == "a" else "investigate"
            brief = {"status": status, "title": "Check tool binding"}
            if trace.startswith("repeat-") or trace == "other-scope":
                brief["issue_key"] = key
            self.analyst.queue.finish(job, status, brief)

        rows = self.analyst.view("example")["briefs"]
        self.assertEqual([(b["trace"], b["occurrence_count"]) for b in rows],
                         [("distinct-new", 1), ("distinct-old", 1), ("repeat-6", 6)])
        picked = self.analyst.view("example", "repeat-1")["briefs"]
        self.assertEqual((picked[-1]["trace"], picked[-1]["occurrence_count"]), ("repeat-1", 6))
        self.assertEqual(self.analyst.view("example")["trace_work"], {"investigate": 8, "quiet": 1})
        self.assertEqual(self.analyst.view("other")["briefs"][0]["occurrence_count"], 1)

        first = self.analyst.queue.occurrences("example", "repeat-1", 0)
        self.assertEqual([r["trace"] for r in first["rows"]],
                         ["repeat-6", "repeat-5", "repeat-4", "repeat-3", "repeat-2"])
        self.assertEqual(first["next_offset"], 5)
        last = self.analyst.queue.occurrences("example", "repeat-1", first["next_offset"])
        self.assertEqual([r["trace"] for r in last["rows"]], ["repeat-1"])
        self.assertIsNone(last["next_offset"])
        self.assertEqual(self.analyst.queue.occurrences("other", "repeat-1", 0)["rows"], [])
        self.assertEqual(self.analyst.queue.occurrences("example", "distinct-new", 0)["rows"], [])
        with self.analyst.db() as db:
            db.execute("UPDATE trace_work SET finished=0 WHERE trace='repeat-1'")
        self.assertEqual(self.analyst.view("example", "repeat-1")["briefs"][-1]["occurrence_count"], 5)
        self.assertEqual(self.analyst.queue.occurrences("example", "repeat-1", 0)["rows"], [])

    def test_trace_retention_removes_stale_cards_and_keeps_refreshed_evidence(self):
        self.add_activity("refreshed")
        self.add_activity("new")
        self.activity[-1]["seen"] = 3
        self.analyst.queue.receive(self.analyst.read)
        while job := self.analyst.queue.claim():
            self.analyst.queue.finish(job, "investigate", {"issue_key": "same-check"})

        def pruned(_route, **filters):
            checked = json.loads(filters.get("check", "[]"))
            assert "new" not in checked
            return {"epoch": self.epoch, "rows": [], "retained_since": 2,
                    "checked": {key: 3 for key in checked if key == "refreshed"}}

        restarted = Analyst(self.config).queue
        restarted.receive(pruned)
        restarted.receive(pruned)
        self.assertIsNone(restarted.investigation("example", "a"))
        self.assertIsNotNone(restarted.investigation("example", "refreshed"))
        cards, counts = restarted.view("example")
        self.assertEqual(cards[0]["occurrence_count"], 2)
        self.assertEqual(counts, {"investigate": 2})
        self.assertEqual({row["trace"] for row in restarted.occurrences("example", "new", 0)["rows"]},
                         {"refreshed", "new"})

    def test_concurrent_workers_share_the_claim(self):
        started, release = Event(), Event()
        original = self.analyst.background

        def pause(*args, **kwargs):
            started.set()
            self.assertTrue(release.wait(5))
            return original(*args, **kwargs)

        self.analyst.background = pause
        worker = Thread(target=self.analyst.tick)
        worker.start()
        try:
            self.assertTrue(started.wait(2))
            other = Analyst(self.config)
            other.read = self.analyst.read
            self.assertFalse(other.tick())
        finally:
            release.set()
            worker.join(5)
        self.assertEqual(self.reads, ["a"])
        self.assertEqual(self.analyst.view("example")["calls_today"], 1)

    def test_burst_survives_restart_with_backpressure(self):
        self.add_activity("b")
        self.add_activity("c")
        with patch("a2context_ambient.work_queue.CAPACITY", 2):
            self.analyst.tick()
            self.assertEqual(self.analyst.view(None)["trace_work"]["pending"], 1)
            saved = Analyst(self.config)
            saved.read = self.analyst.read
            self.assertTrue(saved.tick())
            self.assertTrue(saved.tick())
            self.assertFalse(saved.tick())
        self.assertEqual(self.reads, ["a", "b", "c"])
        self.assertEqual(saved.view(None)["trace_work"], {"no_supported_recommendation": 3})

    def test_new_revision_invalidates_the_previous_claim(self):
        self.analyst.queue.receive(self.analyst.read)
        old = self.analyst.queue.claim()
        self.add_activity("a")
        self.analyst.queue.receive(self.analyst.read)
        self.analyst.queue.finish(old, "analysis_error")
        self.assertEqual(self.analyst.view(None)["trace_work"], {"pending": 1})
        self.assertTrue(self.analyst.tick())
        self.assertEqual(self.reads, ["a"])
        self.assertEqual(self.analyst.view(None)["trace_work"], {"no_supported_recommendation": 1})

    def test_waits_for_parent_without_spending_model_calls(self):
        original = self.analyst.read

        def read(route, **filters):
            value = original(route, **filters)
            if route == "trace":
                spans = [{"id": "child", "parent_span_id": "root"}]
                if value["revision"] == 2:
                    spans.append({"id": "root", "parent_span_id": None})
                value["trace"]["spans"] = spans
            return value

        self.analyst.read = read
        self.assertTrue(self.analyst.tick())
        self.assertFalse(self.analyst.tick())
        self.assertEqual(self.analyst.view(None)["trace_work"], {"pending": 1})
        self.assertEqual(self.analyst.view(None)["calls_today"], 0)

        self.add_activity("a")
        recovered = Analyst(self.config)
        recovered.read = read
        self.assertTrue(recovered.tick())
        self.assertFalse(recovered.tick())
        self.assertEqual(recovered.view(None)["calls_today"], 1)
        self.assertEqual(recovered.view(None)["trace_work"], {"no_supported_recommendation": 1})
        self.assertEqual(self.reads, ["a", "a"])

    def test_missing_parent_wait_has_a_deadline(self):
        original = self.analyst.read

        def read(route, **filters):
            value = original(route, **filters)
            if route == "trace":
                value["trace"]["spans"] = [{"id": "child", "parent_span_id": "unobserved"}]
            return value

        self.analyst.read = read
        with patch("a2context_ambient.analyst.time.time", return_value=1_800_000_000) as clock:
            self.assertTrue(self.analyst.tick())
            clock.return_value += 59
            self.assertFalse(self.analyst.tick())
            clock.return_value += 1
            self.assertTrue(self.analyst.tick())
            self.assertFalse(self.analyst.tick())
        self.assertEqual(self.analyst.view(None)["calls_today"], 1)
        self.assertEqual(self.reads, ["a", "a"])


if __name__ == "__main__":
    unittest.main()
