"""Review an explicit abstention with an operator-configured search adapter."""

PROMPT = (
    "Review an application that declined to answer this question. "
    "Look for one passage that answers the exact question. The answer must match "
    "the requested entity, relation, date, scope and units. "
    "A nearby topic or a plausible answer from outside knowledge does not count. "
    "Prefer a supplied original passage when it suffices. "
    "Use one contiguous exact quote with enough surrounding words to support the answer "
    "and one short, exact answer span inside it. Do not paraphrase. "
    "If no source directly answers, return id 0 and empty strings."
)


def request_context(read, trace, abstention):
    """Return only a single retrieval whose query and documents bind to one request."""
    run = read("trace", id=trace)["trace"]
    if len(run["calls"]) != 2:
        return None
    search = next((c for c in run["calls"] if c.get("retrieval")), None)
    if search is None:
        return None
    reply = next(c for c in run["calls"] if c is not search)
    decisions = reply["decisions"]
    if (
        len(decisions) != 1
        or decisions[0]["kind"] != "model_output"
        or decisions[0]["outcome"] != abstention
    ):
        return None

    retrieval = search["retrieval"]
    docs = retrieval["documents"]
    count = (retrieval.get("reported_count") or {}).get("value")
    queries = [item for item in search["context"] if item["kind"] == "retrieval_query"]
    if count != len(docs) or not 1 <= len(docs) <= 5 or len(queries) != 1:
        return None
    question = queries[0].get("text")
    if not question or len(question) > 1000:
        return None

    snapshot = read("trace", id=trace, call=reply["id"])
    if snapshot["trace"]["calls"] != run["calls"]:
        return None
    evidence = snapshot.get("retrieval_evidence") or {}
    if (
        not evidence.get("request_evidence")
        or evidence.get("source_limit_reached")
        or evidence.get("unordered_retrievals")
    ):
        return None
    anchors = {
        s["item"]: s
        for s in evidence["sources"]
        if s["retrieval_call"] == search["id"] and s["location"]["status"] == "unique"
    }
    if queries[0]["id"] not in anchors:
        return None
    original = []
    for doc in docs:
        identity = (doc.get("document_identity") or {}).get("id")
        passage = doc.get("text")
        anchor = anchors.get(doc["id"])
        if (
            not identity
            or not passage
            or len(passage) > 1800
            or not anchor
            or doc.get("availability") != "included"
        ):
            return None
        original.append({"id": identity, "text": passage, "capture": anchor})
    if len({doc["id"] for doc in original}) != len(original):
        return None
    return {
        "trace": trace,
        "call": reply["id"],
        "search_call": search["id"],
        "question": question,
        "original": original,
        "answer": decisions[0]["outcome"],
    }


def compare(context, rows, call):
    """Screen previously unseen passages and verify their quoted evidence."""
    if not isinstance(rows, list) or len(rows) > 12:
        raise ValueError("The retrieval adapter must return up to 12 ranked passages.")
    original = context["original"]
    known_ids = {row["id"] for row in original}
    known_text = {row["text"] for row in original}
    candidates = []
    for rank, row in enumerate(rows, 1):
        if not isinstance(row, dict):
            raise ValueError("Invalid passage from retrieval adapter.")
        identity, passage = row.get("id"), row.get("text")
        if (
            not isinstance(identity, str)
            or not identity
            or len(identity) > 200
            or not isinstance(passage, str)
        ):
            raise ValueError("The retrieval adapter must return passage IDs and text.")
        if (
            len(candidates) == 7
            or identity in known_ids
            or passage in known_text
            or not 1 <= len(passage) <= 1800
        ):
            continue
        known_ids.add(identity)
        known_text.add(passage)
        candidates.append({"id": identity, "text": passage, "rank": rank})

    if not candidates:
        return None
    sources = original + candidates
    result = call(
        PROMPT,
        {
            "question": context["question"],
            "sources": [
                {
                    "id": index,
                    "placement": "alternate" if "rank" in row else "original",
                    "text": row["text"],
                }
                for index, row in enumerate(sources, 1)
            ],
        },
        {
            "type": "object",
            "properties": {
                "id": {"type": "integer", "enum": list(range(len(sources) + 1))},
                "quote": {"type": "string"},
                "answer_span": {"type": "string"},
            },
            "required": ["id", "quote", "answer_span"],
            "additionalProperties": False,
        },
        300,
    )
    chosen = result.get("id")
    quote, span = result.get("quote"), result.get("answer_span")
    if (
        type(chosen) is not int
        or not 1 <= chosen <= len(sources)
        or not isinstance(quote, str)
        or not isinstance(span, str)
    ):
        return None
    quote, span = quote.strip(), span.strip()
    source = sources[chosen - 1]
    if (
        not 24 <= len(quote) <= 900
        or not span
        or span not in quote
        or quote not in source["text"]
    ):
        return None
    if "rank" in source and any(quote in row["text"] for row in original):
        return None
    start = source["text"].index(quote)
    return {
        **source,
        "quote": quote,
        "answer_span": span,
        "bytes": [
            len(source["text"][:start].encode()),
            len(source["text"][: start + len(quote)].encode()),
        ],
    }
