# Configuration

`t32mcp` separates repository metadata from deployment composition:

- `t32mcp.repo.json` uses schema `t32mcp.repo/v1` and describes one plugin.
- `t32mcp.config.json` uses schema `t32mcp.host/v1` and selects the plugins
  available on one machine.

Both files are strict JSON. Unknown fields, unsupported schema versions,
duplicate manifest paths and invalid limits are rejected at startup. Commands
are passed as direct argv; no shell parses or expands them.

See [the plugin contract](plugin-contract.md) for child lifecycle and failure
behavior, and [troubleshooting](troubleshooting.md) for runtime diagnostics.

## Repository manifest (`t32mcp.repo/v1`)

Example:

```json
{
  "schema": "t32mcp.repo/v1",
  "repo_id": "third-plugin",
  "display_name": "Example third plugin",
  "kind": "mcp-plugin",
  "tool_interface": "third-plugin/tools/v1",
  "plugin": {
    "protocol": "mcp-stdio",
    "command": "third-plugin",
    "args": ["mcp"],
    "tool_prefix": "third__",
    "startup_timeout_ms": 15000,
    "call_timeout_ms": 900000,
    "max_frame_bytes": 1048576,
    "allow_read_only": false
  },
  "capabilities": ["capture", "analysis"]
}
```

### Manifest fields

| Field | Required | Contract |
|---|---:|---|
| `schema` | yes | Exactly `t32mcp.repo/v1`. |
| `repo_id` | yes | Stable identifier, 1-64 characters from letters, digits, `.`, `_`, or `-`. |
| `display_name` | yes | Human-readable name. It is not used for tool routing. |
| `kind` | yes | Exactly `mcp-plugin`. |
| `tool_interface` | yes | Interface identifier advertised by the plugin, for example `third-plugin/tools/v1`. |
| `plugin` | yes | Child-process object described below. |
| `capabilities` | no | Informational string array. Defaults to an empty array. |

### Plugin fields

| Field | Required | Default | Contract |
|---|---:|---|---|
| `protocol` | yes | - | Exactly `mcp-stdio`. |
| `command` | yes | - | Nonempty executable path or command name. Control characters and NUL are rejected. |
| `args` | no | `[]` | Direct argv entries. Each entry must be nonempty and contain no control characters or NUL. |
| `tool_prefix` | no | `""` | Empty selects the default `<repo_id>__` when the host composition has no override. A nonempty value must end in `__`, be at most 64 characters, and contain only letters, digits, `.`, `_`, or `-` before the suffix. |
| `startup_timeout_ms` | no | `15000` | Positive timeout for individual startup requests. |
| `call_timeout_ms` | no | `900000` | Positive timeout for individual plugin tool calls. |
| `max_frame_bytes` | no | `1048576` | Frame limit from 1 byte through 16 MiB (inclusive). |
| `allow_read_only` | no | `false` | Permits the plugin under a read-only host. |

The manifest has no `cwd` or `env` field. Deployment-specific paths and
environment values belong in the host composition.

## Host composition (`t32mcp.host/v1`)

Example:

```json
{
  "schema": "t32mcp.host/v1",
  "host": {
    "execution_policy": "scripts",
    "request_timeout_seconds": 60,
    "read_only": false
  },
  "repositories": [
    {
      "manifest": "E:/t32perf/t32mcp.repo.json",
      "enabled": true,
      "command": "E:/t32perf/target/release/t32perf.exe",
      "cwd": "E:/t32perf",
      "args": ["--artifact-root", "E:/t32perf/.t32perf", "mcp"],
      "env": {
        "RUST_LOG": "warn"
      },
      "tool_prefix": "",
      "startup_timeout_ms": 15000,
      "call_timeout_ms": 900000,
      "max_frame_bytes": 1048576
    }
  ]
}
```

### Host fields

| Field | Required | Default | Contract |
|---|---:|---|---|
| `schema` | yes | - | Exactly `t32mcp.host/v1`. |
| `host` | yes | - | Host settings object described below. |
| `repositories` | yes | - | Ordered array of repository entries. |
| `host.execution_policy` | yes | - | Composition policy: `unrestricted`, `scripts`, or `strict`. It is used when the CLI omits `--execution-policy`; an explicit CLI policy wins. |
| `host.request_timeout_seconds` | yes | - | Positive integer. It sets the native/instance worker deadline when the CLI omits `--request-timeout`; an explicit CLI value wins. |
| `host.read_only` | no | `false` | Refuses external plugins unless their manifest sets `allow_read_only: true`. CLI `--read-only` is ORed with this value. |

### Repository fields

| Field | Required | Override | Contract |
|---|---:|---|---|
| `manifest` | yes | - | Path to the repository manifest. It is loaded exactly as provided, not relative to the host composition file. |
| `enabled` | yes | - | Disabled entries are skipped without loading their manifest. |
| `command` | no | `plugin.command` | Child executable. An empty value is rejected during resolution. |
| `cwd` | no | inherited working directory | Child working directory. It does not change how `manifest` is resolved. |
| `args` | no | `plugin.args` | When present, replaces the manifest argument list completely, including with an empty array. Entries must be nonempty and contain no control characters or NUL. |
| `env` | no | inherited environment | Adds or replaces child environment variables. Existing inherited variables remain unless replaced. |
| `tool_prefix` | no | `plugin.tool_prefix` | When present, overrides the manifest. An explicit `""` exposes plugin tool names without a prefix and is reserved for reviewed facades. When absent, an empty manifest prefix resolves to `<repo_id>__`. |
| `startup_timeout_ms` | no | `plugin.startup_timeout_ms` | Startup request timeout override in milliseconds. Set a nonzero value. |
| `call_timeout_ms` | no | `plugin.call_timeout_ms` | Per-call timeout override in milliseconds. Set a nonzero value. |
| `max_frame_bytes` | no | `plugin.max_frame_bytes` | Frame limit from 1 byte through 16 MiB (inclusive). |

The manifest is loaded as provided by the composition file. A relative
manifest path, command path, or `cwd` is interpreted against the server
process working directory, not against `t32mcp.config.json`. Prefer absolute
deployment paths for all three.

## Resolution and precedence

The host applies these rules in order:

1. Parse both schemas strictly and reject unknown fields.
2. Skip disabled repository entries.
3. Load each enabled manifest and select its repository-level overrides.
4. Use host `command`, `cwd`, `args`, `env`, `tool_prefix`, and limits where
   present; otherwise use the manifest values or documented defaults.
5. OR CLI `--read-only` into `host.read_only`, then refuse any enabled plugin
   whose manifest does not allow read-only operation.
6. Complete the plugin handshake and tool inventory before serving requests.

The active execution policy is the CLI `--execution-policy` value when
present, otherwise `host.execution_policy`. The worker deadline is the CLI
`--request-timeout` value when present, otherwise
`host.request_timeout_seconds`. CLI values therefore remain authoritative for
one-off overrides.

## Validation and limits

- Each configuration file must be a regular file of at most 256 KiB.
- Both schemas reject unknown fields and schema versions other than the exact
  versions above.
- Repository manifest paths must be unique within one host composition.
- A nonempty prefix must end in `__`; exposed tool names must not collide with
  built-in tools or other plugin tools.
- Manifest timeouts must be nonzero. Host timeout overrides are used as given;
  keep them nonzero. `max_frame_bytes` must be between 1 and `16777216` bytes.
- An enabled plugin that cannot spawn, handshake, validate its inventory, or
  resolve a name collision prevents host startup.
- A runtime plugin failure marks only that plugin unavailable. Built-in
  TRACE32 tools remain available; see [the plugin contract](plugin-contract.md).

## Process launch

The host invokes the executable with `Command::new` and passes `args` as
separate argv entries. There is no shell, quoting layer, glob expansion,
redirection, or variable substitution.

Set environment variables through `env`. Use a child `cwd` only when the
plugin needs a specific working directory; use absolute paths for the
manifest, executable, and `cwd` so the result does not depend on where
`t32mcp` was launched.
