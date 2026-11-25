# MCP child-plugin contract

The host owns configuration, process lifetime, framing, handshake, validation,
and routing. A plugin owns its domain state, artifacts, and error semantics.

Repository manifests use schema `t32mcp.repo/v1`; host composition files use
`t32mcp.host/v1`. The fields and override rules are documented in
[configuration](configuration.md).

## Startup and handshake

For each enabled repository the host:

1. Loads and validates the manifest and composition overrides.
2. Applies the read-only policy.
3. Spawns the child from direct argv, with the configured `cwd`, environment,
   stdin, stdout, and stderr pipes. No shell is involved.
4. Sends MCP `initialize` with `protocolVersion: "2025-11-25"`.
5. Sends `notifications/initialized`.
6. Sends `tools/list` and validates the returned inventory.
7. Checks exposed tool names against built-in and other plugin names.

If the initialize result reports a string protocol version other than
`2025-11-25`, startup fails. A malformed inventory, missing `tools` array,
duplicate or empty local tool name, invalid `inputSchema`, invalid annotation
type, or name collision also fails startup.

An enabled plugin must complete this handshake before the host starts serving
requests. On a startup failure, the host exits rather than serving a partial
inventory. The process error reports the reason and, where available, the
repository or command identity and bounded child stderr tail. A duplicate-name
error identifies the colliding tool name.

## Framing and child output

The child protocol is MCP over stdio:

- Each stdout line is exactly one JSON-RPC object terminated by a newline.
- Child stdout must contain protocol frames only. Logs and diagnostics belong
  on stderr.
- Child stderr is drained into a bounded host diagnostic tail. The tail is not
  returned in MCP tool payloads.
- Host requests and child responses use the per-plugin `max_frame_bytes` limit.
- Incoming notifications without an `id` are ignored.

The host fails closed on any of these protocol violations:

- Malformed JSON, a non-object frame, or a missing `jsonrpc: "2.0"` field.
- A response ID that is missing, non-integer, duplicated, or not the expected
  request ID.
- A response containing both `result` and `error`, or neither.
- An `error` value that is not an object.
- An unsupported server-to-client request, including any request method that
  would require a host callback.
- A frame larger than `max_frame_bytes`, or EOF before the pending response.

Fail-closed means the host terminates the child, marks the plugin unavailable,
and returns a tool error. It does not attempt to resynchronize or answer a
plugin callback.

## Runtime failure behavior

Plugin timeouts and frame limits are independent of TRACE32 worker deadlines.
After a runtime failure the plugin is never restarted automatically.

Host writes to plugin stdin use a dedicated writer thread and a bounded queue.
Enqueue and write-acknowledgement waits have deadlines; a full queue, a child
that stops reading, or a writer-thread failure marks the plugin unavailable
and terminates the child instead of blocking the host caller.

| Failure | Child/plugin state | Current call | Later plugin calls | Built-in TRACE32 tools |
|---|---|---|---|---|
| Spawn failure at startup | Host exits before serving | No MCP call available | Not available | Not served |
| Handshake, protocol, inventory, or name-conflict failure at startup | Host exits before serving | No MCP call available | Not available | Not served |
| Tool call timeout | Child is killed; state becomes `unavailable` | Tool error with the timeout reason | Fail fast with the stored unavailable reason | Remain available |
| Child exit or stdout EOF during a call | State becomes `unavailable` | Tool error stating the child exited | Fail fast | Remain available |
| Malformed, oversized, duplicate-ID, wrong-ID, or unsupported-request frame | Child is killed; state becomes `unavailable` | The call that reads the frame fails with the protocol reason | Fail fast | Remain available |

A JSON-RPC error object returned normally by the plugin is passed through as a
tool error; that response alone does not mark the plugin unavailable.
A duplicate or stray frame queued after a completed response is detected and
failed on the next call.

## Naming and prefixes

The default exposed name is `<repo_id>__<tool>`. The resolution order is:

1. A host `tool_prefix`, when present, including an explicit empty string.
2. A nonempty manifest `tool_prefix`.
3. The default `<repo_id>__`.

A nonempty prefix must end in `__`. An empty prefix is reserved for a reviewed
stable facade such as t32perf's `perf_*` tools; it removes the namespace
protection between the plugin and all other tools.

Local plugin tool names must be nonempty and unique within the plugin. Exposed
names must be at most 128 bytes and contain no control characters. Duplicate
names against built-in tools or another plugin are rejected before requests
are served.

## Schemas, annotations, and read-only

Each plugin tool must provide an object `inputSchema`. `outputSchema` is
optional. Annotations are optional but, when present, must be an object.

The host validates child annotations as an object and forwards them when they
deserialize as MCP `ToolAnnotations`. If the child omits them or supplies an
incompatible shape, the host publishes its own conservative name-based
annotations instead. These annotations are client hints only; execution
policy, `--read-only`, and the plugin implementation remain the enforcement
boundary.

When the host is read-only, every enabled plugin must have
`allow_read_only: true` in its manifest. Otherwise startup fails. CLI
`--read-only` is ORed with the composition file's `read_only` value.

## Plugin status

When plugins are configured and `trace32_get_status` succeeds, its result
contains a `plugins` array:

```json
{
  "plugins": [
    {
      "repo_id": "t32perf",
      "state": "ready",
      "reason": null,
      "tool_count": 4
    },
    {
      "repo_id": "third-plugin",
      "state": "unavailable",
      "reason": "plugin call timed out after 15s",
      "tool_count": 2
    }
  ]
}
```

`state` is `ready` or `unavailable`. `reason` is `null` while ready and a
bounded error reason after a runtime failure. `tool_count` is the number of
tools discovered during startup. Child stderr is deliberately excluded from
this array and from all MCP tool payloads.

Use the operator-facing startup error or host diagnostics for the bounded child
stderr tail after a spawn or handshake failure.
