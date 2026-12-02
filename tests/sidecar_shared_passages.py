"""Exercise the passage recommendation through OTLP, the dashboard and the replay CLI."""
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send, send_traces, server

LINE = "Mañana brings a different ferry to the northern islands."
ANSWER = "The lockers are upstairs. MAÑANA brings a different ferry to the northern islands!"

def conversation(n, subject, *, document=None, answer=ANSWER, user="usr", instruction=None):
    question = "Where is the " + subject + "?"
    doc = document or (subject + " information is available upstairs.")
    section = instruction or f"For example:\n{LINE}\nEnd of example."
    prompt = f"{section}\n{doc}\n{question}"
    call = span(n, {"messages":[{"role":"user","content":prompt}]}, answer,user=user)
    call["attributes"] += attrs({"gen_ai.input.messages":json.dumps([{"role":"user","parts":[{"type":"text","content":prompt}]}])})
    start = int(call["startTimeUnixNano"])
    call["endTimeUnixNano"] = str(start+1000)
    retrieval = dict(traceId=call["traceId"],spanId="3333333333333333",name="Retrieval",
        startTimeUnixNano=str(start-2000),endTimeUnixNano=str(start-1000),attributes=attrs({
            "openinference.span.kind":"RETRIEVER","input.value":question,
            "retrieval.documents.0.document.content":doc,
            "gen_ai.conversation.id":"thread-"+str(n),"a2context.user.id":user,
        }))
    return call,retrieval

def verify(binary,browser=False):
    with TemporaryDirectory() as tmp:
        path=Path(tmp)
        with server(binary,path/"lines.sqlite","--capture-content","--retain-days","365") as base:
            shared=f'If the source leaves this open, quote “{LINE}”'
            first=conversation(51,"entrance",instruction=shared,answer="At the entrance.")
            second=conversation(52,"tickets",instruction=shared)
            third=conversation(53,"garden",instruction="Different introduction: "+LINE)
            send_traces(base,export(*first,*second))
            row,=get(base,"findings",kind="shared_passage")["rows"]
            e=row["evidence"];design=e["detail"]["experiment"]
            assert design["section"]=="shared_line" and design["removed_line"]==shared
            plan=get(base,"shared-passage-plan",trace=e["trace_id"],call=e["call_id"])
            assert plan["case"]["interventions"][0]["replacement"]=="tickets information is available upstairs.\nWhere is the tickets?"
            send_traces(base,export(*third))
            results=get(base,"findings",kind="shared_passage")["rows"]
            changed,=[r for r in results if r["evidence"]["trace_id"]=="otlp:"+third[0]["traceId"]]
            assert changed["evidence"]["detail"]["experiment"]["section"]=="matched_text"
        db=path/"store.sqlite"
        with server(binary,db,"--capture-content","--retain-days","365") as base:
            cards=lambda: get(base,"findings",kind="shared_passage")["rows"]
            prior=conversation(31,"exit",answer="The exit is upstairs.")
            live=conversation(33,"locker")
            other=conversation(32,"cloakroom",user="different")
            send_traces(base,export(*live,*other))
            assert not cards()
            send_traces(base,export(prior[0]))
            assert not cards()
            send_traces(base,export(prior[1]))
            coverage=get(base,"shared-passage-coverage",user="usr")
            assert (coverage["total"],coverage["compared"],coverage["flagged"])==(2,1,1)
            card,=cards()
            detail=card["evidence"]["detail"]
            assert card["occurrences"]==1 and detail["peer"]["trace"]=="otlp:"+prior[0]["traceId"]
            assert detail["replays"]==[] and detail["experiment"]["section"]=="marked_example"
            plan=get(base,"shared-passage-plan",trace=card["evidence"]["trace_id"],call=card["evidence"]["call_id"])
            case=plan["case"]
            edited=case["interventions"][0]["replacement"]
            assert LINE not in edited and "locker information is available upstairs." in edited and "Where is the locker?" in edited
            for key in ("case","evidence"):
                (path/(key+".json")).write_text(json.dumps(plan[key]))
            runner=path/"runner.py"
            runner.write_text("import json,sys\ns=json.load(sys.stdin)['messages'][0]['content']\nprint(json.dumps(dict(kind='model_output',label='Model answer',outcome="+repr(ANSWER)+" if "+repr(LINE)+" in s else 'The lockers are upstairs.')))\n")
            subprocess.run([binary,"replay",path/"evidence.json",path/"case.json",path/"report.json","--",sys.executable,runner],check=True)
            report=json.loads((path/"report.json").read_text())
            send(base,"/api/replay-reports",report,expected=201)
            send(base,"/api/replay-reports",report,expected=200)
            measurement,=cards()[0]["evidence"]["detail"]["replays"]
            assert measurement["baseline"]["matched"]==3 and measurement["edited"]["matched"]==0
            wrong=deepcopy(report)
            wrong["variants"][0]["summary"]["matched"]=2
            send(base,"/api/replay-reports",wrong,expected=400)
            if browser:
                subprocess.run(["node",Path(__file__).with_name("shared-identifiers-browser.mjs"),base,"policy-workflow","shared_passage"],check=True)
            # A legitimate quote from the retrieved source must stay quiet.
            send_traces(base,export(*conversation(34,"harbour",document=LINE),*live))
            assert cards()[0]["occurrences"]==1
        with sqlite3.connect(db) as con:
            con.execute("delete from passage_inputs")
            con.execute("delete from observations where kind='shared_passage'")
            con.execute("pragma user_version=47")
        with server(binary,db,"--capture-content","--retain-days","365") as base:
            detail=cards()[0]["evidence"]["detail"]
            assert detail["replays"]==[measurement]
        with server(binary,path/"redacted.sqlite") as base:
            send_traces(base,export(*prior,*live))
            assert not cards()
    print("Verified passage evidence, scope, late retrieval, report verification, restart and redaction.")

if __name__=="__main__":
    verify(Path(sys.argv[1]).resolve(),"--browser" in sys.argv)
