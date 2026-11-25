# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

"""Opt-in end-to-end target attach/reset and set_running.cmm coverage.

The test reuses the explicitly selected PowerView/simulator endpoint through the
``powerview`` fixture. It is skipped unless T32MCP_HARDWARE=1 and an explicit
T32MCP_T32_PORT are set.
"""

import json
import os
from pathlib import Path

import pytest
from fastmcp import Client
from fastmcp.client.transports import StdioTransport

from conftest import t32mcp_path


ROOT = Path(__file__).resolve().parents[1]
SKILLS = ROOT / "skills"
SET_RUNNING = (
    SKILLS
    / "lauterbach-trace32-debug-basic"
    / "scripts"
    / "set_running.cmm"
)
TEST_CPU = os.environ.get("T32MCP_TEST_CPU", "RV32")

pytestmark = pytest.mark.skipif(
    os.environ.get("T32MCP_HARDWARE") != "1" or not os.environ.get("T32MCP_T32_PORT"),
    reason="hardware tests require T32MCP_HARDWARE=1 and explicit T32MCP_T32_PORT",
)


def response_object(result) -> dict:
    if isinstance(result.structured_content, dict):
        return result.structured_content
    for item in result.content:
        if getattr(item, "type", None) == "text":
            value = json.loads(item.text)
            if isinstance(value, dict):
                return value
    raise AssertionError(f"tool result is not a JSON object: {result}")


@pytest.fixture(scope="module")
def target_client(powerview):
    return Client(
        StdioTransport(
            command=t32mcp_path(),
            args=[
                "--port",
                str(powerview),
                "--execution-policy",
                "unrestricted",
                "--skills",
                str(SKILLS),
                "--native-tools",
            ],
        )
    )


async def test_explicit_reset_then_set_running(target_client, powerview):
    async with target_client as client:
        connect = await client.call_tool(
            "trace32_connect_target",
            {
                "port": powerview,
                "cpu": TEST_CPU,
                "mode": "reset",
                "acknowledge_side_effects": True,
            },
            raise_on_error=False,
        )
        assert not connect.is_error, connect.content[0].text
        connected = response_object(connect)
        assert connected["status"] == "connected"
        assert connected["mode"] == "reset"
        assert connected["port"] == powerview
        assert connected["cpu"] == TEST_CPU
        assert connected["instance_id"]
        assert connected["cores"]

        status = await client.call_tool(
            "trace32_get_status", {}, raise_on_error=False
        )
        assert not status.is_error, status.content[0].text
        instance = response_object(status)["instances"][0]
        assert instance["port"] == powerview
        assert instance["state"] == "connected"
        assert instance["cores"][0]["cpu"] == TEST_CPU

        script = await client.call_tool(
            "trace32_run_script",
            {
                "script_path": str(SET_RUNNING),
                "script_args": {"wait": "1000."},
                "timeout": 10,
            },
            raise_on_error=False,
        )
        text = script.content[0].text
        assert not script.is_error, text
        assert "Success: target is running." in text
        assert "Status: stopped" in text or "Status: timeout" in text
        assert "Stopped at PC:" in text
        assert "[MCP end]" in text
