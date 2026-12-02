"""Verify a source-bound expansion, its stopping rule and the exact cell in the UI receipt."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from sidecar_retrieval_order import conversation, ROWS
from check_sidecar import attrs, export, get, send_traces, server

EXTRA = 'Fiche {"city":"Montréal","population":"750"}'


def check(binary):
    with TemporaryDirectory() as tmp:
        db = Path(tmp)/"store.sqlite"
        log = Path(tmp)/"calls.jsonl"
        def run(budget):
            return subprocess.run([binary,"review-retrieval-expansion",db,"policy-workflow","local",str(budget),
                                   "--",sys.executable,__file__,"sample",log],check=True,capture_output=True,text=True)
        def pair(n, *, row=EXTRA, **kw):
            model,retrieval = conversation(n,**kw)
            retrieval["attributes"] += attrs({"retrieval.documents.2.document.id":"extra",
                                               "retrieval.documents.2.document.content":row})
            return model,retrieval
        with server(binary,db,"--capture-content") as base:
            first,source = pair(31)
            send_traces(base,export(first))
            run(6)
            assert not log.exists()
            send_traces(base,export(source))
            run(5)
            assert not log.exists()
            run(6)
            card, = get(base,"findings",kind="replay")["rows"]
            evidence = card["evidence"]["detail"]["retrieval_expansion"]
            assert (evidence["original"],evidence["expanded"],evidence["included"],evidence["added"],evidence["trials"]) == ("300","750",2,1,2)
            cell, = evidence["matches"]
            assert cell["document"]=="extra" and cell["field"]=="population"
            assert json.loads(EXTRA.encode()[slice(*cell["bytes"])]) == cell["value"] == "750"
            assert cell["origin"]["span_id"]==source["spanId"]
            previous, = evidence["original_matches"]
            assert previous["row"] == ROWS[0] and previous["value"] == "300"
            assert len(log.read_text().splitlines())==6
            send_traces(base,export(first,source))
            controls=[pair(32,question="Which total stayed unchanged?"),pair(33,row=ROWS[0]),
                      pair(34,separator=" OTHER MATERIAL "),pair(35,row='Fiche {"x":123,"x":456}')]
            send_traces(base,export(*(s for pair_ in controls for s in pair_)))
            result=run(12)
            assert len(log.read_text().splitlines())==7
            assert json.loads(result.stdout.splitlines()[-1])["reserved_proposals"]==7
            assert len(get(base,"findings",kind="replay")["rows"])==1
        with sqlite3.connect(db) as con:
            con.execute("update observations set detail=json_remove(detail,'$.retrieval_expansion.original_matches') where kind='replay'")
            con.execute("pragma user_version=58")
        with server(binary,db,"--capture-content") as base:
            run(13)
            assert len(log.read_text().splitlines())==7
            assert get(base,"findings",kind="replay")["rows"] == [card]
            repeat = pair(36,question="What is the population recorded here?")
            different = pair(37,question="What population was recorded?",row=EXTRA.replace("Montréal","Ottawa"))
            send_traces(base,export(*repeat,*different))
            run(19)
            cards=get(base,"findings",kind="replay")["rows"]
            assert sorted(c["threads"] for c in cards)==[1,2]
            merged, = [c for c in cards if c["id"]==card["id"]]
            assert merged["occurrences"]==2
            examples=get(base,"occurrences",group=merged["id"],by_thread=1)["rows"]
            assert {e["thread"] for e in examples}=={"thread-31","thread-36"}
        with server(binary,Path(tmp)/"metadata.sqlite") as base:
            send_traces(base,export(first,source))
            assert not get(base,"findings",kind="replay")["rows"]


if __name__=="__main__":
    if sys.argv[1]=="sample":
        body=json.load(sys.stdin)
        text=body["messages"][0]["content"]
        with Path(sys.argv[2]).open("a") as f: print(json.dumps(text),file=f)
        print(json.dumps(dict(kind="model_output",label="Model answer",
                              outcome="750" if '"population":"750"' in text and "unchanged" not in text else "300")))
    else:
        check(Path(sys.argv[1]).resolve())
