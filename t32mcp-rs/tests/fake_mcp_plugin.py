#!/usr/bin/env python3
"""Small MCP stdio child used by the plugin-host integration tests."""

import json
import sys
import time


STARTUP_FAILURE_MARKER = "FAKE_PLUGIN_STARTUP_FAILURE"


def send(message):
    try:
        sys.stdout.write(json.dumps(message, separators=(",", ":")) + "\n")
        sys.stdout.flush()
    except (BrokenPipeError, OSError):
        raise SystemExit(0)


def result(request_id, value):
    send({"jsonrpc": "2.0", "id": request_id, "result": value})


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
    if mode == "startup_fail":
        sys.stderr.write(f"{STARTUP_FAILURE_MARKER}: intentional startup failure\n")
        sys.stderr.flush()
        return 7

    for line in sys.stdin:
        try:
            request = json.loads(line)
        except json.JSONDecodeError:
            continue

        method = request.get("method")
        request_id = request.get("id")
        if method is None or request_id is None:
            continue

        if method == "initialize":
            result(
                request_id,
                {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "serverInfo": {"name": "fake-mcp-plugin", "version": "1.0"},
                },
            )
            continue

        if method == "tools/list":
            result(
                request_id,
                {
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo the arguments as text",
                            "inputSchema": {
                                "type": "object",
                                "properties": {"text": {"type": "string"}},
                            },
                            "annotations": {
                                "readOnlyHint": True,
                                "idempotentHint": True,
                            },
                        }
                    ]
                },
            )
            if mode == "no_stdin":
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    time.sleep(0.1)
                return 0
            continue

        if method == "tools/call":
            if mode == "timeout":
                time.sleep(30)
                continue
            if mode == "malformed":
                try:
                    sys.stdout.write("THIS IS NOT JSON\n")
                    sys.stdout.flush()
                except (BrokenPipeError, OSError):
                    return 0
                time.sleep(30)
                continue
            if mode == "exit":
                return 9

            arguments = request.get("params", {}).get("arguments", {})
            text = json.dumps(arguments, sort_keys=True, separators=(",", ":"))
            response = {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "content": [{"type": "text", "text": "echo:" + text}],
                    "isError": False,
                    "resultType": "complete",
                },
            }
            send(response)
            if mode == "duplicate":
                send(response)
            continue

        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32601, "message": f"unknown method: {method}"},
            }
        )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
