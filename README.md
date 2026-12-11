# t32mcp - Unofficial TRACE32 MCP Fork

> [!IMPORTANT]
> This repository is an **unofficial, independently maintained fork** of
> [Lauterbach's upstream t32mcp](https://gitlab.com/lauterbach/t32mcp), not an
> official Lauterbach release or support channel.
>
> Development will continue here as a fork, combining selected upstream updates
> with fork-specific features and fixes. Statements in this README describe this
> fork only and do not represent Lauterbach.

This fork connects AI agents to
[TRACE32 PowerView](https://www.lauterbach.com/products/software/trace32-powerview).
It extends the upstream PRACTICE workflow with explicit target connection,
optional native inspection, diagnostics, structured logging, and MCP child-plugin
hosting. Its built-in tools include:

- `trace32_manage_instances`: Manage the PowerView instances this server talks to, e.g. for AMP.
- `trace32_get_status`: Query the state of the TRACE32 target system.
- `trace32_connect_target`: Explicit target attach/reset, requiring `acknowledge_side_effects=true` and sharing the serialized worker.
- `trace32_run_script`: Run a PRACTICE script (`*.cmm`) in PowerView and return its output.
- `trace32_run_command`: Run PRACTICE commands in PowerView and return their output.

Upstream demonstration of the PRACTICE workflow:

[![asciicast](https://asciinema.org/a/RWHb1pGZ6LnEC5wG.svg)](https://asciinema.org/a/RWHb1pGZ6LnEC5wG)

PRACTICE is the scripting language used by TRACE32 PowerView. This fork can
execute existing scripts and return their output. Bundle scripts into
[agent skills](https://agentskills.io/) to keep PRACTICE workflows discoverable
and reusable.

> [!WARNING]
> Use unrestricted PowerView access only in controlled, disposable sessions.
> Review [Execution Policies](#execution-policies) and the documented safety
> limits before enabling execution tools. These controls are not a sandbox for
> PRACTICE host commands, native expressions, or PER/MMIO side effects.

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

Build this fork from the checkout, or follow the
[uv installation guide](docs/installation.md) for local installation and wheels.
The [upstream release binaries](https://gitlab.com/lauterbach/t32mcp/-/releases)
are separate builds and do not include the fork-specific features documented here.

Source builds require Rust 1.96 or newer. The repository and crate both pin
Rust 1.96.0, so rustup selects the same toolchain from either directory.

```
$ cargo build --manifest-path t32mcp-rs/Cargo.toml --release
```

Run `t32mcp --help` for current CLI options. An
[execution policy](#execution-policies) is required, either from the CLI or
[host configuration](docs/configuration.md).

Operational references: [migration from 0.2.x](docs/migration.md),
[host configuration](docs/configuration.md),
[plugin status and lifecycle](docs/plugin-contract.md), and
[troubleshooting](docs/troubleshooting.md) for target diagnostics and
transcript/log events.

### Fork Features And uv Installation

```powershell
uv tool install .
t32mcp --execution-policy scripts --skills "C:\path\to\t32mcp\skills"
```

uv installation requires Python 3.14 or newer; source builds also need Rust
1.96.0, a native linker and libclang. See [installation](docs/installation.md)
for prerequisites and local wheel/source archive commands.

`--native-tools` enables 15 inspection and evidence tools. Request contracts
and examples are in [capabilities](docs/local-capabilities.md),
[PER inspection](docs/peripheral-inspection.md) and
[evidence workflows](docs/evidence-workflows.md).

| Options (in addition to an execution policy from CLI or host config) | Built-in tools |
| --- | --- |
| No additional options | `strict`: 3 tools; `scripts`: 4; `unrestricted`: 5 |
| `--native-tools` | Fork policy-specific tools plus 15 native tools |
| `--read-only` | `trace32_get_status` only |
| `--native-tools --read-only` | `trace32_get_status` plus 15 native tools |

Counts exclude tools exposed by configured child plugins.

Native hardware requests require a registered `port` when several instances
exist and do not switch the selected core. `--require-explicit-target` adds
explicit-port checks for scripts and commands; see
[target selection](docs/local-capabilities.md#target-selection).

Built-in debugger calls share one worker. Deadlines include queueing and connection
setup, but cannot interrupt a blocked vendor call or cancel a running script.
An expired queued request is `not_started`; started work can have
`unknown_completion`. Do not automatically retry it. See
[request deadlines](docs/local-capabilities.md#request-deadlines-and-overload).

`--read-only` hides execution and instance mutation, not expression or PER/MMIO
side effects. Native inspection never automatically halts, resets or flashes a
target. Consult [capabilities and safety limits](docs/local-capabilities.md)
before hardware use, and [verification](docs/local-verification.md) for tests.

### Agent Skills

The checkout includes two upstream-derived skills:

- `lauterbach-trace32-debug-basic`: PRACTICE scripts for basic debugging.
- `lauterbach-trace32-skill-creator`: Authoring guidelines for skills and scripts.

For information about additional skills and authoring services from Lauterbach,
refer to the [TRACE32 AI Assistant](https://assistant.ai.lauterbach.com) and its
own documentation for access, licensing, and installation. Those services and
skill collections are separate from this fork.

Review external installers and back up local changes before updating skills:
installing upstream collections can replace `lauterbach-*` directories. Scripts
must remain available as local files on the PowerView host so the MCP server can
execute them.

### Agent Configuration

Refer to the documentation of your AI agent (e.g. Claude Code, VSCode, ...) on how to register MCP servers and where to put the agent skills.

An execution policy must be supplied by CLI or host configuration. Depending on
the selected policy, further arguments may be required.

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

The lists below describe this fork's built-in tools. Unlike the upstream tool
set, they also include `trace32_connect_target` for explicit attach/reset with
`acknowledge_side_effects=true`. `--read-only` hides that tool. An execution
policy does not make acknowledged target connection or reset operations read-only.

### `unrestricted`

This policy provides the most flexibility with the least control.
Recommended to use only inside controlled sandboxes.

- `trace32_manage_instances`
- `trace32_get_status`
- `trace32_connect_target`
- `trace32_run_script`: accepts absolute `script_path`
- `trace32_run_command`

### `scripts`

This policy tries to find a trade-off between flexibility and control.
Agents can still run any PRACTICE script, addressed by an absolute path on the PowerView host, but the tool `trace32_run_command` is disabled.
Script modifications can be controlled via file system permissions on the agent harness level.

- `trace32_manage_instances`
- `trace32_get_status`
- `trace32_connect_target`
- `trace32_run_script`: accepts absolute `script_path`

### `strict`

This policy provides the most control:

- `trace32_get_status`
- `trace32_connect_target`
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

HTTP authentication in this fork uses a configured bearer token, not an OAuth
authorization flow. The client must be able to send the required header.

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

Fork-specific feedback and proposed changes belong with
[BalconyJH/t32mcp](https://github.com/BalconyJH/t32mcp). Pull requests for this
development line should target this fork rather than the upstream repository.

The included [contribution guide](./CONTRIBUTING.md) retains upstream conventions
and contribution links as reference material; those links are not this fork's
support channel. For TRACE32 product support, licensing, or vendor services,
consult Lauterbach's own documentation and channels.

## License

This project is licensed under the Apache License, Version 2.0. See [LICENSES/Apache-2.0.txt](./LICENSES/Apache-2.0.txt).

This fork also links the vendor Remote API for optional native inspection.
Its separate terms are in
[LICENSES/LicenseRef-Lauterbach-RemoteAPI.txt](./LICENSES/LicenseRef-Lauterbach-RemoteAPI.txt).
Local wheels and source archives include both license texts.
