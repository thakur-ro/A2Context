"""Verify a proposed integer against the label in the user message and the captured tool schema."""
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_reference_score import call
from check_sidecar import attrs, export, get, send, send_traces, server

FIELD = "zone/id"
DESCRIPTION = "Région. Use 1 for North West, 2 for South, and 3 for Central."
TOOL = {"type":"function","function":{"name":"find_routes","parameters":{"properties":{
    FIELD:{"type":"integer","enum":[1,2,3],"description":DESCRIPTION}}}}}
TEXT = "Voyage à North West, please."
BODY = {"messages":[{"role":"user","content":TEXT}],"tools":[TOOL]}


def proposal(number, body, code):
    span = call(number)
    output = {"type":"tool_call","name":"find_routes","id":"route","arguments":{FIELD:code}}
    span["attributes"] += attrs({"a2context.request.body":json.dumps(body),
        "gen_ai.output.messages":json.dumps([{"role":"assistant","parts":[output]}])})
    return span


def message(text):
    return dict(BODY,messages=[{"role":"user","content":text}])


def check(binary, browser):
    with TemporaryDirectory() as folder:
        db = Path(folder)/"mapping.sqlite"
        flags = ("--capture-content","--retain-days","365")
        excluded = [proposal(2,BODY,1),proposal(3,BODY,"2"),proposal(4,BODY,False),
                    proposal(5,message("South or North West"),3), proposal(6,message("avoid North West"),2),
                    proposal(7,message("North Western"),2),proposal(8,dict(BODY,tools=[TOOL,TOOL]),2),
                    proposal(9,dict(BODY,previous_response_id="previous"),2),
                    proposal(10,dict(BODY,messages=BODY["messages"]*2),2)]
        for n,description in enumerate(["Use 1 for North West.", "1 for North West, 2 for North West.",
                                       "1 for North West, 1 for South.", "-1 for North West, 2 for South."],11):
            body = deepcopy(BODY)
            body["tools"][0]["function"]["parameters"]["properties"][FIELD]["description"] = description
            excluded.append(proposal(n,body,2))
        with server(binary,db,*flags) as base:
            def before_dispatch(body, args):
                return send(base,"/api/sidecar/check-proposal",{
                    "request":body,"tool":"find_routes","arguments":args,"check_mappings":True})[1]["numeric_mapping"]
            report = before_dispatch(BODY,json.dumps({FIELD:2}))
            assert report["assessed_fields"] == 1 and len(report["disagreements"]) == 1
            assert before_dispatch(BODY,{FIELD:1}) == {"assessed_fields":1,"disagreements":[]}
            assert before_dispatch(message("Look up a route"),{FIELD:2}) == {"assessed_fields":0,"disagreements":[]}
            assert get(base,"health")["coverage"]["traces"] == 0
            packet = export(proposal(1,BODY,2),proposal(31,BODY,3),*excluded)
            send_traces(base,packet)
            send_traces(base,packet)
            card, = get(base,"findings",kind="argument_mapping")["rows"]
            assert card["occurrences"] == card["traces"] == 2
            detail = card["evidence"]["detail"]
            live = before_dispatch(BODY,{FIELD:detail["proposed"]})["disagreements"][0]
            assert all(detail[key] == value for key,value in live.items())
            assert detail["argument_pointer"] == "/zone~1id"
            assert detail["documented"] == 1 and detail["proposed"] in (2,3)
            for key,text,pointer,want in [
                ("source",DESCRIPTION,"/tools/0/function/parameters/properties/zone~1id/description","1 for North West"),
                ("mention",TEXT,"/messages/0/content","North West")]:
                witness = detail[key]
                assert text.encode()[slice(*witness["bytes"])].decode() == witness["text"] == want
                assert witness["pointer"] == pointer
            if browser:
                subprocess.run(["node",Path(__file__).with_name("argument-mapping-browser.mjs"),base,card["id"]],check=True)
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind='argument_mapping'")
            con.execute("PRAGMA user_version=46")
        with server(binary,db,*flags) as base:
            assert get(base,"findings",kind="argument_mapping")["rows"] == [card]
        with server(binary,Path(folder)/"redacted.sqlite","--retain-days","365") as base:
            send_traces(base,export(proposal(1,BODY,2)))
            assert not get(base,"findings",kind="argument_mapping")["rows"]


if __name__=="__main__":
    check(Path(sys.argv[1]).resolve(),"--browser" in sys.argv[2:])
