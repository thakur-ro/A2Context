"""Replay a chat request against an explicitly chosen inference endpoint."""
import argparse
import http.client
import json
import os
import sys
from urllib.parse import urlsplit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("endpoint", help="Complete HTTP(S) chat completions endpoint")
    parser.add_argument("--seeds", nargs="+", type=int, metavar="SEED",
                        help="Use one seed per paired round when the server supports it")
    parser.add_argument("--token-env", help="Environment variable containing a bearer token")
    parser.add_argument("--allow-tool-proposals", action="store_true",
                        help="Record proposed client-defined functions without dispatching them")
    parser.add_argument("--non-streaming", action="store_true",
                        help="Use nonstreaming transport for all replay conditions, including previously streamed captures")
    options = parser.parse_args()
    endpoint = urlsplit(options.endpoint)
    if (endpoint.scheme not in ("http", "https") or not endpoint.hostname or endpoint.username is not None
            or endpoint.query or endpoint.fragment):
        parser.error("Use a complete http(s) endpoint without credentials, query, or fragment")
    body = json.load(sys.stdin)
    if options.non_streaming:
        body["stream"] = False
    if (not isinstance(body.get("messages"), list) or body.get("stream")
            or body.get("functions") or body.get("web_search_options") is not None):
        parser.error("Expected non-streaming chat without legacy functions or web search")
    tools = body.get("tools", [])
    if not isinstance(tools, list) or tools and not options.allow_tool_proposals:
        parser.error("Function requests require --allow-tool-proposals")
    if any(not isinstance(t, dict) or t.get("type") != "function"
           or not isinstance(t.get("function"), dict) for t in tools):
        parser.error("Only client-defined functions are supported")
    if options.seeds:
        index = int(os.environ["A2CONTEXT_SAMPLE_INDEX"])
        if not 0 <= index < len(options.seeds):
            parser.error("Unknown sampling round")
        body["seed"] = options.seeds[index]
    headers = {"Content-Type": "application/json"}
    if options.token_env:
        if endpoint.scheme != "https":
            parser.error("Use an HTTPS endpoint when sending a bearer token")
        headers["Authorization"] = "Bearer " + os.environ[options.token_env]
    connection = http.client.HTTPSConnection if endpoint.scheme == "https" else http.client.HTTPConnection
    client = connection(endpoint.hostname, port=endpoint.port, timeout=45)
    try:
        client.request("POST", endpoint.path or "/", body=json.dumps(body).encode(), headers=headers)
        response = client.getresponse()
        if response.status != 200:
            raise SystemExit(f"Inference endpoint returned HTTP {response.status}")
        choice, = json.load(response)["choices"]
    finally:
        client.close()
    message = choice["message"]
    calls = message.get("tool_calls") or []
    if options.allow_tool_proposals and choice.get("finish_reason") == "tool_calls" and isinstance(calls, list) and calls:
        proposals = []
        for call in calls:
            if call.get("type") != "function":
                raise SystemExit("Expected a function proposal")
            function = call["function"]
            arguments = json.loads(function["arguments"])
            name = function["name"]
            if not isinstance(arguments, dict) or not isinstance(name, str) or not name.strip():
                raise SystemExit("Expected a named function with object arguments")
            proposals.append({"name": name, "arguments": arguments})
        if len(proposals) == 1:
            proposal = proposals[0]
            output = {"kind": "tool_call", "label": proposal["name"], "outcome": proposal["arguments"]}
        else:
            output = {"kind": "tool_calls", "label": "Tool proposals", "outcome": proposals}
        print(json.dumps(output))
        return
    if choice.get("finish_reason") != "stop" or not isinstance(message.get("content"), str) or message.get("tool_calls"):
        raise SystemExit("Inference returned no completed text answer")
    print(json.dumps({"kind": "model_output", "label": "Model answer", "outcome": message["content"]}))


if __name__ == "__main__":
    main()
