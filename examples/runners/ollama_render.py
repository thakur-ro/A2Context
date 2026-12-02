"""Render a batch of native Ollama chat requests on a verified local installation."""

import argparse
import hashlib
import ipaddress
import json
import sys
from http.client import HTTPConnection
from urllib.parse import urlsplit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--origin", default="http://127.0.0.1:11434")
    args = parser.parse_args()
    origin = urlsplit(args.origin)
    if (
        origin.scheme != "http"
        or origin.username
        or origin.password
        or origin.path.strip("/")
        or origin.query
        or origin.fragment
        or not ipaddress.ip_address(origin.hostname).is_loopback
    ):
        parser.error("Use a loopback HTTP origin with a numeric address.")

    def request(method, path, body=None):
        connection = HTTPConnection(origin.hostname, origin.port, timeout=20)
        try:
            connection.request(
                method,
                path,
                None if body is None else json.dumps(body).encode(),
                {"Content-Type": "application/json"},
            )
            r = connection.getresponse()
            if r.status != 200:
                return None
            data = r.read(4 * 1024 * 1024 + 1)
            if len(data) > 4 * 1024 * 1024:
                raise ValueError("Oversized renderer response")
            return json.loads(data)
        finally:
            connection.close()

    def identity(model):
        version = request("GET", "/api/version")["version"]
        # Unknown servers may ignore the debug flag and generate an answer.
        if version != "0.40.17":
            raise ValueError(
                "The render-only contract has been verified for Ollama 0.40.17."
            )
        tags = request("GET", "/api/tags")["models"]
        record = next((r for r in tags if r["name"] == model), None)
        info = request("POST", "/api/show", {"model": model})
        if (
            not record
            or not info
            or info.get("remote_model")
            or info.get("remote_host")
        ):
            raise ValueError("A local model with an exact installed tag is required")
        return hashlib.sha256(
            json.dumps(
                [version, record["digest"], info.get("template")], separators=(",", ":")
            ).encode()
        ).hexdigest()

    batch = json.load(sys.stdin)
    bodies = batch["requests"]
    if batch.get("version") != 2 or not 4 <= len(bodies) <= 35:
        raise ValueError("Invalid render batch")
    model = bodies[0]["model"]
    pinned = identity(model)
    prompts = []
    for body in bodies:
        if (
            body.get("model") != model
            or body.get("stream", False)
            or "_debug_render_only" in body
        ):
            raise ValueError(
                "Expected one local model and a nonstreaming native chat request"
            )
        response = request(
            "POST", "/api/chat", {**body, "_debug_render_only": True, "stream": False}
        )
        if response is None:
            prompts.append(None)
        elif (
            response.get("eval_count", 0)
            or response.get("message", {}).get("content")
            or not isinstance(
                response.get("_debug_info", {}).get("rendered_template"), str
            )
        ):
            raise ValueError("Provider did not confirm a render-only response")
        else:
            prompts.append(response["_debug_info"]["rendered_template"])
    if pinned != identity(model):
        raise ValueError("Local renderer changed during the measurement")
    print(
        json.dumps(
            {
                "renderer": f"Ollama 0.40.17 · {model}",
                "renderer_sha256": pinned,
                "prompts": prompts,
            }
        )
    )


if __name__ == "__main__":
    main()
