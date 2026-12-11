# t32mcp - Unofficial TRACE32 MCP Fork

> [!IMPORTANT]
> This is an **unofficial, independently maintained fork** of
> [Lauterbach's t32mcp](https://github.com/lauterbach-mirror/t32mcp), not an
> official release or support channel. Development continues here with selected
> upstream updates and fork-specific changes.

`t32mcp` connects MCP clients to local
[TRACE32 PowerView](https://www.lauterbach.com/products/software/trace32-powerview)
sessions for debugging and automation. Run PRACTICE scripts, inspect target
state, and work with multiple PowerView instances. This fork adds opt-in native
inspection, diagnostics, evidence workflows, and MCP child-plugin hosting.

## Getting Started

Run `t32mcp` on the same machine as PowerView, with its TCP Remote API enabled.
For example, enter this in PowerView (the trailing dot selects decimal):

```text
SETUP.API.RCL.Enable /PRotocol TCP /Port 20000. /RemoteHost DENY
```

Keep `/RemoteHost DENY` for local-only access; `ALLOW` exposes the debugger API
to the network.

Install from the checkout root with uv and Python 3.14 or newer. Source builds
use the pinned Rust 1.96.0 toolchain and require a native linker and libclang.
See [installation](docs/installation.md) for platform prerequisites and wheels.

```powershell
uv tool install .
t32mcp --execution-policy scripts --skills "C:\path\to\t32mcp\skills"
```

The server uses stdio by default and waits for an MCP client; a quiet terminal
is normal. Keep the skills directory available locally. Run `t32mcp --help` for
CLI options.

## Execution Policies

Choose a policy with `--execution-policy`, or set it in
[host configuration](docs/configuration.md).

| Policy | Script and command access |
| --- | --- |
| `strict` | Only scripts marked strict in configured skills; requires `--skills` and an explicit `--port`. |
| `scripts` | Local scripts by absolute path, without direct command execution. |
| `unrestricted` | Local scripts and direct PowerView commands. |

`trace32_connect_target` is available under every policy for explicit attach/reset
with side-effect acknowledgement. `--read-only` hides it along with script
execution, commands, and instance changes.

> [!WARNING]
> PRACTICE can modify targets and run host commands. Execution policies and
> `--read-only` are not sandboxes: expression evaluation and PER/MMIO access can
> still cause side effects. Use controlled sessions and review the
> [safety limits](docs/local-capabilities.md) before hardware use.

## Optional Features

Add `--native-tools` for native inspection, diagnostics, and evidence collection.
Combine it with `--read-only` to inspect without exposing execution tools;
`--read-only` alone does not enable native inspection.

For multi-instance work, `--require-explicit-target` refuses ambiguous script
and command requests instead of choosing a PowerView instance implicitly.

Timeouts do not cancel active scripts or blocked vendor calls. Check the target
state before retrying a request with an unknown outcome.

## Serving Remote MCP via HTTP

`--http PORT` enables HTTP on `127.0.0.1` by default. A non-loopback `--bind`
requires both `--token` and `--allow-origin`.

`--token`, or `T32MCP_TOKEN` when the CLI option is absent, enables bearer-token
authentication, not OAuth. Clients must send `Authorization: Bearer <token>`.
Requests with an `Origin` header are rejected unless that origin is allowed
by `--allow-origin`.

## Documentation

- [Capabilities and safety limits](docs/local-capabilities.md).
- [Peripheral inspection](docs/peripheral-inspection.md) and [evidence workflows](docs/evidence-workflows.md).
- [Bundled PRACTICE scripts](skills/lauterbach-trace32-debug-basic/SKILL.md) and [script authoring](skills/lauterbach-trace32-skill-creator/SKILL.md).
- [Host configuration](docs/configuration.md) and [plugin lifecycle](docs/plugin-contract.md).
- [Troubleshooting](docs/troubleshooting.md) and [migration](docs/migration.md).
- [Contributing](CONTRIBUTING.md) and [local verification](docs/local-verification.md).

Feedback and pull requests belong to
[this GitHub fork](https://github.com/BalconyJH/t32mcp), not upstream.
For TRACE32 product support and licensing, consult Lauterbach's own channels.

## License

The server code is licensed under [Apache-2.0](LICENSES/Apache-2.0.txt).
The linked vendor Remote API has
[separate licensing terms](LICENSES/LicenseRef-Lauterbach-RemoteAPI.txt).
Local wheels and source archives include both license texts.
