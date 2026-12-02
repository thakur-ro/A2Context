"""Check a parameter example from capture through a six-proposal replay."""
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from sidecar_tool_reference_score import call
from check_sidecar import attrs, export, get, send, send_traces, server

FIELD = "catalog/id~key"
VALUE = "démo-123"
DESCRIPTION = f"Identifiant proposé, for example '{VALUE}'."
TOOL = {"type":"function","function":{"name":"lookup","parameters":{"type":"object",
        "properties":{FIELD:{"type":"string","description":DESCRIPTION}}}}}
MESSAGE = {"role":"user","content":"Find the current record."}
BODY = {"model":"fixture","messages":[MESSAGE],"tools":[TOOL]}


def proposal(i, body):
    span = call(i)
    part = {"type":"tool_call","name":"lookup","id":"lookup-1","arguments":json.dumps({FIELD:VALUE})}
    span["attributes"] += attrs({"a2context.request.body":json.dumps(body),
        "gen_ai.output.messages":json.dumps([{"role":"assistant","parts":[part]}])})
    return span


def check(binary, browser):
    with TemporaryDirectory() as tmp:
        folder = Path(tmp)
        db = folder/"capture.sqlite"
        flags = ("--capture-content","--retain-days","365")
        first = proposal(1,BODY)
        bodies = [dict(BODY,messages=[{"role":"tool","content":VALUE.upper()}]),
                  dict(BODY,instructions=f"Use {VALUE}"),dict(BODY,previous_response_id="prior"),
                  dict(BODY,tools=[TOOL,TOOL]), dict(BODY,messages=[])]
        for attribute in [{"enum":[VALUE]}, {"default":VALUE}, {"const":VALUE}, {"$ref":"#/a"}]:
            body = deepcopy(BODY)
            body["tools"][0]["function"]["parameters"]["properties"][FIELD].update(attribute)
            bodies.append(body)
        for description in [
            f"For example, 'first'. Default to '{VALUE}'.",
            f"Use 'first' or '{VALUE}' when required.",
            f"Such as 'first', then pass '{VALUE}' as a fallback.",
        ]:
            body = deepcopy(BODY)
            body["tools"][0]["function"]["parameters"]["properties"][FIELD]["description"] = description
            bodies.append(body)
        with server(binary,db,*flags) as base:
            packet = export(first,*(proposal(i,b) for i,b in enumerate(bodies,2)))
            send_traces(base,packet)
            send_traces(base,packet)
            card, = get(base,"findings",kind="argument_example")["rows"]
            assert card["occurrences"] == 1
            e = card["evidence"]
            detail = e["detail"]
            match, = detail["matches"]
            pointer = match["request_fragment"]["pointer"]
            assert pointer.endswith("/properties/catalog~1id~0key/description")
            assert match["argument_pointer"] == "/catalog~1id~0key"
            bounds = match["request_fragment"]["text_range"]
            assert DESCRIPTION.encode()[bounds["start_byte"]:bounds["end_byte"]].decode() == VALUE
            params = dict(trace=e["trace_id"],call=e["call_id"],decision=detail["decision"],field=FIELD)
            plan = get(base,"argument-example-plan",**params)
            assert json.loads(plan["request"]["attributes"]["a2context.request.body"]) == BODY
            for key in ("request","case"):
                (folder/key).write_text(json.dumps(plan[key]))
            if browser:
                subprocess.run(["node",Path(__file__).with_name("argument-example-browser.mjs"),base,card["id"]],check=True)
        runner = folder/"runner.py"
        runner.write_text("import json,sys\nbody=json.load(sys.stdin)\nschema=body['tools'][0]['function']['parameters']\n"
                          "value=schema['properties'][sys.argv[1]]['description'].split(chr(39))[1]\n"
                          "print(json.dumps(dict(kind='tool_call',label='lookup',outcome={sys.argv[1]:value})))")
        subprocess.run([binary,"shadow",folder/"request",folder/"case",folder/"report","--",
                        sys.executable,runner,FIELD],check=True,stdout=subprocess.DEVNULL)
        report = json.loads((folder/"report").read_text())
        assert report["baseline_summary"]["matched"] == 3
        assert report["effects"][0]["summary"]["matched"] == 0
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE kind='argument_example'")
            con.execute("PRAGMA user_version=44")
        with server(binary,db,*flags) as base:
            assert get(base,"findings",kind="argument_example")["rows"] == [card]
        list_body = deepcopy(BODY)
        description = f'Région. For example, "nord", "sud", or "{VALUE}". Default to "unknown".'
        list_body["tools"][0]["function"]["parameters"]["properties"][FIELD]["description"] = description
        with server(binary,db,*flags) as base:
            send_traces(base,export(proposal(30,list_body)))
            cards = get(base,"findings",kind="argument_example")["rows"]
            assert len(cards) == 2
            listed, = [c for c in cards if c["id"] != card["id"]]
            match, = listed["evidence"]["detail"]["matches"]
            bounds = match["request_fragment"]["text_range"]
            assert description.encode()[bounds["start_byte"]:bounds["end_byte"]].decode() == VALUE
        with sqlite3.connect(db) as con:
            con.execute("DELETE FROM observations WHERE group_id=?", (listed["id"],))
            assert con.execute("SELECT changes()").fetchone() == (1,)
            con.execute("PRAGMA user_version=45")
        with server(binary,db,*flags) as base:
            assert get(base,"findings",kind="argument_example")["rows"] == cards
        flat = {"type":"function","name":"lookup","parameters":{"properties":{FIELD:{"examples":[VALUE]}}}}
        with server(binary,folder/"structured.sqlite",*flags) as base:
            send_traces(base,export(proposal(15,{"tools":[flat],"input":"Find the current record."})))
            structured, = get(base,"findings",kind="argument_example")["rows"]
            matched, = structured["evidence"]["detail"]["matches"]
            assert matched["request_fragment"] == {"pointer":"/tools/0/parameters/properties/catalog~1id~0key/examples/0",
                    "text_range":{"start_byte":0,"end_byte":len(VALUE.encode())}}
        with server(binary,folder/"redacted.sqlite","--retain-days","365") as base:
            send_traces(base,export(first))
            assert not get(base,"findings",kind="argument_example")["rows"]
            send(base,"/api/sidecar/argument-example-plan",expected=404)


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(),"--browser" in sys.argv[2:])
