# t32mcp Integration Tests

## Offline regression tests

Follow [local verification](../docs/local-verification.md) for prerequisites,
the debug build and the complete offline sequence. After building, run from
`tests`:

```powershell
uv run --no-env-file --locked pytest
```

Pytest uses `t32mcp-rs/target/debug/t32mcp` (`t32mcp.exe` on Windows) unless
`T32MCP` names another executable. Offline fixtures hold localhost port
reservations without listening for the test session; HTTP fixtures use separate
ephemeral ports and bearer tokens. The default-port startup test skips without
probing if port 20000 is occupied. Without hardware opt-ins, pytest never probes
PowerView.

For an installed executable and built package archives, set these variables
before running pytest from `tests`:

```powershell
$env:T32MCP = (Get-Command t32mcp).Source
$env:T32MCP_WHEEL = (Resolve-Path "..\dist\t32mcp-0.3.1-py3-none-win_amd64.whl").Path
$env:T32MCP_SDIST = (Resolve-Path "..\dist\t32mcp-0.3.1.tar.gz").Path
uv run --no-env-file --locked pytest
```

`T32MCP_WHEEL` and `T32MCP_SDIST` name the built archives; use actual artifact
paths. Their archive checks skip when the corresponding variable is absent.
Packaging checks can also run independently from the repository root with
`uv run --no-project --python 3.14 python .\tests\test_packaging.py`.

## Opt-in hardware checks

`test_contract.py` preserves the upstream versioned script-contract fixtures;
`test_device_prompt.py` checks command execution and device-prompt changes.
They execute scripts, so use an approved disposable session. Both require
**two explicit environment settings** before any connection:

```powershell
$env:T32MCP_HARDWARE = "1"
$env:T32MCP_T32_PORT = Read-Host "Approved disposable PowerView Remote API port"
uv run --no-env-file --locked pytest test_contract.py test_device_prompt.py
Remove-Item Env:T32MCP_HARDWARE
Remove-Item Env:T32MCP_T32_PORT
```

The optional `test_hardware_target.py` uses the same gates to attach/reset and
run `set_running.cmm`; select `T32MCP_TEST_CPU` for the session before invoking
it separately. `T32MCP_T32_PORT` has no default and must be an integer from 1 to
65535; invalid values fail before probing or process startup. Without both
opt-ins, these tests skip without probing or starting a simulator, even with
`T32SYS` set. See [contract fixtures](contract/README.md) for their guarantee.

After both opt-ins, the fixture reuses the selected localhost PowerView. If
unreachable, `T32SYS` allows a headless RISC-V simulator using `sim.t32`;
otherwise the test skips. Simulator output goes to the pytest temporary
directory, and the fixture closes only its owned process afterwards.

The hardware helpers require an explicit invocation and session port. From
`tests`, start with the status-only smoke check:

```powershell
$env:T32_PORT = Read-Host "Selected PowerView Remote API port"
uv run python .\hardware_smoke.py --port $env:T32_PORT
```

For optional registers or symbols, replace these placeholders with names valid
for the selected target; both options may be repeated:

```powershell
uv run python .\hardware_smoke.py --port $env:T32_PORT `
    --register REGISTER_NAME --symbol SYMBOL_NAME
```

Smoke success requires unchanged available before/after state samples and a
successful result for every requested register and symbol. It uses the debug
executable unless `--server` or `T32MCP` selects another. Both helpers use
`--execution-policy scripts --native-tools --read-only` and never halt a target
to make a read succeed. Follow [capabilities and limits](../docs/local-capabilities.md)
for `hardware_inspection.py` and approved memory ranges, and the separate
[PER verification procedure](../docs/peripheral-verification.md) for authorized,
session-specific PER checks. Helper tests use fake clients without a debugger.
