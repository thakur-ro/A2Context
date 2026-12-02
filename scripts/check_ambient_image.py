"""Check the receiver and optional companion images with a loopback model fixture."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
from threading import Thread
import time
from urllib.error import URLError
from urllib.request import urlopen
from uuid import uuid4

from check_sidecar import attrs, export, send_traces


RECEIVER = "http://127.0.0.1:8040"
AMBIENT = "http://127.0.0.1:8041/api/sidecar/ambient?workflow=policy-workflow"
TRACE = "f" * 32
INPUT = "Reply with the order number only."
OUTPUT = "Order 78492 arrived yesterday."


class Model(BaseHTTPRequestHandler):
    calls = 0

    def log_message(self, *_args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        submitted = json.loads(request["messages"][1]["content"])
        roles = {item["role"]: key for key, item in submitted["captured_evidence"].items()}
        type(self).calls += 1
        if "proposal" in submitted:
            requirement = roles["user"]
            assert requirement in submitted["answer_requirements"]
            answer = {"supported": True, "requirement": requirement}
        else:
            answer = dict(status="investigate", title="Check why the reply includes shipping status",
                          observation="The reply included a shipping update when the user requested only an order number.",
                          question="Which instruction specifies the reply format?",
                          check=dict(method="compare", target="the requested format and the provider output",
                                     signal="text other than the order number"),
                          support=[roles["model_output"], roles["user"]])
        response = json.dumps(dict(choices=[dict(message=dict(content=json.dumps(answer)))],
                                   usage=dict(prompt_tokens=70, completion_tokens=11))).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


def wait_for(url, ready):
    for _ in range(120):
        try:
            with urlopen(url, timeout=2) as response:
                state = json.load(response)
            if ready(state):
                return state
        except (URLError, TimeoutError):
            pass
        time.sleep(0.25)
    raise RuntimeError("Timed out waiting for " + url)


def probe(restart):
    with ThreadingHTTPServer(("127.0.0.1", 8042), Model) as upstream:
        thread = Thread(target=upstream.serve_forever, daemon=True)
        thread.start()
        try:
            if not restart:
                wait_for(RECEIVER + "/api/sidecar/health", lambda state: state["content_capture"])

                def message(role, text):
                    return json.dumps([dict(role=role, parts=[dict(type="text", content=text)])])

                now = time.time_ns()
                send_traces(RECEIVER, export(dict(traceId=TRACE, spanId="1" * 16, name="chat",
                    startTimeUnixNano=str(now), endTimeUnixNano=str(now + 1), attributes=attrs({
                        "gen_ai.operation.name": "chat", "gen_ai.request.model": "fixture",
                        "gen_ai.input.messages": message("user", INPUT),
                        "gen_ai.output.messages": message("assistant", OUTPUT),
                    }))))
            view = wait_for(AMBIENT, lambda state: state["briefs"])
            card, = view["briefs"]
            assert card["trace"] == "otlp:" + TRACE and card["status"] == "investigate", view
            assert card["analysis_lag_ms"] >= 0, card
            receipts = card["evidence"][0]["excerpts"]
            assert {item["excerpt"] for item in receipts} == {INPUT, OUTPUT}, receipts
            assert [item["excerpt"] for item in receipts if item.get("requirement")] == [INPUT], receipts
            assert view["model_usage_today"] == {
                "models": [{"model": "fixture", "reported_calls": 2, "input_tokens": 140, "output_tokens": 22}],
                "unreported_calls": 0,
            }, view
            assert Model.calls == (0 if restart else 2), Model.calls
        finally:
            upstream.shutdown()
            thread.join()


def docker(*args):
    subprocess.run(["docker", *args], check=True)


@contextmanager
def service(name, *args):
    docker("run", "--detach", "--name", name, "--read-only", "--cap-drop", "ALL",
           "--security-opt", "no-new-privileges", *args)
    try:
        yield
    except Exception:
        subprocess.run(["docker", "logs", "--tail", "25", name], check=False)
        raise
    finally:
        docker("rm", "--force", name)


def check(receiver, companion, client):
    tag = "a2context-ambient-check-" + uuid4().hex
    state, collect, gateway = (tag + suffix for suffix in ("-state", "-receiver", "-companion"))
    scripts = Path(__file__).resolve().parent
    docker("volume", "create", state)
    try:
        with service(collect, "--network", "none", "--tmpfs", "/state:uid=10001,gid=10001,mode=0700",
                     receiver, "--db", "/state/evidence.sqlite", "--capture-content"):
            namespace = "container:" + collect
            for phase in ("initial", "restart"):
                with service(gateway, "--network", namespace, "--mount", f"type=volume,src={state},dst=/state",
                             companion, "--model", "fixture", "--scan-seconds", "1", "--endpoint",
                             "http://127.0.0.1:8042/v1/chat/completions"):
                    docker("run", "--rm", "--network", namespace, "--read-only", "--mount",
                           f"type=bind,src={scripts},dst=/checks,readonly", client,
                           "python", "-B", "/checks/check_ambient_image.py", "--probe", phase)
    finally:
        docker("volume", "rm", state)
    print("PASS companion image · shared loopback, exact receipts, usage and restart without repeat inference")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--receiver", default="a2context:local")
    parser.add_argument("--companion", default="a2context-ambient:local")
    parser.add_argument("--client", default="python:3.12-slim")
    parser.add_argument("--probe", choices=("initial", "restart"), help=argparse.SUPPRESS)
    args = parser.parse_args()
    if not __debug__:
        sys.exit("Run with Python assertions enabled.")
    if args.probe:
        probe(args.probe == "restart")
    else:
        check(args.receiver, args.companion, args.client)
