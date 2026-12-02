"""Serve the dashboard and an optional model partner on one loopback origin."""

import argparse
from http.client import HTTPConnection, HTTPSConnection, HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import ipaddress
import json
import os
from pathlib import Path
from threading import BoundedSemaphore, Thread
from urllib.parse import parse_qs, urlsplit
from .analyst import Analyst, AnalystError


def loopback(host):
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return host == "localhost"


def load_probe(path, keys, ambient):
    probe = json.loads(path.read_text())
    if (not isinstance(probe, dict) or set(probe) != keys
            or any(not isinstance(value, str) or not value.strip() or len(value) > 1000 for value in probe.values())):
        raise ValueError
    endpoint = urlsplit(probe["endpoint"])
    if (endpoint.scheme != "http" or not endpoint.hostname or not loopback(endpoint.hostname)
            or endpoint.username is not None or endpoint.query or endpoint.fragment
            or not endpoint.path or not endpoint.port or not ambient):
        raise ValueError
    return probe


class Dashboard(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body, mime="application/json", csp=None):
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        if csp:
            self.send_header("Content-Security-Policy", csp)
        self.end_headers()
        self.wfile.write(body)

    def error(self, status, message):
        self.reply(status, json.dumps({"message": message}).encode())

    def handle_dashboard(self):
        config = self.server.config
        port = self.server.server_port
        host = self.headers.get("Host")
        if (
            host not in {f"127.0.0.1:{port}", f"localhost:{port}"}
            or self.headers.get("Origin", f"http://{host}") != f"http://{host}"
            or self.headers.get("Sec-Fetch-Site") == "cross-site"
        ):
            return self.error(403, "Open the dashboard on its loopback origin.")
        if not self.path.startswith("/") or self.path.startswith("//"):
            return self.error(400, "Invalid path.")
        if (
            self.command == "GET"
            and self.path.split("?")[0] == "/api/sidecar/chat-config"
        ):
            return self.reply(
                200,
                json.dumps(
                    {
                        "models": [] if self.server.analyst else config.model,
                        "ambient": self.server.analyst is not None,
                    }
                ).encode(),
            )
        if self.server.analyst and urlsplit(self.path).path == "/api/sidecar/ambient":
            return self.ambient_request()
        partner = self.path == "/api/chat/completions" and self.command == "POST"
        if (
            self.command == "POST"
            and not partner
            and self.path.split("?")[0]
            not in {"/api/sidecar/preview", "/api/pending", "/api/context-comparison"}
        ):
            return self.error(405, "Send writes and telemetry to the sidecar.")
        if partner and self.server.analyst:
            return self.error(405, "Ask the ambient analyst about a workflow.")
        if partner and not self.server.slots.acquire(blocking=False):
            return self.error(429, "Both partner requests are busy.")
        try:
            body = None
            headers = {}
            if self.command == "POST":
                length = int(self.headers.get("Content-Length", "-1"))
                if not 0 <= length <= (131072 if partner else 2097152):
                    return self.error(413, "Invalid request size.")
                body = self.rfile.read(length)
                headers["Content-Type"] = "application/json"
            if partner:
                data = json.loads(body)
                if not isinstance(data, dict) or data.get("model") not in config.model:
                    return self.error(400, "Select a configured model.")
                messages = data.get("messages")
                if (
                    not isinstance(messages, list)
                    or not 1 <= len(messages) <= 8
                    or any(
                        not isinstance(m, dict)
                        or m.get("role") not in ("system", "user", "assistant")
                        or not isinstance(m.get("content"), str)
                        for m in messages
                    )
                ):
                    return self.error(400, "Invalid chat messages.")
                max_tokens = data.get("max_tokens", 450)
                if type(max_tokens) is not int or max_tokens < 1:
                    return self.error(400, "Invalid response token limit.")
                body = json.dumps(
                    {
                        "model": data["model"],
                        "messages": messages,
                        "max_tokens": min(max_tokens, 450),
                    }
                ).encode()
                if self.server.key:
                    headers["Authorization"] = "Bearer " + self.server.key
            endpoint = config.endpoint if partner else config.sidecar
            connection = (
                HTTPSConnection if endpoint.scheme == "https" else HTTPConnection
            )
            upstream = connection(
                endpoint.hostname, endpoint.port, timeout=55 if partner else 20
            )
            try:
                upstream.request(
                    self.command, endpoint.path if partner else self.path, body, headers
                )
                response = upstream.getresponse()
                # Keep model errors and upstream credentials out of the browser.
                if partner and response.status != 200:
                    return self.error(
                        502, f"Model endpoint returned HTTP {response.status}."
                    )
                limit = 1048576 if partner else 16777216
                result = response.read(limit + 1)
                if len(result) > limit:
                    return self.error(502, "Response exceeded the gateway limit.")
                self.reply(
                    response.status,
                    result,
                    response.getheader("Content-Type", "application/json"),
                    response.getheader("Content-Security-Policy"),
                )
            finally:
                upstream.close()
        except (ValueError, TypeError):
            self.error(400, "Invalid request.")
        except (OSError, HTTPException):
            self.error(502, "Could not reach the configured service.")
        finally:
            if partner:
                self.server.slots.release()

    def ambient_request(self):
        analyst = self.server.analyst
        try:
            if self.command == "GET":
                fields = parse_qs(urlsplit(self.path).query)
                if set(fields) - {"workflow", "trace", "offset"}:
                    return self.error(
                        400, "Select a workflow scope for ambient analysis."
                    )
                workflow = fields.get("workflow", [None])[0]
                trace = fields.get("trace", [None])[0]
                if trace is not None and (not workflow or not trace.strip() or len(trace) > 256):
                    return self.error(400, "Select a workflow and a recommendation trace.")
                if "offset" in fields:
                    offset = int(fields["offset"][0])
                    if not trace or not 0 <= offset <= 2**31 - 1:
                        return self.error(400, "Select a recommendation trace and a valid occurrence offset.")
                    result = analyst.queue.occurrences(workflow, trace, offset)
                else:
                    result = analyst.view(workflow, trace)
            else:
                length = int(self.headers.get("Content-Length", "-1"))
                if not 0 < length <= 8192:
                    return self.error(413, "Invalid question size.")
                data = json.loads(self.rfile.read(length))
                if (
                    not isinstance(data, dict)
                    or not all(
                        isinstance(data.get(k), str) and data[k].strip()
                        for k in ("workflow", "question")
                    )
                    or len(data["question"]) > 1200
                ):
                    return self.error(
                        400,
                        "Specify a workflow and a question of up to 1,200 characters.",
                    )
                history = data.get("history", [])
                if (
                    not isinstance(history, list)
                    or len(history) > 3
                    or any(
                        not isinstance(row, dict)
                        or any(
                            not isinstance(row.get(k), str) or len(row[k]) > 1200
                            for k in ("question", "answer")
                        )
                        for row in history
                    )
                ):
                    return self.error(400, "Invalid conversation history.")
                trace = data.get("trace")
                if trace is not None and (not isinstance(trace, str) or not trace.strip() or len(trace) > 256):
                    return self.error(400, "Invalid recommendation trace.")
                result = analyst.answer(data["workflow"], data["question"], history, trace=trace)
            self.reply(200, json.dumps(result).encode())
        except AnalystError as exc:
            self.error(503, str(exc))
        except (ValueError, TypeError):
            self.error(400, "Invalid question.")
        except (OSError, HTTPException):
            self.error(
                502, "The analyst could not reach the evidence or model service."
            )

    do_GET = handle_dashboard
    do_POST = handle_dashboard


def main(ambient_default=True):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sidecar", type=urlsplit, default="http://127.0.0.1:8040")
    parser.add_argument(
        "--endpoint",
        type=urlsplit,
        default="http://127.0.0.1:11434/v1/chat/completions",
        help="Full chat completions URL",
    )
    parser.add_argument("--model", action="append", required=True)
    parser.add_argument("--port", type=int, default=8041)
    parser.add_argument(
        "--ambient-state",
        default=".a2context/ambient.sqlite" if ambient_default else None,
        help="Start a background analyst and save its briefings and usage in this SQLite file.",
    )
    parser.add_argument("--scan-seconds", type=int, default=30)
    parser.add_argument("--daily-calls", type=int, default=96)
    parser.add_argument(
        "--retrieval-probe",
        type=Path,
        metavar="CONFIG.json",
        help="Review explicit abstentions against a configured local search adapter.",
    )
    parser.add_argument(
        "--entity-reference", type=Path, metavar="CONFIG.json",
        help="Verify selected tool identifiers with a configured read-only local reference.",
    )
    parser.add_argument(
        "--source-gap", type=Path, metavar="CONFIG.json",
        help="Check incomplete replies against named records from an approved local source.",
    )
    config = parser.parse_args()
    for name, fields in (("retrieval_probe", {"abstention"}), ("entity_reference", {"lookup_tool", "version"}),
                         ("source_gap", {"version"})):
        if path := getattr(config, name):
            try:
                setattr(config, name, load_probe(path, fields | {"workflow", "endpoint"}, config.ambient_state))
            except (ValueError, OSError):
                parser.error(f"Use --{name.replace('_', '-')} with workflow, a loopback HTTP endpoint and "
                             f"{', '.join(sorted(fields))}. Ambient mode must be enabled.")
    if config.scan_seconds < 1 or config.daily_calls < 1:
        parser.error("Use positive scan and model-call limits.")
    for endpoint in (config.sidecar, config.endpoint):
        if (
            not endpoint.hostname
            or endpoint.username
            or endpoint.password
            or endpoint.query
            or endpoint.fragment
            or not (
                endpoint.scheme == "https"
                or (endpoint.scheme == "http" and loopback(endpoint.hostname))
            )
        ):
            parser.error(
                "Use HTTPS or loopback HTTP endpoints without embedded credentials."
            )
    if not loopback(config.sidecar.hostname) or config.sidecar.path.strip("/"):
        parser.error("--sidecar must be a loopback origin.")
    with ThreadingHTTPServer(("127.0.0.1", config.port), Dashboard) as server:
        server.config = config
        server.key = os.environ.get("A2CONTEXT_CHAT_KEY") or os.environ.get(
            "NEXUSWEAVE_CHAT_KEY"
        )
        server.slots = BoundedSemaphore(2)
        server.analyst = Analyst(config, server.key) if config.ambient_state else None
        if server.analyst:
            Thread(
                target=server.analyst.run, name="ambient-analyst", daemon=True
            ).start()
        print(f"Open http://127.0.0.1:{server.server_port}", flush=True)
        try:
            server.serve_forever()
        finally:
            if server.analyst:
                server.analyst.stopped.set()


if __name__ == "__main__":
    main()
