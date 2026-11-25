// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

//! The trace32_get_status tool: the PowerView instances, their cores, and
//! the target state. Available in every execution policy.

use std::time::Duration;

use super::{Context, ToolEntry, call_result, error_result, worker_call};
use crate::{mcp, t32};

pub fn trace32_get_status(
    args: Option<&serde_json::Value>,
    ctx: &mut Context,
) -> mcp::CallToolResult {
    let timeout_secs = args
        .and_then(|a| a.get("timeout"))
        .and_then(|v| v.as_u64())
        .unwrap_or(5);
    let timeout = Duration::from_secs(timeout_secs);

    match worker_call(ctx, timeout, |tx| t32::WorkerRequest::QueryTargetSystem {
        timeout,
        response_tx: tx,
    }) {
        Ok(Ok(mut json)) => {
            json["t32mcp_version"] = serde_json::json!(env!("CARGO_PKG_VERSION"));
            json["tool_interface"] = serde_json::json!(crate::TOOL_INTERFACE_VERSION);
            json["script_interface"] =
                serde_json::json!(crate::execution_policy::SCRIPT_INTERFACE_VERSION);
            json["mcp_protocol_versions"] = serde_json::json!(crate::MCP_PROTOCOL_VERSIONS);
            if !ctx.plugins.is_empty() {
                json["plugins"] = serde_json::Value::Array(
                    ctx.plugins
                        .iter()
                        .map(|plugin| {
                            let mut status = plugin.status();
                            // Child stderr belongs to host diagnostics, not the
                            // MCP result. Keep it out of the tool payload.
                            if let Some(object) = status.as_object_mut() {
                                object.remove("stderr_tail");
                            }
                            status
                        })
                        .collect(),
                );
            }
            call_result(
                serde_json::to_string_pretty(&json).unwrap_or_default(),
                None,
                Some(json),
            )
        }
        Ok(Err(msg)) | Err(msg) => error_result(&msg),
    }
}

/// The complete tool: schema, description, and handler.
pub fn entry() -> ToolEntry {
    ToolEntry {
        tool: mcp::Tool {
            annotations: None,
            description: Some(include_str!("../docs/get_status.md").to_string()),
            icons: Vec::new(),
            input_schema: mcp::ToolInputSchema {
                type_: "object".to_string(),
                extra: serde_json::json!({
                    "properties": {
                        "timeout": {
                            "type": "integer",
                            "description": "End-to-end request deadline in seconds, including queueing and connection (default: 5). Stops waiting, but cannot cancel an in-progress vendor API call.",
                            "default": 5
                        }
                    },
                    "required": []
                })
                .as_object()
                .unwrap()
                .clone(),
                schema: None,
            },
            meta: None,
            name: "trace32_get_status".to_string(),
            output_schema: Some(mcp::ToolOutputSchema {
                schema: Some("https://json-schema.org/draft/2020-12/schema".to_string()),
                extra: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "t32mcp_version": {"type": "string"},
                        "tool_interface": {"type": "string"},
                        "script_interface": {"type": "integer", "minimum": 0},
                        "mcp_protocol_versions": {
                            "type": "array",
                            "items": {"type": "string"}
                        },
                        "plugins": {
                            "type": "array",
                            "description": "Configured MCP child plugins and their lifecycle state",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "repo_id": {"type": "string"},
                                    "state": {"type": "string", "enum": ["ready", "unavailable"]},
                                    "reason": {"type": ["string", "null"]},
                                    "tool_count": {"type": "integer", "minimum": 0}
                                },
                                "required": ["repo_id", "state", "tool_count"]
                            }
                        },
                        "instances": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "port": {
                                        "type": "integer",
                                        "description": "Remote API port of the PowerView instance"
                                    },
                                    "state": {
                                        "type": "string",
                                        "enum": ["connected", "not reachable"]
                                    },
                                    "error": {
                                        "type": "string",
                                        "description": "Why the instance is not reachable, or what could not be queried"
                                    },
                                    "practice": {
                                        "type": "object",
                                        "description": "PRACTICE interpreter: state, stack, windows"
                                    },
                                    "practice_stack_depth": {
                                        "type": "integer",
                                        "minimum": 0,
                                        "description": "Number of active PRACTICE frames"
                                    },
                                    "usecore": {
                                        "type": "integer",
                                        "description": "Logical USECORE perspective"
                                    },
                                    "core_count": {
                                        "type": "integer",
                                        "minimum": 1,
                                        "description": "Visible TRACE32 core count"
                                    },
                                    "selected_core": {
                                        "type": "integer",
                                        "description": "Currently selected TRACE32 core"
                                    },
                                    "instance_id": {
                                        "type": "string",
                                        "description": "Identity of the PowerView instance"
                                    },
                                    "software_version": {"type": ["string", "null"]},
                                    "build": {"type": ["string", "null"]},
                                    "cores": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "core": {
                                                    "type": "integer",
                                                    "description": "TRACE32 core number within the instance (CORE())"
                                                },
                                                "selected": {
                                                    "type": "boolean",
                                                    "description": "Whether this is the currently selected core"
                                                },
                                                "cpu_family": {
                                                    "type": "string",
                                                    "description": "CPU family"
                                                },
                                                "cpu": {
                                                    "type": "string",
                                                    "description": "CPU name"
                                                },
                                                "state": {
                                                    "type": "string",
                                                    "description": "Target state line (STATE.TARGET)"
                                                },
                                                "running": {
                                                    "type": "boolean",
                                                    "description": "Whether the core is running"
                                                },
                                                "registers": {
                                                    "type": "array",
                                                    "description": "CPU registers (only present for halted cores)",
                                                    "items": {
                                                        "type": "object",
                                                        "properties": {
                                                            "name": {
                                                                "type": "string",
                                                                "description": "Register name"
                                                            },
                                                            "value": {
                                                                "type": "string",
                                                                "description": "Register value (hex string, or array of hex strings for vector registers)",
                                                                "oneOf": [
                                                                    { "type": "string" },
                                                                    { "type": "array", "items": { "type": "string" } }
                                                                ]
                                                            }
                                                        },
                                                        "required": ["name"]
                                                    }
                                                },
                                                "error": {
                                                    "type": "string",
                                                    "description": "Error message if this core could not be queried"
                                                }
                                            },
                                            "required": ["core"]
                                        }
                                    }
                                },
                                "required": ["port", "state"]
                            }
                        }
                    },
                    "required": ["t32mcp_version", "tool_interface", "script_interface", "instances"]
                })
                .as_object()
                .unwrap()
                .clone(),
            }),
            title: None,
        },
        handler: trace32_get_status,
    }
}
