# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

"""Raw HTTP status regressions against an owned, offline MCP server."""

import json
import secrets
import subprocess
import tempfile

import httpx
import pytest

from conftest import _stop_owned_process, _wait_for_http_server, free_port

ALLOWED_ORIGIN = "http://localhost:6274"
INITIALIZED = {"jsonrpc": "2.0", "method": "notifications/initialized"}
UNKNOWN_NOTIFICATION = {"jsonrpc": "2.0", "method": "notifications/unsupported"}
PING = {"jsonrpc": "2.0", "id": "http-ping", "method": "ping"}


@pytest.fixture(scope="module")
def http_server(server_executable, offline_port, skills_base, tmp_path_factory):
    """Never connect to a debugger; only this fixture's HTTP process is stopped."""
    port = free_port()
    token = secrets.token_urlsafe(32)
    url = f"http://127.0.0.1:{port}"
    transcript = tmp_path_factory.mktemp("http status") / "events.jsonl"
    argv = [
        server_executable,
        "--http", str(port),
        "--execution-policy", "strict",
        "--port", str(offline_port),
        "--skills", str(skills_base),
        "--token", token,
        "--allow-origin", ALLOWED_ORIGIN,
        "--transcript", str(transcript),
    ]
    with tempfile.TemporaryFile() as log_file:
        process = subprocess.Popen(
            argv, stdin=subprocess.DEVNULL, stdout=log_file, stderr=log_file,
        )
        try:
            _wait_for_http_server(process, f"{url}/mcp", log_file, timeout=5)
            with httpx.Client(
                base_url=url,
                headers={"Authorization": f"Bearer {token}"},
                timeout=5.0,
                trust_env=False,
            ) as http_client:
                yield http_client, transcript
        finally:
            _stop_owned_process(process)


@pytest.fixture
def client(http_server):
    return http_server[0]


def assert_empty(response, status):
    assert response.status_code == status
    assert response.content == b""
    assert "application/json" not in response.headers.get("Content-Type", "").lower()


def assert_json_response(response, request):
    assert response.status_code == 200
    assert response.headers["Content-Type"].split(";", 1)[0].strip() == "application/json"
    body = response.json()
    assert body["jsonrpc"] == "2.0"
    assert body["id"] == request["id"]
    return body


def assert_json_result(response, request):
    body = assert_json_response(response, request)
    assert isinstance(body["result"], dict)
    assert "error" not in body


def test_initialized_notification_returns_202_without_json(client):
    assert_empty(client.post("/mcp", json=INITIALIZED), 202)


def test_unknown_notification_returns_400(client):
    assert_empty(client.post("/mcp", json=UNKNOWN_NOTIFICATION), 400)


@pytest.mark.parametrize("message", [
    {"jsonrpc": "2.0", "id": 1, "result": {}},
    {"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "test"}},
], ids=["result", "error"])
def test_incoming_response_returns_400(client, message):
    assert_empty(client.post("/mcp", json=message), 400)


@pytest.mark.parametrize("body", [
    b'{"jsonrpc":"2.0",',
    b'{"jsonrpc":"2.0","id":1}',
    json.dumps([PING]).encode("utf-8"),
], ids=["malformed-syntax", "invalid-message", "batch-array"])
def test_invalid_message_returns_400(client, body):
    response = client.post("/mcp", content=body, headers={"Content-Type": "application/json"})
    assert_empty(response, 400)


def test_request_returns_200_with_json(client):
    assert_json_result(client.post("/mcp", json=PING), PING)


def test_unknown_request_method_returns_200_with_jsonrpc_error(client):
    message = {"jsonrpc": "2.0", "id": "unknown-method", "method": "unsupported"}
    body = assert_json_response(client.post("/mcp", json=message), message)
    assert body["error"]["code"] == -32601
    assert "result" not in body


@pytest.mark.parametrize("message,status", [
    (INITIALIZED, 202),
    ({"jsonrpc": "2.0", "id": 1}, 400),
], ids=["initialized", "invalid-message"])
def test_allowed_origin_is_preserved_on_empty_response(client, message, status):
    response = client.post("/mcp", json=message, headers={"Origin": ALLOWED_ORIGIN})
    assert_empty(response, status)
    assert response.headers["Access-Control-Allow-Origin"] == ALLOWED_ORIGIN
    assert "origin" in {value.strip().lower() for value in response.headers["Vary"].split(",")}


def test_initialized_notification_requires_authorization(client):
    request = client.build_request("POST", "/mcp", json=INITIALIZED)
    del request.headers["Authorization"]
    response = client.send(request)
    assert_empty(response, 401)
    assert response.headers["WWW-Authenticate"] == "Bearer"


def test_initialized_notification_from_disallowed_origin_returns_403(client):
    response = client.post("/mcp", json=INITIALIZED, headers={"Origin": "http://evil.example"})
    assert_empty(response, 403)
    assert "Access-Control-Allow-Origin" not in response.headers


def test_malformed_json_records_bounded_parse_error_and_recovers(http_server):
    client, transcript = http_server
    previous_size = transcript.stat().st_size
    assert_empty(client.post("/mcp", content=b'{"jsonrpc":"2.0",'), 400)
    events = [json.loads(line) for line in transcript.read_bytes()[previous_size:].splitlines()]
    parse_errors = [event for event in events if event.get("event") == "protocol_parse_error"]
    assert len(parse_errors) == 1
    assert parse_errors[0]["transport"] == "http"
    assert 0 < len(parse_errors[0]["error"]) <= 1024
    assert_json_result(client.post("/mcp", json=PING), PING)
