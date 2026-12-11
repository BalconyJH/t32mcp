# Rust integration tests

- `plugin_host.rs` launches fake Python plugins and does not need TRACE32.
- `t32_test.rs` executes PRACTICE scripts in PowerView and needs an explicitly
  approved, disposable session.

GitHub CI runs library/binary tests and compiles all integration targets without
executing `t32_test`. See [local verification](../../docs/local-verification.md)
for the offline commands.

For authorized PowerView checks, use [the local test helper](../../ci/README.md)
with `T32MCP_HARDWARE=1` and an explicit valid `T32MCP_T32_PORT`. `T32SYS` alone
does not enable hardware tests. The helper runs live tests serially and cleans
up only a simulator it started itself.

Do not run unqualified `cargo test` or `cargo nextest run` against an unapproved
session: the Rust PowerView tests do not enforce those opt-ins themselves.
Optional [nextest configuration](../.config/nextest.toml) serializes them; it
does not authorize target access.

