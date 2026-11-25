# Lauterbach TRACE32 MCP Support (Preview)

> [!NOTE]  
> This is an early development preview. The implementation is still evolving and may change in future releases.

`t32mcp` is the official MCP server by [Lauterbach](https://lauterbach.com) which gives AI agents access to [TRACE32 PowerView](https://www.lauterbach.com/products/software/trace32-powerview).
It provides the following tools:

- `trace32_manage_instances`: Manage the PowerView instances this server talks to, e.g. for AMP.
- `trace32_get_status`: Query the state of the TRACE32 target system.
- `trace32_connect_target`: Explicitly attach or reset a target with confirmation and worker serialization.
- `trace32_run_script`: Run a PRACTICE script (`*.cmm`) in PowerView and return its output.
- `trace32_run_command`: Run PRACTICE commands in PowerView and return their output.

[![asciicast](https://asciinema.org/a/RWHb1pGZ6LnEC5wG.svg)](https://asciinema.org/a/RWHb1pGZ6LnEC5wG)

PRACTICE is Lauterbach's proprietary scripting language which can be used to fully control PowerView.
`t32mcp` lets you reuse your existing scripts or author new ones using the [TRACE32 AI Assistant](https://assistant.ai.lauterbach.com).
Bundle the scripts into [agent skills](https://agentskills.io/) to [optimize](https://platform.claude.com/docs/en/agents-and-tools/agent-skills/best-practices#progressive-disclosure-patterns) your development environment and to control what your agent is allowed to do.

> [!WARNING]
> Giving AI agents unrestricted access to PowerView is only advised inside controlled sandboxes.
> `t32mcp` provides additional facilities that let you specify exactly what the agent is allowed to do.
> For more details, refer to the section [Execution Policies](#execution-policies).

## Requirements

`t32mcp` and TRACE32 PowerView must run on the same system and PowerView must have the Remote API enabled.
The option `/RemoteHost {ALLOW | DENY}` controls where the Remote API listens: `ALLOW` binds to `0.0.0.0` instead of `127.0.0.1` and makes the Remote API reachable from the network.
Keep it on `DENY` unless your setup needs remote access.

**Activate Remote API via configuration file**:

```
RCL=NETTCP
PORT=20000
REMOTEHOSTDENY
```

**Activate Remote API via PowerView command line** (trailing dot indicates decimal number):

```
SETUP.API.RCL.Enable /PRotocol TCP /Port 20000. /RemoteHost DENY
```

**Activate Remote API when invoking PowerView**: `t32m<arch> --t32-api-rcl-remotehost=DENY --t32-api-rcl=TCP:<port> ...`

## Getting Started

Download `t32mcp` from the [prebuilt releases](https://gitlab.com/lauterbach/t32mcp/-/releases) or build it from source:

Source builds require Rust 1.96 or newer. The repository and crate both pin
Rust 1.96.0, so rustup selects the same toolchain from either directory.

```
$ cargo build --manifest-path t32mcp-rs/Cargo.toml --release
```

`t32mcp` accepts the following arguments:

```
$ t32mcp --help
t32mcp v0.3.1 (tool interface t32mcp/tools/v1, script interface 1)
General Options:
  --version                Print version number and exit
  -h, --help               Print this help message and exit

MCP Transport (default: stdio):
  --http PORT              Run as Remote MCP, served over HTTP
  --bind ADDRESS           Address to bind on (default: 127.0.0.1)
  --token TOKEN            Authentication Token (use with --http)
  --allow-origin ORIGIN    Allowed remote hosts (use with --http)

PowerView Connection:
  --execution-policy P     Execution Policy (required unless --config
                           supplies host.execution_policy):
                           unrestricted, scripts, strict
  --port PORT              TRACE32 Remote API TCP port (default: 20000),
                           repeatable for AMP sessions. The agent can also
                           add and remove ports dynamically itself using the
                           trace32_manage_instances tool (disabled in
                           "strict" execution policy mode).
  --skills DIR             Root location of agent skills (repeatable,
                           required by execution policy "strict")
  --log-file FILE          Append server events as JSONL
  --transcript FILE        Append MCP request lifecycle events as JSONL
  --config FILE            Host composition and MCP child-plugin config
```

See [Execution Policies](#execution-policies) for more information.

Operational references: [migration from 0.2.x](docs/migration.md),
[host configuration](docs/configuration.md),
[plugin status and lifecycle](docs/plugin-contract.md), and
[troubleshooting](docs/troubleshooting.md) for target diagnostics and
transcript/log events.

### Local Extensions And uv Installation

This fork retains local native inspection and packaging on top of upstream
0.3.1. Upstream release binaries do not include these local extensions.

```powershell
uv tool install .
t32mcp --execution-policy scripts --skills "C:\path\to\t32mcp\skills"
```

uv installation requires Python 3.14 or newer. Source installation also
requires the pinned Rust 1.96.0 toolchain, a native linker and libclang.
A matching prebuilt local wheel does not require those build tools.
See [installation](docs/installation.md) for complete prerequisites and local
wheel/source archive commands; nothing is published to a package index.

The 15 native tools remain disabled unless `--native-tools` is supplied:
`doctor`, `trace32_last_error`, `get_debugger_status`, `evaluate_expressions`, `read_registers`,
`read_memory`, `lookup_symbols`, `read_debugger_window`, `wait_for_condition`,
`list_practice_skills`, `read_per_registers`, `read_per_views`,
`capture_snapshot`, `diff_snapshots`, and `verify_image`.

| Options (in addition to an execution policy from CLI or host config) | Exposed tools |
| --- | --- |
| No local options | Upstream policy-specific tool set (2, 3 or 4 tools) |
| `--native-tools` | Upstream policy-specific tools plus 15 local tools |
| `--read-only` | `trace32_get_status` only |
| `--native-tools --read-only` | `trace32_get_status` plus 15 local tools |

Native hardware requests accept an optional registered `port`. With multiple
PowerView instances, specify it explicitly; the native tools do not guess or
scan endpoints. They inspect the selected core without changing core selection.
Native and upstream operations share one worker thread. `--target-config`
declares session PER capabilities; `--artifacts` selects an absolute directory
for evidence saved only on explicit request. These options do not enable native
tools by themselves.

For multi-instance sessions, opt in to `--require-explicit-target` to require a
request `port` for scripts and commands whenever multiple instances are
registered. A `core` alone is not an instance selector. Without this flag,
upstream's automatic instance selection remains compatible; native selection
rules remain unchanged. See [target selection](docs/local-capabilities.md#target-selection).

Requests have end-to-end waiting budgets, including the shared worker queue
and connection setup. Script, command and status tools retain their `timeout`
argument; `--request-timeout SECONDS` sets the budget for instance management
and native tools (default `60`). An expired queued request is `not_started`;
an expired started request has `unknown_completion`, not confirmed
cancellation. Blocking vendor calls cannot be interrupted and must not be
automatically retried. See [request deadlines](docs/local-capabilities.md#request-deadlines-and-overload).

Migration from the previous local build requires `--execution-policy`.
The old execute/collect/abort tool API is replaced by `trace32_run_script` and
the other upstream tools; `--t32chat` is replaced by the explicit
`--execution-policy unrestricted`. Skills now live in `skills/`, not
`.claude/skills/skill-trace32/`, and strict scripts require interface-1 headers.

Native inspection is a local opt-in exception, not an upstream-approved pattern
for adding capabilities. `--read-only` hides script, command and instance
mutation tools but is not an MMIO or expression sandbox. PER definitions and
reads can have side effects. No native tool automatically halts, resets or
flashes a target; bounded polling cannot interrupt a blocked vendor API call.
See [capabilities and safety limits](docs/local-capabilities.md),
[PER inspection](docs/peripheral-inspection.md),
[evidence workflows](docs/evidence-workflows.md) and
[verification](docs/local-verification.md).

### Agent Skills

`t32mcp` comes with two pre-defined skills:

- `lauterbach-trace32-debug-basic`: Basic debugging skills.
- `lauterbach-trace32-skill-creator`: Authoring guidelines for new skills or scripts. **Recommended**: Use together with [`t32chat`](https://assistant.ai.lauterbach.com).

Lauterbach customers with an active maintenance license furthermore have the option to access an exhaustive skill set consisting of knowledge skills (manuals, PRACTICE, Remote API, `t32mcp`), more debugging skills and an index skill `lauterbach-trace32`.

Install them from `t32chat` (login required): ask the agent to install the TRACE32 skills from t32chat (it uses the tool `trace32_install_skills` of the `t32chat` MCP server), or run the install command from the skills page of t32chat (<https://assistant.ai.lauterbach.com/agents/skills>). The commands there contain a short-lived download ticket of your account, no token is needed. The page also links the install scripts, to review them first.

Both replace all `lauterbach-*` skills in the directory (install, update or reset): local changes to them are lost, your own skills with other names stay. The skills must be local files, because the MCP server runs their scripts by absolute path on the PowerView host.

### Agent Configuration

Refer to the documentation of your AI agent (e.g. Claude Code, VSCode, ...) on how to register MCP servers and where to put the agent skills.

Note: An execution policy must always be specified. Depending on the selected policy, you might also need to provide further arguments.

#### [Claude Code](https://code.claude.com/docs/en/mcp)

```
$ claude mcp add-json t32mcp '{"type":"stdio","command":"/home/you/t32mcp/t32mcp","args":["--execution-policy", "<policy>", "<additional arg>"]}'
```

#### [Mistral Vibe](https://docs.mistral.ai/vibe/code/cli/configuration)

Inside `~/.vibe/config.toml`:

```toml
[[mcp_servers]]
name = "t32mcp"
transport = "stdio"
command = "/path/to/t32mcp"
args = [
    "--execution-policy",
    "<policy>",
    "<additional arg>",
]
```

## Execution Policies

Since PRACTICE can change the target, e.g. erase flash, and run host commands (`OS.*`), `t32mcp` restricts what the agent may execute with an execution policy, configurable with the `--execution-policy` option, by restricting the provided tools.

### `unrestricted`

This policy provides the most flexibility with the least control.
Recommended to use only inside controlled sandboxes.

- `trace32_manage_instances`
- `trace32_get_status`
- `trace32_run_script`: accepts absolute `script_path`
- `trace32_run_command`

### `scripts`

This policy tries to find a trade-off between flexibility and control.
Agents can still run any PRACTICE script, addressed by an absolute path on the PowerView host, but the tool `trace32_run_command` is disabled.
Script modifications can be controlled via file system permissions on the agent harness level.

- `trace32_manage_instances`
- `trace32_get_status`
- `trace32_run_script`: accepts absolute `script_path`

### `strict`

This policy provides the most control:

- `trace32_get_status`
- `trace32_run_script`: accepts `skill_name` (the actual skill directory name) and `script_name`, and runs only scripts inside `--skills` directories that declare `"strict": true` in their header.

## PRACTICE Script Authoring

PRACTICE scripts (`*.cmm`) are expected to start with a comment that declares their arguments.
A script header is required in the `strict` policy and recommended for `unrestricted` and `scripts`.
Refer to the skill [lauterbach-trace32-skill-creator](./skills/lauterbach-trace32-skill-creator/SKILL.md) for more details.

Example:

```cmm
; {
;   "interface": 1,
;   "strict": true,
;   "arguments": {
;     "arg1": { "type": "<predefined type>" },
;     "arg2": { "pattern": "^<custom regex>$", "optional": true },
;     "arg3": { "enum": ["val1", "val2"] }
;   }
; }
```

- `interface` (required): the version of the `t32mcp` script interface the script is written for
- `strict` (optional): set to `true` to declare the script compatible with the `strict` execution policy. Scripts without it are rejected under `strict` (see [Execution Policies](#execution-policies)).
- `arguments` (optional): the arguments the script accepts. Each argument is described by exactly one of:
  - `type`: one of the pre-defined types below
  - `pattern`: a custom regular expression, anchored with `^` and `$`
  - `enum`: a list of allowed values
- `optional` (per argument, default `false`): set to `true` so a call may omit the argument. Every argument is required by default.

A script without `arguments` takes no arguments.
`t32mcp` rejects the execution if a required argument is missing, an unknown argument is passed, or an argument does not match its type. Unknown keys in the header are rejected as well.

### Argument Types

Argument sanitization is based on regular expressions and provides the following pre-defined types:

| Type | Regex | Examples |
|---|---|---|
| `address` | `^[A-Za-z0-9_:.+\-\[\]]+$` | `main`, `0x1000`, `A:main` |
| `symbol` | `^[A-Za-z0-9_]+$` | register or window name |
| `wildcard` | `^[A-Za-z0-9_:.*?\[\]]+$` | `main*` |
| `string` | `^[^"&\x00-\x1f]+$` | file path, free text |
| `number` | `^[0-9]+\.?$` | `12.` (trailing dot for PRACTICE decimals) |

## Serving Remote MCP via HTTP

With `--http PORT`, `t32mcp` serves the MCP protocol over HTTP instead of stdio, listening on the address given by `--bind` (default: `127.0.0.1`).
Binding a non-loopback address requires `--token` and `--allow-origin`.

### Authentication Token

When `--token` is specified, or the environment variable `T32MCP_TOKEN` is set (lower precedence), every request is expected to contain an `Authorization: Bearer <token>` header, otherwise the server responds with `401 Unauthorized`.

While the MCP specification defines HTTP-transport authorization on OAuth 2.1, most MCP client support this authorization as well.

#### Claude Code

```bash
claude mcp add --transport http --header "Authorization: Bearer my-secret-token" t32mcp http://127.0.0.1:8080
```

#### Mistral Vibe (CLI)

```toml
name = "t32mcp"
transport = "http"
url = "http://127.0.0.1:8000"
headers = { "Authorization" = "Bearer my-secret-token" }
```

### Cross-Origin Resource Sharing (CORS)

To prevent that any web page could reach the server via `localhost`, every request carrying an `Origin` header will be rejected with `403 Forbidden`, unless the origin is explicitly allowed using `--allow-origin`.
Allowed origins receive the CORS response headers, and preflight `OPTIONS` requests are answered.

## Questions and feedback

We would love to get your feedback and improvement suggestions. For questions, feedback and help, refer to the [contribution guidelines](./CONTRIBUTING.md).

## License

This project is licensed under the Apache License, Version 2.0. See [LICENSES/Apache-2.0.txt](./LICENSES/Apache-2.0.txt).

This fork also links the vendor Remote API for optional native inspection.
Its separate terms are in
[LICENSES/LicenseRef-Lauterbach-RemoteAPI.txt](./LICENSES/LicenseRef-Lauterbach-RemoteAPI.txt).
Local wheels and source archives include both license texts.
