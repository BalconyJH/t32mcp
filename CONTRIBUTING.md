# Contributing to t32mcp

Development and contributions for this independent fork take place on
[GitHub](https://github.com/BalconyJH/t32mcp). Fork-specific changes should target
this repository, not the upstream project.

## Reporting issues

Use the channels available on [this GitHub repository](https://github.com/BalconyJH/t32mcp)
for fork-specific feedback. Product support and licensing remain with Lauterbach.

Include reproduction steps, your platform, and the relevant TRACE32 and MCP client versions.

## Submitting changes

Submit [GitHub pull requests](https://github.com/BalconyJH/t32mcp/pulls) with this
fork as the base repository. Keep changes focused:

- MCP server fixes: bug fixes and improvements to the server implementation in `t32mcp-rs/`.
- Skill additions: new or improved PRACTICE scripts in `skills/`, together with corresponding updates to the skill's `SKILL.md`. Every script must be documented there.

The bundled [skill authoring guide](skills/lauterbach-trace32-skill-creator/SKILL.md)
documents the script format and headers. Follow [local verification](docs/local-verification.md)
and keep tests offline by default; hardware-side effects require explicit authorization.

### Pre-commit hooks

The [pre-commit](https://pre-commit.com) configuration includes
[gitleaks](https://github.com/gitleaks/gitleaks) for staged changes and local
formatting, build and test hooks. Install it once per clone:

```sh
uv tool install pre-commit
pre-commit install
```

## Capability changes

Prefer documented PRACTICE scripts for workflows that fit the script interface.
This fork also maintains optional native tools and MCP child plugins. Changes
to exposed interfaces should include relevant contract tests and migration
notes; advertised tools do not establish chip support or side-effect-free access.
