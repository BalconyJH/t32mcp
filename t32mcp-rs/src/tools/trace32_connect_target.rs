// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

//! Explicit TRACE32 target connection and reset workflow.

use std::time::Instant;

use super::{Context, ToolEntry, call_result, error_result, worker_call};
use crate::{mcp, t32};

fn bounded_string(value: Option<&serde_json::Value>, name: &str) -> Result<Option<String>, String> {
    let Some(value) = value else { return Ok(None) };
    let Some(value) = value.as_str() else {
        return Err(format!("{name} must be a string"));
    };
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err(format!("{name} must be 1..128 non-control characters"));
    }
    Ok(Some(value.to_string()))
}

fn cpu_token(value: Option<String>) -> Result<Option<String>, String> {
    if let Some(value) = &value
        && !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("cpu must be an alphanumeric TRACE32 CPU token".to_string());
    }
    Ok(value)
}

fn parse(args: Option<&serde_json::Value>) -> Result<t32::ConnectTargetOptions, String> {
    let object = args
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "Tool arguments must be a JSON object".to_string())?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "port" | "cpu" | "debug_port_type" | "jtag_clock" | "mode" | "acknowledge_side_effects"
        ) {
            return Err(format!("unknown argument: {key}"));
        }
    }
    let port = object
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| "port must be an integer between 1 and 65535".to_string())?;
    if object.get("acknowledge_side_effects") != Some(&serde_json::Value::Bool(true)) {
        return Err(
            "acknowledge_side_effects=true is required because attach/reset may halt the target"
                .to_string(),
        );
    }
    let mode = match object.get("mode").and_then(serde_json::Value::as_str) {
        Some("attach") | None => t32::ConnectTargetMode::Attach,
        Some("reset") => t32::ConnectTargetMode::Reset,
        Some(_) => return Err("mode must be \"attach\" or \"reset\"".to_string()),
    };
    let cpu = cpu_token(bounded_string(object.get("cpu"), "cpu")?)?;
    let debug_port_type = bounded_string(object.get("debug_port_type"), "debug_port_type")?;
    if let Some(value) = &debug_port_type
        && !matches!(value.as_str(), "SWD" | "JTAG" | "swd" | "jtag")
    {
        return Err("debug_port_type must be SWD or JTAG".to_string());
    }
    let jtag_clock = bounded_string(object.get("jtag_clock"), "jtag_clock")?;
    if let Some(value) = &jtag_clock
        && !value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_'))
    {
        return Err("jtag_clock contains unsupported characters".to_string());
    }
    Ok(t32::ConnectTargetOptions {
        port,
        cpu,
        debug_port_type,
        jtag_clock,
        mode,
    })
}

pub fn trace32_connect_target(
    args: Option<&serde_json::Value>,
    ctx: &mut Context,
) -> mcp::CallToolResult {
    if ctx.read_only {
        return error_result("This tool is disabled by --read-only");
    }
    let options = match parse(args) {
        Ok(options) => options,
        Err(error) => return error_result(&error),
    };
    let started = Instant::now();
    match worker_call(ctx, ctx.request_timeout, |response_tx| {
        t32::WorkerRequest::ConnectTarget {
            options,
            response_tx,
        }
    }) {
        Ok(Ok(mut value)) => {
            value["elapsed_ms"] = serde_json::json!(started.elapsed().as_millis());
            call_result(value.to_string(), None, Some(value))
        }
        Ok(Err(error)) | Err(error) => error_result(&error),
    }
}

pub fn entry() -> ToolEntry {
    ToolEntry {
        tool: mcp::Tool {
            annotations: None,
            description: Some(
                "Explicitly attach or reset a TRACE32 target using the serialized worker. Before connecting, inspect SYStem.CONFIG.Slave(). A second PowerView instance on the same debug port may have Slave ON, and the resulting configuration can appear as a debug port fail. The model should decide whether to execute SYStem.CONFIG.Slave OFF before retrying. Attach never resets automatically; only an eligible target/API attach failure returns confirmation_required with a proposed explicit reset action. Transport, configuration, queue, timeout, and precondition failures return a normal error. Both modes require acknowledge_side_effects=true and are disabled by --read-only.".to_string(),
            ),
            icons: Vec::new(),
            input_schema: mcp::ToolInputSchema {
                type_: "object".to_string(),
                extra: serde_json::json!({
                    "additionalProperties": false,
                    "properties": {
                        "port": {"type": "integer", "minimum": 1, "maximum": 65535},
                        "cpu": {"type": "string"},
                        "debug_port_type": {"type": "string", "enum": ["SWD", "JTAG"]},
                        "jtag_clock": {"type": "string"},
                        "mode": {"type": "string", "enum": ["attach", "reset"], "default": "attach"},
                        "acknowledge_side_effects": {"type": "boolean"}
                    },
                    "required": ["port", "acknowledge_side_effects"]
                }).as_object().unwrap().clone(),
                schema: None,
            },
            meta: None,
            name: "trace32_connect_target".to_string(),
            output_schema: Some(mcp::ToolOutputSchema {
                schema: None,
                extra: serde_json::json!({"type": "object"}).as_object().unwrap().clone(),
            }),
            title: None,
        },
        handler: trace32_connect_target,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_needs_ack_and_does_not_build_reset_by_default() {
        let options = parse(Some(&serde_json::json!({
            "port": 20000,
            "mode": "attach",
            "acknowledge_side_effects": true
        })))
        .unwrap();
        assert_eq!(options.commands(), vec!["SYStem.Up"]);
    }

    #[test]
    fn reset_is_explicit_and_unknown_fields_are_rejected() {
        let options = parse(Some(&serde_json::json!({
            "port": 20000,
            "mode": "reset",
            "acknowledge_side_effects": true
        })))
        .unwrap();
        assert_eq!(options.commands(), vec!["SYStem.RESet", "SYStem.Up"]);
        assert!(parse(Some(&serde_json::json!({"port": 20000, "oops": true}))).is_err());
        assert!(
            parse(Some(&serde_json::json!({
                "port": 20000,
                "cpu": "CortexM4F;SYStem.RESet",
                "acknowledge_side_effects": true
            })))
            .is_err()
        );
    }
}
