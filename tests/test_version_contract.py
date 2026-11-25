# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

"""Machine-readable version metadata and explicit client requirement checks."""

import json
import subprocess


def run_requests(server, port, requests):
    payload = "".join(
        json.dumps(request, separators=(",", ":")) + "\n" for request in requests
    )
    process = subprocess.run(
        [
            server,
            "--execution-policy",
            "unrestricted",
            "--port",
            str(port),
        ],
        input=payload,
        text=True,
        capture_output=True,
        timeout=15,
        check=False,
    )
    assert process.returncode == 0, process.stderr
    return [
        json.loads(line) for line in process.stdout.splitlines() if line.strip()
    ]


def initialize(requirements=None):
    params = {
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": {"name": "version-contract-test", "version": "1"},
    }
    if requirements:
        params["_meta"] = requirements
    return {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params}


def test_initialize_returns_machine_readable_versions(server_executable, offline_port):
    [response] = run_requests(
        server_executable, offline_port, [initialize()]
    )
    meta = response["result"]["_meta"]
    assert meta["t32mcp/version"]
    assert meta["t32mcp/toolInterface"] == "t32mcp/tools/v1"
    assert meta["t32mcp/scriptInterface"] == 1
    assert meta["t32mcp/mcpProtocolVersions"] == ["2025-11-25", "2026-07-28"]


def test_initialize_rejects_mismatched_tool_interface(server_executable, offline_port):
    [response] = run_requests(
        server_executable,
        offline_port,
        [
            initialize(
                {"t32mcp/requiredToolInterface": "t32mcp/tools/v999"}
            )
        ],
    )
    assert "error" in response
    message = response["error"]["message"]
    assert "Incompatible client requirements" in message
    assert "t32mcp/tools/v999" in message
    assert "t32mcp/tools/v1" in message


def test_initialize_rejects_mismatched_script_and_server_versions(
    server_executable, offline_port
):
    responses = run_requests(
        server_executable,
        offline_port,
        [
            initialize({"t32mcp/requiredScriptInterface": 99}),
            {
                **initialize({"t32mcp/requiredServerVersion": "0.0.0"}),
                "id": 2,
            },
        ],
    )
    assert "script interface 99" in responses[0]["error"]["message"]
    assert "t32mcp version 0.0.0" in responses[1]["error"]["message"]


def test_server_discover_exposes_version_metadata(server_executable, offline_port):
    [response] = run_requests(
        server_executable,
        offline_port,
        [
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "server/discover",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                    }
                },
            }
        ],
    )
    result = response["result"]
    assert result["supportedVersions"] == ["2025-11-25", "2026-07-28"]
    meta = result["_meta"]
    assert meta["t32mcp/toolInterface"] == "t32mcp/tools/v1"
    assert meta["t32mcp/scriptInterface"] == 1


def test_server_discover_rejects_mismatched_tool_interface(
    server_executable, offline_port
):
    [response] = run_requests(
        server_executable,
        offline_port,
        [
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "server/discover",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "t32mcp/requiredToolInterface": "t32mcp/tools/v999",
                    }
                },
            }
        ],
    )
    assert "error" in response
    assert "t32mcp/tools/v999" in response["error"]["message"]
