# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

import pytest


async def error_text(client, arguments):
    result = await client.call_tool(
        "trace32_connect_target", arguments, raise_on_error=False
    )
    assert result.is_error, result
    return "\n".join(
        item.text for item in result.content if getattr(item, "type", None) == "text"
    )


@pytest.mark.parametrize(
    "arguments",
    [
        {"port": 20000},
        {"port": 20000, "acknowledge_side_effects": False},
        {"port": 20000, "acknowledge_side_effects": True, "cpu": "CortexM4F;SYStem.RESet"},
        {"port": 20000, "acknowledge_side_effects": True, "unknown": True},
    ],
)
async def test_connect_target_rejects_unsafe_arguments_before_connection(
    mcp_client_factory, arguments
):
    async with mcp_client_factory() as client:
        error = await error_text(client, arguments)
    assert "127.0.0.1" not in error
    assert any(
        phrase in error.lower()
        for phrase in ("acknowledge", "cpu", "unknown argument")
    )


async def test_connect_target_is_available_in_read_only_but_rejected(
    mcp_client_factory,
):
    async with mcp_client_factory("--read-only") as client:
        error = await error_text(
            client,
            {"port": 20000, "acknowledge_side_effects": True},
        )
    assert "--read-only" in error or "unknown tool" in error.lower()


async def test_unreachable_endpoint_is_not_reset_confirmation(
    mcp_client_factory, offline_port
):
    async with mcp_client_factory() as client:
        error = await error_text(
            client,
            {
                "port": offline_port,
                "acknowledge_side_effects": True,
            },
        )
    lowered = error.lower()
    assert "cannot connect" in lowered
    assert "confirmation_required" not in lowered
    assert "attach_failed_reset_available" not in lowered
    assert "reset sequence" not in lowered
    assert "requires_acknowledge_side_effects" not in lowered
