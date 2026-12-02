"""Check numbered passage evidence and its behavior with incomplete or ambiguous captures."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send_traces, server

QUESTION = "Which collection contains the sketch?"
PHRASE = "the café kept the original sketch"
ANSWER = "The archive says the café kept the original sketch [2].\n\n[1]: A local note."


def example(n, answer=ANSWER, question=QUESTION, first="In Zürich, the café kept the original sketch after renovation.",
            second="A different collection held the painting.", extra=""):
    docs = [first, second]
    prompt = f"Answer from the sources.\nSource 1:\n{docs[0]}\nSource 2:\n{docs[1]}\n{extra}Question: {question}"
    call = span(n, {"messages": [{"role": "user", "content": prompt}]}, answer)
    start = int(call["startTimeUnixNano"])
    fields = {"openinference.span.kind": "RETRIEVER", "input.value": question}
    for i, doc in enumerate(docs):
        fields[f"retrieval.documents.{i}.document.id"] = "collection-" + str(i)
        fields[f"retrieval.documents.{i}.document.content"] = doc
    retrieval = dict(traceId=call["traceId"], spanId="3333333333333333", name="Search",
                     startTimeUnixNano=str(start-2000), endTimeUnixNano=str(start-1000), attributes=attrs(fields))
    return call, retrieval, prompt


def verify(binary, browser):
    with TemporaryDirectory() as tmp:
        db = Path(tmp) / "local.sqlite"
        flags = ("--capture-content", "--retain-days", "365")
        call, retrieval, prompt = example(1)
        def cards():
            return get(base, "findings", kind="citation_passage")["rows"]
        with server(binary, db, *flags) as base:
            send_traces(base, export(call))
            assert not cards()
            send_traces(base, export(retrieval))
            send_traces(base, export(call, retrieval))
            card, = cards()
            d = card["evidence"]["detail"]
            def fragment(text, key):
                a, b = key
                return text.encode()[a:b].decode()
            assert fragment(prompt, d["source_phrase_bytes"]) == PHRASE
            assert fragment(ANSWER, d["reply_phrase_bytes"]) == PHRASE
            assert fragment(ANSWER, d["citation_bytes"]) == "[2]"
            assert fragment(ANSWER, d["claim_bytes"]) == d["claim"]
            assert fragment(prompt, d["cited"]["bytes"]) == d["cited"]["excerpt"]
            assert d["located"]["id"] == "collection-0" and d["cited"]["retrieval_call"] == retrieval["spanId"]
            for n, options in enumerate([{"answer": ANSWER.replace("[2]", "[1]")},
                    {"answer": ANSWER.replace("[2]", "[2], [1]")},
                    {"answer": f"Source 1 supports the answer.\n\n| {PHRASE} [2] |\n\n[2]: A note from the table."},
                    {"answer": f"Source 1 supports the answer.\n\n| {PHRASE} [2] |\n\n**[2]:** A note from the table."},
                    {"first": f"In Zürich, {PHRASE}. [2] The accession was confirmed."},
                    {"answer": f'Source [1]: "{PHRASE}" Source [2]: "a different collection."'}, {"question": PHRASE + "?"},
                    {"second": PHRASE + " despite the weather."}, {"extra": "Source 2:\nUnbound text.\n"}], 2):
                c, r, _ = example(n, **options)
                send_traces(base, export(c,r))
            only, = cards()
            assert only["occurrences"] == 1
            if browser:
                subprocess.run(["node", Path(__file__).with_name("citation-passage-browser.mjs"), base, card["id"]], check=True)
        with sqlite3.connect(db) as con:
            con.execute("delete from observations where kind='citation_passage'")
            con.execute("pragma user_version=71")
        with server(binary, db, *flags) as base:
            assert cards()[0]["evidence"]["detail"] == d
        with server(binary, Path(tmp) / "private.sqlite", "--retain-days", "365") as base:
            send_traces(base, export(call, retrieval))
            assert not cards()


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(), "--browser" in sys.argv)
