"""Compare pre-dispatch SQLite checks with findings derived from the exported request."""
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_reference_score import call
from check_sidecar import attrs, export, get, send, send_traces, server

DDL = "CREATE TABLE orders (total INTEGER)"
RENDERED = "Table 'customers' has columns: name (TEXT), ."
SQL = "SELECT total FROM customers"
PREFIX = "Schéma\n"


def inputs():
    text = PREFIX + DDL + "\n" + RENDERED
    tool = {"type": "function", "function": {"name": "SQLite_query", "parameters": {
        "type": "object", "properties": {"sql": {"type": "string"}}}}}
    body = {"messages": [{"role": "system", "content": text}], "tools": [tool]}
    sources = []
    for fmt, description in [("create_table", DDL), ("llama_index_table", RENDERED)]:
        start = text.encode().index(description.encode())
        fragment = {"pointer": "/messages/0/content", "text_range": {
            "start_byte": start, "end_byte": start + len(description.encode())}}
        sources.append({"format": fmt, "fragment": fragment,
                        "sha256": hashlib.sha256(description.encode()).hexdigest()})
    return body, sources


def span(n, body, sources, sql):
    projected = [dict(id=str(i), source_id=str(i), source_version=s["sha256"],
                      kind="sqlite_create_table" if s["format"] == "create_table" else "sqlite_rendered_table",
                      request_fragment=s["fragment"]) for i, s in enumerate(sources)]
    proposal = {"type": "tool_call", "id": "q", "name": body["tools"][0]["function"]["name"],
                "arguments": {"sql": sql}}
    result = call(n)
    result["attributes"] += attrs({
        "a2context.request.body": json.dumps(body),
        "a2context.context.semantics": json.dumps({"version": 1, "request_sources": projected}),
        "gen_ai.output.messages": json.dumps([{"role": "assistant", "parts": [proposal]}]),
    })
    return result


def verify_runtime_receipt(binary, folder):
    body, sources = inputs()
    proposal = span(9, body, sources, SQL)
    start = int(proposal["startTimeUnixNano"])
    proposal["endTimeUnixNano"] = str(start + 100)

    def execution(span_id, message, invocation="q"):
        return dict(traceId=proposal["traceId"], spanId=span_id, name="SQLite_query",
                    startTimeUnixNano=str(start + 200), endTimeUnixNano=str(start + 300),
                    attributes=attrs({"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "SQLite_query",
                                      "gen_ai.tool.call.id": invocation, "gen_ai.tool.call.result": message}))

    with server(binary, Path(folder) / "runtime.sqlite", "--capture-content", "--retain-days", "365") as base:
        def detail():
            card, = get(base, "findings", kind="sqlite_column")["rows"]
            return card["evidence"]["detail"]

        send_traces(base, export(proposal))
        assert "runtime_error" not in detail()
        unrelated = execution("3333333333333333", "Error: no such column: total", invocation="other")
        send_traces(base, export(unrelated))
        assert "runtime_error" not in detail()
        observed = execution("4444444444444444", "Error: no such column: total")
        send_traces(base, export(observed))
        receipt = detail()["runtime_error"]
        assert receipt["call"] == observed["spanId"] and receipt["invocation"] == "q"
        assert receipt["message"] == "Error: no such column: total"
        assert receipt["evidence"]["field"] == "gen_ai.tool.call.result"
        send_traces(base, export(observed))
        assert detail()["runtime_error"] == receipt
        send_traces(base, export(execution("5555555555555555", "Error: no such column: other")))
        assert "runtime_error" not in detail()


def verify_schema_messages(binary, folder, browser):
    # The ordinary exporter sends the system message and proposed call without source annotations.
    ddl = 'CREATE TABLE "livrés" ("Montant payé" NUMERIC);'
    text = "SQLite schema:\r\n " + ddl + "\nCREATE TABLE clients (nom TEXT);"
    sql = 'SELECT Montant_payé FROM "livrés"'
    body, _ = inputs()
    def proposal(n, role, content):
        return span(n, {**body, "messages": [{"role": role, "content": content}]}, [], sql)

    path = Path(folder) / "schema-messages.sqlite"
    with server(binary, path, "--capture-content", "--retain-days", "365") as base:
        send_traces(base, export(proposal(11, "system", text), proposal(12, "developer", text),
                                 proposal(13, "user", text), proposal(14, "tool", text),
                                 proposal(15, "system", text + "\nExample query: SELECT 1"),
                                 proposal(16, "system", "Example schema:\n" + ddl)))
        card, = get(base, "findings", kind="sqlite_column")["rows"]
        assert card["traces"] == 2
        detail = card["evidence"]["detail"]
        assert detail["column"] == "Montant_payé" and detail["tables"] == ["livrés", "clients"]
        alt = detail["spelling_alternative"]
        assert alt == dict(query='SELECT [Montant payé] FROM "livrés"', column="Montant payé", source_index=0)
        if browser:
            subprocess.run(["node", Path(__file__).with_name("sqlite-proposal-browser.mjs"),
                            base, card["id"], alt["query"]], check=True)
        for source, expected in zip(detail["sources"], [ddl, "CREATE TABLE clients (nom TEXT);"]):
            loc = source["fragment"]["text_range"]
            bound = text.encode()[loc["start_byte"]:loc["end_byte"]]
            assert source["fragment"]["pointer"] == "/messages/0/content"
            assert bound.decode() == expected and hashlib.sha256(bound).hexdigest() == source["version"]
    with sqlite3.connect(path) as db:
        db.execute("DELETE FROM observations WHERE kind='sqlite_column'")
        db.execute("PRAGMA user_version=59")
    with server(binary, path, "--capture-content", "--retain-days", "365") as base:
        assert get(base, "findings", kind="sqlite_column")["rows"] == [card]


def verify_spelling(base):
    def check(sql, names):
        ddl = "CREATE TABLE orders (" + ", ".join('"' + n + '" NUMERIC' for n in names) + ")"
        body = {"messages": [{"role": "system", "content": ddl}]}
        source = {"format": "create_table", "fragment": {"pointer": "/messages/0/content",
                  "text_range": {"start_byte": 0, "end_byte": len(ddl.encode())}},
                  "sha256": hashlib.sha256(ddl.encode()).hexdigest()}
        status, result = send(base, "/api/sidecar/check-sqlite-proposal",
                              dict(request=body, sql=sql, sources=[source]))
        assert status == 200
        return result
    sql = "  SELECT 'café Net_cost', Net_cost FROM orders WHERE Net_cost > 0 /* Net_cost */; "
    result = check(sql, ["Net cost"])
    expected = "  SELECT 'café Net_cost', [Net cost] FROM orders WHERE [Net cost] > 0 /* Net_cost */; "
    assert result["status"] == "unknown_column"
    assert result["spelling_alternative"] == dict(query=expected, column="Net cost", source_index=0)
    for query, cols in [(sql, ["Net cost", "Net-cost"]), (sql, ["cost"]),
                        ("SELECT Net_cost, Missing FROM orders", ["Net cost"]),
                        ("SELECT Net_cost FROM orders", ["Net cost]"])]:
        assert "spelling_alternative" not in check(query, cols)


def verify(binary, browser):
    body, sources = inputs()
    mismatched = [dict(sources[0], sha256="0" * 64), sources[1]]
    with TemporaryDirectory() as folder:
        verify_runtime_receipt(binary, folder)
        verify_schema_messages(binary, folder, browser)
        path = Path(folder) / "sidecar.sqlite"
        with server(binary, path, "--capture-content", "--retain-days", "365") as base:
            def check(sql, evidence):
                status, result = send(base, "/api/sidecar/check-sqlite-proposal",
                                      dict(request=body, sql=sql, sources=evidence))
                assert status == 200
                return result
            verify_spelling(base)
            bad = check(SQL, sources)
            assert bad == dict(status="unknown_column", column="total", declared_in=[0],
                               tables=["orders", "customers"])
            assert check("SELECT total FROM orders", sources)["status"] == "prepared"
            for query, evidence in [(SQL, []), (SQL, mismatched), (SQL, sources * 2),
                                    ("SELECT a FROM absent", sources), ("DELETE FROM orders", sources),
                                    ("SELECT total FROM orders; SELECT 1", sources)]:
                assert check(query, evidence)["status"] == "unassessed"
            assert get(base, "health")["coverage"]["traces"] == 0
            other, _ = inputs()
            other["tools"][0]["function"]["name"] = "search"
            packet = export(span(1, body, sources, SQL), span(2, body, sources, SQL),
                            span(3, body, sources, "SELECT total FROM orders"),
                            span(4, other, sources, SQL), span(5, body, mismatched, SQL))
            send_traces(base, packet)
            send_traces(base, packet)
            card, = get(base, "findings", kind="sqlite_column")["rows"]
            assert card["occurrences"] == card["traces"] == 2
            detail = card["evidence"]["detail"]
            assert detail["tables"] == bad["tables"] and detail["declared_in"] == [0]
            assert detail["argument_pointer"] == "/sql" and detail["sql"] == SQL
            assert [s["fragment"] for s in detail["sources"]] == [s["fragment"] for s in sources]
            if browser:
                subprocess.run(["node", Path(__file__).with_name("sqlite-proposal-browser.mjs"),
                                base, card["id"]], check=True)
        with sqlite3.connect(path) as db:
            db.execute("DELETE FROM observations WHERE kind='sqlite_column'")
            db.execute("PRAGMA user_version=50")
        with server(binary, path, "--capture-content", "--retain-days", "365") as base:
            assert get(base, "findings", kind="sqlite_column")["rows"] == [card]
        with server(binary, Path(folder) / "redacted.sqlite", "--retain-days", "365") as base:
            send_traces(base, export(span(1, body, sources, SQL)))
            assert get(base, "findings", kind="sqlite_column")["rows"] == []


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
