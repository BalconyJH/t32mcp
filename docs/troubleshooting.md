# Troubleshooting

Start with `trace32_get_status` for instances, target state, PRACTICE state,
and plugin health. With native tools enabled, use `trace32_last_error` for
best-effort `ERROR.MESSAGE()`, `ERROR.CMDLINE()`, and `ERROR.POSITION()`
context. A failure to collect secondary error details is reported in
`collection_error` and does not replace the primary Remote API error.

## Attach failure and reset

`trace32_connect_target` always requires
`acknowledge_side_effects=true`. The default `mode=attach` never runs
`SYStem.RESet`.

Only a target-level or Remote API command failure during `mode=attach` can
return this recovery request:

```json
{
  "status": "confirmation_required",
  "code": "ATTACH_FAILED_RESET_AVAILABLE",
  "question": "Attach failed. Execute the reset sequence now?",
  "proposed_action": {
    "mode": "reset",
    "requires_acknowledge_side_effects": true
  },
  "port": 20000,
  "last_error": {
    "message": "target attach failed while setting SYStem.Up",
    "api_error_code": 4
  }
}
```

This includes failures from attachment itself or the fixed `SYStem.*` connect
sequence. It does not include transport or configuration problems. These never
offer reset:

- PowerView is not running, the port is unreachable, or the TCP connection
  fails.
- `T32_Config`, `T32_Init`, Remote API initialization, FIFO, or named-pipe
  setup fails.
- No registered instance matches the requested port.
- The worker queue is full, a request is `not_started`, or a deadline expires.
- The result is `unknown_completion`, a status/precondition query fails, or
  the tool is disabled by `--read-only`.

If the result is a normal tool error rather than `confirmation_required`, fix
the transport or configuration first. Do not infer that a reset will help.
After explicit user confirmation, request reset in a separate call:

```json
{
  "port": 20000,
  "mode": "reset",
  "acknowledge_side_effects": true
}
```

The server never performs this second call automatically.

## Target connection result

A successful `trace32_connect_target` result includes:

| Field | Meaning |
|---|---|
| `status`, `mode` | `connected` and the requested `attach` or `reset` mode. |
| `port` | Remote API port used for the connection. |
| `target_state` | TRACE32 target state line from `STATE.TARGET()`. |
| `running` | Target running flag when it could be observed. |
| `pc` | Selected core's program counter when available. |
| `practice_stack_depth` | Number of active PRACTICE frames when available; a query failure is reported in `practice_state_error`. |
| `last_error` | `null` on success; structured error context when supplied. |
| `instance_id`, `pid`, `software_version`, `build` | PowerView instance identity. |
| `usecore`, `selected_core`, `cores` | Logical USECORE, selected core, and visible core data. |
| `elapsed_ms` | Tool-call duration. |
| `diagnostic_hints` | Optional structured hints, including PowerView restart. |

`last_error` is deliberately `null` on success; an empty object would look like
a collected error. On a normal tool failure, read the error text and
`trace32_last_error`. On a reset-eligible attach failure, `last_error` contains
the bounded message and `api_error_code` when the original Remote API error
carried one.

## PRACTICE stack and running scripts

If status reports `practice_stack_depth` greater than zero, a PRACTICE script
is still active. Inspect `practice.stack` and `practice.state` before starting
another run. The next `trace32_run_script` call can choose:

- `if_busy=fail`: report the existing state and call stack.
- `if_busy=terminate`: terminate the active script first.
- `if_busy=nest`: run above a paused script, for example to operate a dialog.

There is no standalone public abort tool. Use the returned PRACTICE state to
decide whether to terminate, nest, or ask the user to close a modal dialog.

## PowerView restarted and symbols are stale

After the server has observed an instance at least once, a changed identity on
the same port produces a diagnostic hint:

```json
{
  "code": "POWERVIEW_RESTARTED",
  "severity": "warning",
  "message": "PowerView instance restarted; symbols/config may be stale; re-run init/symbol load.",
  "requires_confirmation": false
}
```

The hint appears in `trace32_get_status.diagnostic_hints` and can also appear in
`trace32_connect_target.diagnostic_hints`. Re-run initialization and symbol
loading, then refresh CPU, USECORE, core selection, and window/address
assumptions. Do not continue with symbols or breakpoints captured from the
previous PowerView process.

Restart detection is best effort. The instance ID normally uses the PowerView
PID; when the PID is unavailable, it falls back to version and build, so an
identical restart may not be distinguishable.

## set_running.cmm behavior

The bundled `set_running.cmm` enforces these rules:

- `wait` is in milliseconds. A finite wait is capped at 30,000 ms.
- `wait=0.` starts the target and returns without a timeout.
- Finite waits poll `STATE.RUN()` in one-second slices until the deadline.
- PRACTICE logical conditions parenthesize each operand, for example
  `(STATE.RUN())&&(OS.TIMER()<&deadline)`.
- The stopped location uses `Register(PC)`, and symbol lookup uses
  `sYmbol.FUNCTION(PP())`.

The script reports `running`, `stopped`, or `timeout`; PRACTICE failures use
the `[t32mcp: script failed]` cleanup path. On timeout it breaks the target,
waits briefly for the stop, and prints the target state and PC.

## Transcript and server log events

`--transcript FILE` and `--log-file FILE` append JSONL using schema
`t32mcp/transcript/v1`. The implementation writes both server/protocol and
request lifecycle events to each configured file; setting both options creates
two copies of the same event stream.

Typical events are:

- `server_start` and `server_stop`, including transport and version.
- `http_auth_rejected`, `http_origin_rejected`, `http_method_rejected`, and
  `protocol_parse_error` for HTTP or framing failures.
- `request_start` and `request_complete` for each MCP request.

`server_stop` is written once per process. Normal stdio EOF, HTTP receive
errors and `--http` bind failures use their normal reasons. Shutdown logging
also covers panic, Ctrl+C/SIGINT, SIGTERM, and Windows console
close/logoff/shutdown events; those reasons are `panic`, `sigint`, `sigterm`,
`ctrl_c`, `ctrl_break`, `console_close`, `logoff` or `system_shutdown`.
An untrappable `SIGKILL` or `TerminateProcess` cannot be observed by the
process. Events are flushed after each write, so completed events before a
hard kill remain in the file.

Request completion `status` is one of `ok`, `error`, `timeout`, or
`unknown_completion`. `unknown_completion` records that processing started but
the server could not establish the final target state. It is not a confirmed
cancellation.

Each event includes `schema`, `event`, UTC timestamps, `t32mcp_version`,
`tool_interface`, and `script_interface`. Request events include the request ID,
method, tool name, duration, status, and an argument summary.

Arguments are not logged verbatim. The summary contains sorted keys, key count,
serialized byte count, and a SHA-256 digest. The values of `command`, `script`,
`content`, `script_path`, and `script_name` are represented by length and hash.
Sensitive keys such as tokens, passwords, secrets, and private keys are
redacted, as are recognized bearer/token/password text patterns.

Each JSONL line is bounded to 64 KiB and is truncated rather than growing
without limit. Stdout remains reserved for MCP frames; logs go to the selected
files. If a log file cannot be opened, the server fails at startup.

Example request event:

```json
{
  "schema": "t32mcp/transcript/v1",
  "event": "request_complete",
  "request_id": 7,
  "method": "tools/call",
  "tool": "trace32_run_script",
  "status": "timeout",
  "duration_ms": 5001,
  "arguments": {
    "keys": ["script_path", "timeout"],
    "key_count": 2,
    "bytes": 61,
    "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
    "script_path": {
      "length": 31,
      "bytes": 31,
      "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
    }
  },
  "target_state": "halted",
  "practice_stack_depth": 1
}
```

## Plugin unavailable

After a runtime plugin failure, `trace32_get_status.plugins` reports the
plugin as `unavailable` with a `reason`:

```json
{
  "repo_id": "third-plugin",
  "state": "unavailable",
  "reason": "plugin exited before completing response",
  "tool_count": 3
}
```

The array does not contain a stderr tail. Common reasons are a tool-call
timeout, child exit or stdout EOF, malformed JSON, an oversized frame, a
duplicate or mismatched response ID, or an unsupported server-to-client
request.

Runtime plugin failures do not remove built-in TRACE32 tools. Fix the plugin,
then restart the host; the server does not respawn a failed child
automatically. A plugin that fails during spawn or startup handshake prevents
the host from serving at all. For that case, inspect the operator-facing
startup error and its bounded child stderr tail.

Also check:

- The resolved command and `cwd` are valid on the PowerView host.
- The prefix does not collide with a built-in or another plugin.
- Read-only mode has a manifest with `allow_read_only: true`.
- The child writes protocol JSON only to stdout and logs only to stderr.
