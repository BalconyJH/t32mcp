# Migrating from 0.2.x to 0.3.x

`0.3.x` replaces the old execute/collect/abort surface and requires an explicit
execution policy. Pin a release tag or commit, update the client tool names,
and verify the server interfaces before starting a long-lived session.

## Tool surface

| 0.2.x surface | 0.3.x surface | Action |
|---|---|---|
| `execute_practice_skill` | `trace32_run_script` | Use `script_path` under `unrestricted`/`scripts`, or `skill_name` plus `script_name` under `strict`. |
| `collect_practice_skill_response` | No public equivalent | `trace32_run_script` waits for the script and returns its output. |
| `abort_practice_skill` | No public equivalent | There is no standalone abort tool. Inspect the PRACTICE stack with `trace32_get_status`; a later run may use `if_busy=fail`, `terminate`, or `nest`. |
| execute/collect/abort flow | Run script plus dedicated tools | Use `trace32_run_script`, `trace32_get_status`, `trace32_connect_target`, and `trace32_manage_instances` as applicable. |

The available tool set still depends on the execution policy. `strict` exposes
only status, target connection, and strict skill scripts.

## Execution policy

`--t32chat` is rejected. Replace it with an explicit policy:

```text
t32mcp --execution-policy unrestricted
```

Prefer `scripts` or `strict` when they fit the workflow:

```text
t32mcp --execution-policy scripts --skills C:/path/to/t32mcp/skills
t32mcp --execution-policy strict --port 20000 --skills C:/path/to/t32mcp/skills
```

`strict` requires at least one `--skills` directory and an explicit `--port`.

## Skills and headers

Skills now live in a `skills/` root. Each skill is a directory containing
`SKILL.md` next to `scripts/*.cmm`:

```text
skills/
  my-skill/
    SKILL.md
    scripts/
      inspect_state.cmm
```

The old `.claude/skills/skill-trace32/` layout is not used by the current
server. Under `strict`, a script must start with an interface-1 header and
declare `"strict": true`:

```cmm
; {
;   "interface": 1,
;   "strict": true,
;   "arguments": {
;     "address": { "type": "address" }
;   }
; }
```

Script arguments are checked against this header. Under `strict`, address the
script by names rather than host paths:

```json
{
  "skill_name": "my-skill",
  "script_name": "inspect_state",
  "script_args": {
    "address": "main"
  }
}
```

## Release pinning

Install a fixed release tag or commit. Do not deploy directly from `main`.

Record the expected `t32mcp` version and interfaces in the client
configuration. At startup, verify:

- `serverInfo.version` or `t32mcp_version` matches the pinned release.
- `tool_interface` is `t32mcp/tools/v1`.
- `script_interface` is `1`.

Fail with a clear compatibility error on a mismatch instead of continuing
with a partially compatible tool or script surface.

The `--version` output can be used for an installation check:

```text
t32mcp v0.3.1 (tool interface t32mcp/tools/v1, script interface 1)
```

## Version fields and protocol negotiation

`trace32_get_status` returns these fields at the top level:

```json
{
  "t32mcp_version": "0.3.1",
  "tool_interface": "t32mcp/tools/v1",
  "script_interface": 1,
  "mcp_protocol_versions": ["2025-11-25", "2026-07-28"]
}
```

The `doctor` native tool reports the same version fields. The `initialize`
result identifies the server in `serverInfo.version` and includes
`tool_interface` and `script_interface` in `serverInfo.description`. It also
returns machine-readable `_meta` fields:

```json
{
  "_meta": {
    "t32mcp/version": "0.3.1",
    "t32mcp/toolInterface": "t32mcp/tools/v1",
    "t32mcp/scriptInterface": 1,
    "t32mcp/mcpProtocolVersions": ["2025-11-25", "2026-07-28"]
  }
}
```

`server/discover` returns the same `_meta` fields next to
`supportedVersions`. Clients should prefer these machine-readable fields over
parsing the human-readable `serverInfo.description`.

A client can send an early, explicit compatibility requirement in the
`initialize` or `server/discover` `params._meta`:

```json
{
  "_meta": {
    "t32mcp/requiredToolInterface": "t32mcp/tools/v1",
    "t32mcp/requiredScriptInterface": 1,
    "t32mcp/requiredServerVersion": "0.3.1"
  }
}
```

If a supplied requirement does not match, the server returns a JSON-RPC
`-32602` error starting with `Incompatible client requirements` and does not
continue the handshake. Clients must fail the session on that error rather
than retrying with a partially compatible tool or script surface. Omitting a
requirement keeps the normal negotiation behavior.

MCP protocol negotiation is intentionally split:

- `initialize` answers with protocol version `2025-11-25`, even when the
  client requested a different version.
- `server/discover` reports the supported versions `2025-11-25` and
  `2026-07-28` in `supported_versions`.

Clients that require `2026-07-28` must use the discovery path and fail clearly
when the reported set does not contain their required version.

## Configuration schemas

The configuration schema versions are fixed:

- Repository manifest: `t32mcp.repo/v1`
- Host composition: `t32mcp.host/v1`

Unknown fields and other schema versions are rejected at startup. See
[configuration](configuration.md) for the complete field and precedence
contracts, and [the plugin contract](plugin-contract.md) for child lifecycle
and failure behavior.
