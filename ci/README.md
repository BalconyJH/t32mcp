# CI

The GitHub [Offline Checks](../.github/workflows/ci.yml) workflow runs native checks on
Linux x64 and Windows x64 with Rust 1.96.0 and Python 3.14. It checks formatting, clippy,
offline Rust and Python tests, compilation of integration tests, fresh package archives,
and the installed wheel. Hardware opt-in and TRACE32 installation settings stay empty.
The workflow does not publish packages or releases.

Contributor setup is in [CONTRIBUTING.md](../CONTRIBUTING.md).

## Local helpers

| File | Purpose |
|---|---|
| `start_sim.sh` | Explicitly opted-in simulator startup; refuses an occupied port. |
| `test_rust.sh` | Locked Rust tests, offline by default; also used by pre-commit. |
| `verify_packages.py` | Fresh sdist/wheel checks with hardware and env-file settings removed. |
| `test_verify_packages.py`, `test_ci_integration.py` | Mocked helper checks and GitHub/pre-commit configuration checks. |

Run hardware-free helper checks from the locked tests environment:

```sh
uv run --no-env-file --project tests --locked --offline python -m unittest discover -s ci -p 'test_*.py'
bash -n ci/start_sim.sh ci/test_rust.sh
```

These tests use fake cargo, fake simulators, and a replaced socket boundary; they never
invoke a real build or debugger. Configuration checks compare the GitHub language versions
with the repository pins and verify offline defaults in the workflow and pre-commit hooks.
Packaging verification removes all `T32MCP*` variables, `T32_PORT`, `T32SYS`, and uv env-file
overrides, then forces `UV_NO_ENV_FILE=1`; mocked tests check that isolation.

## Explicit simulator opt-in

Both shell helpers require `T32MCP_HARDWARE=1` **and** an explicit `T32MCP_T32_PORT` before
opening a debugger socket or starting a simulator. The port must contain one to five decimal
digits and be in `1..65535`; invalid nonempty values fail before debugger I/O. There is no
default port. `T32SYS` alone never authorizes a probe or simulator startup.

Without both gates, `test_rust.sh` runs only:

```sh
cargo test --manifest-path t32mcp-rs/Cargo.toml --locked --lib --bins
```

With both gates, it uses a PowerView already listening on the selected localhost port. If
the port is free and `T32SYS` names an installation, it starts its own simulator, runs the
tests serially, and stops only that spawned simulator. If no PowerView is listening and
`T32SYS` is unset, it runs the offline unit tests. `start_sim.sh` always refuses an occupied
port. Failed startup cleans up its own process; successful startup can return its PID
through an optional pidfile. Logs use a unique temporary file and are retained for diagnosis.

An explicit local simulator run is:

```sh
T32MCP_HARDWARE=1 T32MCP_T32_PORT=23000 T32SYS=/path/to/T32 ci/test_rust.sh
```

The helpers use `tests/sim.t32` and need Git Bash on Windows. Python tests follow the same
explicit opt-in; see [tests/README.md](../tests/README.md). The pre-commit Python hook uses
`--no-env-file --locked`, so a local `.env` cannot enable hardware tests.
