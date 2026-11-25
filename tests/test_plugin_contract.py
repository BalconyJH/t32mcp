# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]


def test_repository_manifest_is_versioned_and_has_no_deployment_path():
    manifest = json.loads((ROOT / "t32mcp.repo.json").read_text(encoding="utf-8"))
    assert manifest["schema"] == "t32mcp.repo/v1"
    assert manifest["tool_interface"] == "t32mcp/tools/v1"
    assert manifest["plugin"]["protocol"] == "mcp-stdio"
    assert not Path(manifest["plugin"]["command"]).is_absolute()


def test_example_host_config_uses_prefixes_and_direct_commands():
    config = json.loads(
        (ROOT / "t32mcp.config.example.json").read_text(encoding="utf-8")
    )
    assert config["schema"] == "t32mcp.host/v1"
    assert all(repository["enabled"] for repository in config["repositories"])
    assert config["repositories"][1]["tool_prefix"] == "third__"
