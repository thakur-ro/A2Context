"""Verify source-edit trials and count each captured call once across repeated reports."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_context_claims import span
from check_sidecar import attrs, export, get, send, send_traces, server

DESCRIPTION = "Look up the order. Use fetch_stores to choose a store."
TOOL = {"type":"function","function":{"name":"lookup","description":DESCRIPTION,"parameters":{"type":"object"}}}

def attach(binary, base, directory, response, report_id):
    case = response["case"]
    case.update(id=report_id,samples=2)
    def save(name, data):
        path=directory/(report_id+"-"+name+".json")
        path.write_text(json.dumps(data))
        return path
    evidence=save("evidence",response["evidence"])
    specification=save("case",case)
    prefix=directory/report_id
    plan=prefix.with_suffix(".plan")
    subprocess.run([binary,"plan-replay",evidence,specification,plan],check=True,capture_output=True)
    batch=json.loads(plan.read_text())
    for arm in batch["conditions"]:
        edited=bool(arm["context_ids"])
        outcome={"kind":"tool_call","label":"lookup","outcome":{"id":1}} if edited else {
            "kind":"model_output","label":"Model answer","outcome":"I cannot look that up."}
        arm["trials"]=[{"status":"completed","choice":outcome}]*2
        del arm["body"]
    trials=save("trials",{k:batch[k] for k in ("version","plan_id","conditions")})
    report=prefix.with_suffix(".report")
    subprocess.run([binary,"score-replay",evidence,specification,trials,report],check=True,capture_output=True)
    body=json.loads(report.read_text())
    send(base,"/api/replay-reports",body,expected=201)
    send(base,"/api/replay-reports",body,expected=200)

def verify(binary):
    with TemporaryDirectory() as tmp:
        folder=Path(tmp)
        database=folder/"data.sqlite"
        flags=("--capture-content","--retain-days","365")
        request={"messages":[{"role":"user","content":"Where is my order?"}],"tools":[TOOL]}
        captured=span(12,request,"I cannot look that up.")
        captured["attributes"]+=attrs({"gen_ai.tool.definitions":json.dumps([TOOL])})
        query={"trace":"otlp:"+captured["traceId"],"call":captured["spanId"]}
        def check_card(base):
            card,=get(base,"findings",kind="replay")["rows"]
            assert card["catalog_edit_calls"]=={"tested":1,"complete":1,"only_after":1}
            edit=card["evidence"]["detail"]["catalog_edit"]
            assert edit["edited_tools"]=={"lookup":2} and not edit["original_tools"]
            assert edit["sentence"]=="Use fetch_stores to choose a store."
        with server(binary,database,*flags) as base:
            send_traces(base,export(captured))
            response=get(base,"catalog-edit-plan",**query)
            for name in ("first","repeat"):
                attach(binary,base,folder,response,name)
            check_card(base)
        with sqlite3.connect(database) as db:
            db.execute("update observations set detail=json_remove(detail,'$.catalog_edit') where kind='replay'")
            db.execute("pragma user_version=49")
        with server(binary,database,*flags) as base:
            check_card(base)
        with server(binary,folder/"redacted.sqlite") as base:
            send_traces(base,export(captured))
            status,body=send(base,"/api/sidecar/catalog-edit-plan?trace="+query["trace"]+"&call="+query["call"],expected=404)
            assert DESCRIPTION not in str(body)

if __name__=="__main__":
    verify(Path(sys.argv[1]).resolve())
