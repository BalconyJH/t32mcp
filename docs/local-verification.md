# Local verification

Record fresh results for the exact revision and executable tested; this
procedure is not a test-result report or hardware compatibility list.

## Offline checks

Use pinned Rust 1.96.0, Python 3.14 or newer, and the prerequisites in
[installation](installation.md). With dependencies and the test environment
cached, run from the repository root:

```powershell
Set-Location .\t32mcp-rs
cargo fmt --all -- --check
cargo clippy --locked --offline --all-targets --all-features -- -D warnings
cargo test --locked --offline --lib --bin t32mcp
cargo test --locked --offline --test plugin_host
cargo test --locked --offline --all-targets --no-run
cargo build --locked --offline
Set-Location ..\tests
uv run --no-env-file --locked --offline pytest
Set-Location ..
```

Omit `--offline` when initially populating Cargo/uv caches. The sequence runs
library/binary tests and the fake-plugin `plugin_host` integration tests; all
other Rust integration tests are compile-only. Do not use unqualified
`cargo test`: `t32_test` contacts PowerView. Leave `T32MCP_HARDWARE` and
`T32MCP_T32_PORT` unset for offline pytest; its fixtures use isolated unavailable
Remote API endpoints. See [the test guide](../tests/README.md) for opt-in gates.

Offline coverage includes tool policies, bounded inputs, absent-endpoint errors,
state changes and partial observations, without establishing chip compatibility.
See [PER verification](peripheral-verification.md) and
[evidence verification](workflow-verification.md) for focused checks.

## Package checks

Build archives using [installation](installation.md), then follow
[the test guide](../tests/README.md) to select the installed executable and
archives. Tests inspect archive contents; separately compare the installed
executable with the wheel binary. Missing archive variables produce skips, not
coverage. Retain hashes and logs under local `dist/`, keeping private target
observations out of source changes.

## Authorized hardware checks

Authorize the session and operations, and select its Remote API port explicitly.
Do not select a CPU, load firmware, change debug settings or halt/reset/resume a
target merely to make a test pass.

Start with the status-only smoke helper in [tests/README.md](../tests/README.md).
Review [capabilities and limits](local-capabilities.md) before memory, expression
or window checks, including optional `--target-config`. `--read-only` restricts
commands, not MMIO or PER interpreter effects; metadata detection is not proof
of safe PER reads. Matching state samples cannot rule out transient changes.
Native calls are synchronous: timeouts cannot cancel an active call, so do not
automatically retry an uncertain operation.

## Recording coverage

Record revision, executable/package hashes, toolchain, commands, exit codes,
test counts and skips. Retain hardware session details privately with requested
observations, errors and state samples. Distinguish unattempted, failed, partial
and successful observations. Mocked tests, metadata filenames and one board's
results do not establish cross-chip support or verify a subsequent build.
