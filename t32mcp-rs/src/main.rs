// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

//! t32mcp: Multi-threaded MCP server by Lauterbach for agentic debugging.
//!
//! The upstream protocol and worker own the runtime; optional native inspection
//! uses the same worker, not the former rmcp server.
//!
//! MCP types are using typify based on the official JSON MCP schemas.
//! The protocol currently only defines a handful messages that are relevant
//! for us, so we use serde for serialization.

use std::{
    collections::VecDeque,
    io::Write,
    net::IpAddr,
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{Deserializer, json};

use t32mcp::{
    capabilities::TargetConfig,
    docs, execution_policy, mcp, t32,
    tools::{
        self, native, trace32_connect_target, trace32_get_status, trace32_manage_instances,
        trace32_run_command, trace32_run_script,
    },
};

// Stay compatible with older MCP versions

#[allow(dead_code)]
#[allow(clippy::enum_variant_names)]
#[allow(clippy::large_enum_variant)]
#[allow(clippy::wrong_self_convention)]
#[rustfmt::skip]
mod mcp_2025_11_25;
const MCP_VERSION_2025_11_25: &str = "2025-11-25";

const MCP_VERSION_CURRENT: &str = "2026-07-28";

const META_REQUIRED_TOOL_INTERFACE: &str = "t32mcp/requiredToolInterface";
const META_REQUIRED_SCRIPT_INTERFACE: &str = "t32mcp/requiredScriptInterface";
const META_REQUIRED_SERVER_VERSION: &str = "t32mcp/requiredServerVersion";

/// Return errors instead of panicking
fn jsonrpc_error(req: &mcp::JsonrpcRequest, code: i64, message: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": &req.id,
        "error": { "code": code, "message": message },
    })
}

fn version_meta_fields() -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert(
        "t32mcp/version".to_string(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    meta.insert(
        "t32mcp/toolInterface".to_string(),
        json!(t32mcp::TOOL_INTERFACE_VERSION),
    );
    meta.insert(
        "t32mcp/scriptInterface".to_string(),
        json!(execution_policy::SCRIPT_INTERFACE_VERSION),
    );
    meta.insert(
        "t32mcp/mcpProtocolVersions".to_string(),
        json!(t32mcp::MCP_PROTOCOL_VERSIONS),
    );
    meta
}

/// Optional client-side compatibility requirements sent in initialize or
/// server/discover `_meta`. A mismatch is a protocol error, not a warning.
fn validate_client_requirements(req: &mcp::JsonrpcRequest) -> Result<(), String> {
    let Some(meta) = req.params.get("_meta") else {
        return Ok(());
    };
    let Some(meta) = meta.as_object() else {
        return Err("_meta must be an object".to_string());
    };
    if let Some(value) = meta.get(META_REQUIRED_TOOL_INTERFACE) {
        let expected = value
            .as_str()
            .ok_or_else(|| format!("{META_REQUIRED_TOOL_INTERFACE} must be a string"))?;
        if expected != t32mcp::TOOL_INTERFACE_VERSION {
            return Err(format!(
                "client requires tool interface {expected}, but this server provides {}",
                t32mcp::TOOL_INTERFACE_VERSION
            ));
        }
    }
    if let Some(value) = meta.get(META_REQUIRED_SCRIPT_INTERFACE) {
        let expected = value
            .as_u64()
            .ok_or_else(|| format!("{META_REQUIRED_SCRIPT_INTERFACE} must be an integer"))?;
        if expected != execution_policy::SCRIPT_INTERFACE_VERSION as u64 {
            return Err(format!(
                "client requires script interface {expected}, but this server provides {}",
                execution_policy::SCRIPT_INTERFACE_VERSION
            ));
        }
    }
    if let Some(value) = meta.get(META_REQUIRED_SERVER_VERSION) {
        let expected = value
            .as_str()
            .ok_or_else(|| format!("{META_REQUIRED_SERVER_VERSION} must be a string"))?;
        if expected != env!("CARGO_PKG_VERSION") {
            return Err(format!(
                "client requires t32mcp version {expected}, but this server is {}",
                env!("CARGO_PKG_VERSION")
            ));
        }
    }
    Ok(())
}

fn exposed_plugin_tool(
    plugin: &t32mcp::plugins::PluginSession,
    tool: &t32mcp::plugins::PluginTool,
) -> serde_json::Value {
    let name = format!("{}{}", plugin.plugin.tool_prefix, tool.name);
    let annotations = tool
        .annotations
        .as_ref()
        .and_then(|value| serde_json::from_value::<mcp::ToolAnnotations>(value.clone()).ok())
        .unwrap_or_else(|| t32mcp::tools::annotations_for(&name));
    let mut value = serde_json::json!({
        "name": name,
        "description": tool.description.clone(),
        "inputSchema": tool.input_schema.clone(),
        "annotations": annotations,
    });
    if let Some(schema) = &tool.output_schema {
        value["outputSchema"] = schema.clone();
    }
    value
}

fn bounded_log_text(text: &str) -> String {
    text.chars().take(1024).collect()
}

fn record_server_event(ctx: &tools::Context, event: &str, fields: serde_json::Value) {
    if let Some(writer) = &ctx.transcript {
        let _ = t32mcp::transcript::record_event(writer, event, fields.clone());
    }
    if let Some(writer) = &ctx.log_file {
        let _ = t32mcp::transcript::record_event(writer, event, fields);
    }
}

fn record_request_event(
    ctx: &tools::Context,
    event: &str,
    request: &mcp::JsonrpcRequest,
    response: Option<&serde_json::Value>,
    duration_ms: Option<u128>,
) {
    if let Some(writer) = &ctx.transcript {
        let _ = t32mcp::transcript::record_request(writer, event, request, response, duration_ms);
    }
    if let Some(writer) = &ctx.log_file {
        let _ = t32mcp::transcript::record_request(writer, event, request, response, duration_ms);
    }
}

fn process_request(req: &mcp::JsonrpcRequest, ctx: &mut tools::Context) -> serde_json::Value {
    let started = Instant::now();
    record_request_event(ctx, "start", req, None, None);
    let response = process_request_inner(req, ctx);
    let duration_ms = started.elapsed().as_millis();
    record_request_event(ctx, "complete", req, Some(&response), Some(duration_ms));
    response
}

fn process_request_inner(req: &mcp::JsonrpcRequest, ctx: &mut tools::Context) -> serde_json::Value {
    ctx.request_started = Instant::now();
    eprintln!("processing request {}: {}", req.id, req.method);
    match req.method.as_str() {
        "initialize" => {
            let Some(protocol_version) = req.params.get("protocolVersion").and_then(|v| v.as_str())
            else {
                return jsonrpc_error(
                    req,
                    -32602,
                    "Invalid params: initialize request missing protocolVersion",
                );
            };
            if let Err(message) = validate_client_requirements(req) {
                return jsonrpc_error(
                    req,
                    -32602,
                    &format!("Incompatible client requirements: {message}"),
                );
            }

            // Version negotiation: if the requested version is not supported, the server
            // answers with a version it supports and the client decides whether to continue.
            if protocol_version != MCP_VERSION_2025_11_25 {
                eprintln!(
                    "client requested MCP version {protocol_version}, answering with {MCP_VERSION_2025_11_25}"
                );
            }
            let result = mcp_2025_11_25::InitializeResult {
                capabilities: mcp_2025_11_25::ServerCapabilities {
                    logging: serde_json::Map::new(),
                    prompts: Some(mcp_2025_11_25::ServerCapabilitiesPrompts {
                        list_changed: Some(false),
                    }),
                    resources: Some(mcp_2025_11_25::ServerCapabilitiesResources {
                        list_changed: Some(false),
                        subscribe: Some(false),
                    }),
                    tools: Some(mcp_2025_11_25::ServerCapabilitiesTools {
                        list_changed: Some(false),
                    }),
                    ..Default::default()
                },
                instructions: Some(ctx.instructions.clone()),
                meta: version_meta_fields(),
                protocol_version: MCP_VERSION_2025_11_25.to_string(),
                server_info: mcp_2025_11_25::Implementation {
                    description: Some(format!(
                        "t32mcp tool_interface={} script_interface={}",
                        t32mcp::TOOL_INTERFACE_VERSION,
                        execution_policy::SCRIPT_INTERFACE_VERSION
                    )),
                    icons: Vec::new(),
                    name: "t32mcp".to_string(),
                    title: None,
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    website_url: None,
                },
            };

            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "server/discover" => {
            let Some(protocol_version) = req
                .params
                .get("_meta")
                .and_then(|v| v.get("io.modelcontextprotocol/protocolVersion"))
                .and_then(|v| v.as_str())
            else {
                return jsonrpc_error(
                    req,
                    -32602,
                    "Invalid params: server/discover request missing protocolVersion",
                );
            };

            if protocol_version != MCP_VERSION_CURRENT {
                return jsonrpc_error(
                    req,
                    -32602,
                    &format!(
                        "Invalid params: server/discover expects protocolVersion \
                         {MCP_VERSION_CURRENT}, got {protocol_version}"
                    ),
                );
            }
            if let Err(message) = validate_client_requirements(req) {
                return jsonrpc_error(
                    req,
                    -32602,
                    &format!("Incompatible client requirements: {message}"),
                );
            }

            let result = mcp::DiscoverResult {
                cache_scope: mcp::DiscoverResultCacheScope::Public,
                capabilities: mcp::ServerCapabilities {
                    prompts: Some(mcp::ServerCapabilitiesPrompts {
                        list_changed: Some(false),
                    }),
                    resources: Some(mcp::ServerCapabilitiesResources {
                        list_changed: Some(false),
                        subscribe: Some(false),
                    }),
                    tools: Some(mcp::ServerCapabilitiesTools {
                        list_changed: Some(false),
                    }),
                    ..Default::default()
                },
                instructions: Some(ctx.instructions.clone()),
                meta: Some(mcp::ResultMetaObject {
                    io_modelcontextprotocol_server_info: Some(mcp::Implementation {
                        description: Some(format!(
                            "t32mcp tool_interface={} script_interface={}",
                            t32mcp::TOOL_INTERFACE_VERSION,
                            execution_policy::SCRIPT_INTERFACE_VERSION
                        )),
                        icons: Vec::new(),
                        name: "t32mcp".to_string(),
                        title: None,
                        version: env!("CARGO_PKG_VERSION").to_owned(),
                        website_url: None,
                    }),
                }),
                result_type: "complete".to_string(),
                supported_versions: t32mcp::MCP_PROTOCOL_VERSIONS
                    .iter()
                    .map(|version| version.to_string())
                    .collect(),
                ttl_ms: 3600000,
            };

            let mut result = serde_json::to_value(result).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(object) = result.as_object_mut() {
                let meta = object
                    .entry("_meta")
                    .or_insert_with(|| serde_json::json!({}));
                if let Some(meta) = meta.as_object_mut() {
                    for (key, value) in version_meta_fields() {
                        meta.insert(key, value);
                    }
                }
            }
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "tools/list" => {
            let result = mcp::ListToolsResult {
                cache_scope: mcp::ListToolsResultCacheScope::Public,
                meta: None,
                next_cursor: None,
                result_type: "complete".to_string(),
                tools: ctx.tools.iter().map(|e| e.tool.clone()).collect(),
                ttl_ms: 3600000,
            };
            let mut result = serde_json::to_value(result).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(tools) = result
                .get_mut("tools")
                .and_then(serde_json::Value::as_array_mut)
            {
                for plugin in ctx.plugins.iter().filter(|plugin| plugin.is_available()) {
                    for tool in &plugin.tools {
                        tools.push(exposed_plugin_tool(plugin, tool));
                    }
                }
            }
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "resources/list" => {
            let result = mcp::ListResourcesResult {
                cache_scope: mcp::ListResourcesResultCacheScope::Public,
                meta: None,
                next_cursor: None,
                result_type: "complete".to_string(),
                resources: Vec::new(),
                ttl_ms: 3600000,
            };
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "prompts/list" => {
            let result = mcp::ListPromptsResult {
                cache_scope: mcp::ListPromptsResultCacheScope::Public,
                meta: None,
                next_cursor: None,
                result_type: "complete".to_string(),
                prompts: Vec::new(),
                ttl_ms: 3600000,
            };
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "resources/templates/list" => {
            let result = mcp::ListResourceTemplatesResult {
                cache_scope: mcp::ListResourceTemplatesResultCacheScope::Public,
                meta: None,
                next_cursor: None,
                result_type: "complete".to_string(),
                resource_templates: Vec::new(),
                ttl_ms: 3600000,
            };
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "tools/call" => {
            let tool_name = req.params.get("name").and_then(|v| v.as_str());
            let arguments = req.params.get("arguments");
            let result = match tool_name {
                Some(name) => match ctx.tools.iter().position(|e| e.tool.name == name) {
                    Some(index) => {
                        let handler = ctx.tools[index].handler;
                        handler(arguments, ctx)
                    }
                    None => {
                        let plugin_index = ctx.plugins.iter().position(|plugin| {
                            plugin.tools.iter().any(|tool| {
                                format!("{}{}", plugin.plugin.tool_prefix, tool.name) == name
                            })
                        });
                        if let Some(plugin_index) = plugin_index {
                            let log_writer = ctx.log_file.clone();
                            let plugin = &mut ctx.plugins[plugin_index];
                            let local_name = name
                                .strip_prefix(&plugin.plugin.tool_prefix)
                                .unwrap_or(name);
                            let request = json!({
                                "name": local_name,
                                "arguments": arguments.cloned().unwrap_or_else(|| json!({})),
                            });
                            match plugin.request("tools/call", request) {
                                Ok(value) => {
                                    return serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": &req.id,
                                        "result": value,
                                    });
                                }
                                Err(error) => {
                                    if let Some(writer) = &log_writer {
                                        let _ = t32mcp::transcript::record_event(
                                            writer,
                                            "plugin_error",
                                            json!({
                                                "repo_id": plugin.plugin.manifest.repo_id.clone(),
                                                "tool": name,
                                                "error": bounded_log_text(&error),
                                                "stderr_tail": bounded_log_text(
                                                    &plugin.stderr_tail()
                                                ),
                                            }),
                                        );
                                    }
                                    mcp::CallToolResult {
                                        content: vec![mcp::ContentBlock::TextContent(
                                            mcp::TextContent {
                                                annotations: None,
                                                meta: None,
                                                text: error,
                                                type_: "text".to_string(),
                                            },
                                        )],
                                        is_error: Some(true),
                                        meta: None,
                                        result_type: "complete".to_string(),
                                        structured_content: None,
                                    }
                                }
                            }
                        } else {
                            mcp::CallToolResult {
                                content: vec![mcp::ContentBlock::TextContent(mcp::TextContent {
                                    annotations: None,
                                    meta: None,
                                    text: format!("unknown tool: {name}"),
                                    type_: "text".to_string(),
                                })],
                                is_error: Some(true),
                                meta: None,
                                result_type: "complete".to_string(),
                                structured_content: None,
                            }
                        }
                    }
                },
                None => mcp::CallToolResult {
                    content: vec![mcp::ContentBlock::TextContent(mcp::TextContent {
                        annotations: None,
                        meta: None,
                        text: "missing tool name".to_string(),
                        type_: "text".to_string(),
                    })],
                    is_error: Some(true),
                    meta: None,
                    result_type: "complete".to_string(),
                    structured_content: None,
                },
            };
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": &req.id,
                "result": result,
            })
        }
        "ping" => serde_json::json!({
            "jsonrpc": "2.0",
            "id": &req.id,
            "result": {},
        }),
        _ => {
            eprintln!("request method not implemented: {}", req.method);
            jsonrpc_error(req, -32601, &format!("Method not found: {}", req.method))
        }
    }
}

/// Compares in a time that does not depend on where the first difference is.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Create a new HTTP header
fn http_into_header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
}

/// The value of the first header `name` of an HTTP request
fn http_from_header(request: &tiny_http::Request, name: &'static str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.to_string())
}

/// Send a HTTP response with CORS headers
fn http_respond<R: std::io::Read>(
    request: tiny_http::Request,
    mut response: tiny_http::Response<R>,
    cors: &[tiny_http::Header],
) {
    for h in cors {
        response.add_header(h.clone());
    }
    let _ = request.respond(response);
}

fn remote_mcp(
    address: IpAddr,
    port: u16,
    token: Option<String>,
    allowed_origins: Vec<String>,
    mut ctx: tools::Context,
) -> ExitCode {
    t32mcp::transcript::install_shutdown_logging(
        ctx.transcript.clone(),
        ctx.log_file.clone(),
        "http",
    );
    let address = SocketAddr::new(address, port);
    let server = match tiny_http::Server::http(address) {
        Ok(server) => server,
        Err(e) => {
            let error = bounded_log_text(&e.to_string());
            eprintln!("could not create http server: {error}");
            t32mcp::transcript::record_shutdown_once(
                "bind_failed",
                json!({
                    "bind": address.ip().to_string(),
                    "port": address.port(),
                    "error": error,
                }),
            );
            return ExitCode::FAILURE;
        }
    };

    eprintln!("Remote MCP server started. Listening on http://{}", address);
    record_server_event(
        &ctx,
        "server_start",
        json!({
            "transport": "http",
            "version": env!("CARGO_PKG_VERSION"),
            "bind": address.ip().to_string(),
            "port": address.port(),
            "address": format!("http://{address}"),
            "auth_required": token.is_some(),
            "allowed_origin_count": allowed_origins.len(),
            "plugin_count": ctx.plugins.len(),
            "native_tools": ctx.native.is_some(),
        }),
    );
    if token.is_none() {
        eprintln!("warning: no --token or T32MCP_TOKEN set, HTTP requests are not authenticated");
    }

    let stop_reason;
    loop {
        let mut request = match server.recv() {
            Ok(rq) => rq,
            Err(e) => {
                let error = bounded_log_text(&e.to_string());
                eprintln!("error while receiving request: {error}");
                record_server_event(
                    &ctx,
                    "transport_error",
                    json!({
                        "transport": "http",
                        "error": error,
                    }),
                );
                stop_reason = "receive_error";
                break;
            }
        };

        // Prevent that any web page could reach the server via localhost
        let cors = match http_from_header(&request, "Origin") {
            None => Vec::new(),
            Some(origin)
                if allowed_origins
                    .iter()
                    .any(|o| o.eq_ignore_ascii_case(&origin)) =>
            {
                vec![
                    http_into_header("Access-Control-Allow-Origin", &origin),
                    http_into_header("Vary", "Origin"),
                ]
            }
            Some(_) => {
                eprintln!("rejected request from a disallowed origin (see --allow-origin)");
                record_server_event(
                    &ctx,
                    "http_origin_rejected",
                    json!({
                        "transport": "http",
                        "reason": "origin_not_allowed",
                    }),
                );
                let _ = request.respond(tiny_http::Response::empty(403));
                continue;
            }
        };

        // Handle CORS preflight request
        if request.method() == &tiny_http::Method::Options && !cors.is_empty() {
            let requested_headers_present =
                http_from_header(&request, "Access-Control-Request-Headers").is_some();
            record_server_event(
                &ctx,
                "http_cors_preflight",
                json!({
                    "transport": "http",
                    "status": 204,
                    "allowed_method": "POST",
                    "requested_headers_present": requested_headers_present,
                }),
            );
            let mut response = tiny_http::Response::empty(204)
                .with_header(http_into_header("Access-Control-Allow-Methods", "POST"))
                .with_header(http_into_header("Access-Control-Max-Age", "600"));

            if let Some(h) = http_from_header(&request, "Access-Control-Request-Headers") {
                response.add_header(http_into_header("Access-Control-Allow-Headers", &h));
            }

            http_respond(request, response, &cors);
            continue;
        }

        // Without a token, every request is accepted
        let authorized = if let Some(token) = &token {
            let expected = format!("Bearer {token}");
            request
                .headers()
                .iter()
                .filter(|h| h.field.equiv("Authorization"))
                .any(|h| constant_time_eq(h.value.as_bytes(), expected.as_bytes()))
        } else {
            true
        };

        if !authorized {
            record_server_event(
                &ctx,
                "http_auth_rejected",
                json!({
                    "transport": "http",
                    "reason": "missing_or_invalid_bearer",
                    "auth_required": true,
                }),
            );
            let response = tiny_http::Response::empty(401)
                .with_header(http_into_header("WWW-Authenticate", "Bearer"));
            http_respond(request, response, &cors);
            continue;
        }

        if request.method() != &tiny_http::Method::Post {
            record_server_event(
                &ctx,
                "http_method_rejected",
                json!({
                    "transport": "http",
                    "method": bounded_log_text(request.method().as_str()),
                    "expected_method": "POST",
                }),
            );
            http_respond(request, tiny_http::Response::empty(405), &cors);
            continue;
        }

        let mut responses: Vec<serde_json::Value> = Vec::new();
        let mut code = 200;
        for message in
            Deserializer::from_reader(request.as_reader()).into_iter::<mcp::JsonrpcMessage>()
        {
            match &message {
                Ok(msg) => match msg {
                    mcp::JsonrpcMessage::Request(req) => {
                        let response = process_request(req, &mut ctx);
                        responses.push(response);
                    }
                    mcp::JsonrpcMessage::Notification(notification) => {
                        let n = notification.method.as_str();
                        code = match n {
                            "notifications/initialized" => 202,
                            _ => {
                                eprintln!("notification not supported: {n}");
                                400
                            }
                        };
                    }
                    _ => {
                        eprintln!("message type not supported: {:?}", msg);
                        code = 400;
                    }
                },
                Err(e) => {
                    code = 400;
                    let error = bounded_log_text(&e.to_string());
                    eprintln!("error parsing JSON-RPC message: {error}");
                    record_server_event(
                        &ctx,
                        "protocol_parse_error",
                        json!({
                            "transport": "http",
                            "error": error,
                        }),
                    );
                }
            }
        }

        // NOTE: Not tested yet because no server-side events yet implemented
        responses.extend(ctx.event_queue.drain(..));

        if responses.is_empty() {
            let response = tiny_http::Response::empty(code);
            http_respond(request, response, &cors);
        } else {
            let body = if responses.len() == 1 {
                serde_json::to_string(&responses[0]).unwrap()
            } else {
                serde_json::to_string(&responses).unwrap()
            };

            let response = tiny_http::Response::from_string(body)
                .with_header(http_into_header("Content-Type", "application/json"))
                .with_status_code(code);

            http_respond(request, response, &cors);
        }
    }

    t32mcp::transcript::record_shutdown_once(
        stop_reason,
        json!({
            "bind": address.ip().to_string(),
            "port": address.port(),
        }),
    );
    ExitCode::SUCCESS
}

fn local_mcp(mut ctx: tools::Context) -> ExitCode {
    t32mcp::transcript::install_shutdown_logging(
        ctx.transcript.clone(),
        ctx.log_file.clone(),
        "stdio",
    );
    eprintln!("Local MCP server started. Listening on stdin");
    record_server_event(
        &ctx,
        "server_start",
        json!({
            "transport": "stdio",
            "version": env!("CARGO_PKG_VERSION"),
            "bind": json!(null),
            "port": json!(null),
            "auth_required": false,
            "plugin_count": ctx.plugins.len(),
            "native_tools": ctx.native.is_some(),
        }),
    );
    let deserializer = Deserializer::from_reader(std::io::stdin().lock());
    let stream = deserializer.into_iter::<mcp::JsonrpcMessage>();

    for message in stream {
        match &message {
            Ok(msg) => {
                if let mcp::JsonrpcMessage::Request(req) = msg {
                    let response = process_request(req, &mut ctx);
                    let json = serde_json::to_string(&response).unwrap();
                    println!("{}", json);
                    let _ = std::io::stdout().flush();
                } else {
                    eprintln!("request expected, but got: {:?}", msg);
                }
            }
            Err(e) => {
                let error = bounded_log_text(&e.to_string());
                eprintln!("error parsing JSON-RPC message: {error}");
                record_server_event(
                    &ctx,
                    "protocol_parse_error",
                    json!({
                        "transport": "stdio",
                        "error": error,
                    }),
                );
            }
        };

        while let Some(event) = ctx.event_queue.pop_front() {
            let json = serde_json::to_string(&event).unwrap();
            println!("{}", json);
        }
        let _ = std::io::stdout().flush();
    }

    t32mcp::transcript::record_shutdown_once(
        "normal_exit",
        json!({
            "cause": "stdin_closed",
        }),
    );
    ExitCode::SUCCESS
}

fn print_version() {
    let v = env!("CARGO_PKG_VERSION").to_owned();
    let v = format!("t32mcp v{v}");

    #[cfg(debug_assertions)]
    let v = format!("{v}.debug");

    println!(
        "{v} (tool interface {}, script interface {})",
        t32mcp::TOOL_INTERFACE_VERSION,
        execution_policy::SCRIPT_INTERFACE_VERSION
    );
}

fn print_help() {
    print_version();
    println!(
        "General Options:
  --version                Print version number and exit
  -h, --help               Print this help message and exit

MCP Transport (default: stdio):
  --http PORT              Run as Remote MCP, served over HTTP
  --bind ADDRESS           Address to bind on (default: 127.0.0.1)
  --token TOKEN            Authentication Token (use with --http)
  --allow-origin ORIGIN    Allowed remote hosts (use with --http)

PowerView Connection:
  --execution-policy P     Execution Policy (required unless --config
                           supplies host.execution_policy):
                           unrestricted, scripts, strict
  --port PORT              TRACE32 Remote API TCP port (default: 20000),
                           repeatable for AMP sessions. The agent can also
                           add and remove ports dynamically itself using the
                           trace32_manage_instances tool (disabled in
                           \"strict\" execution policy mode).
  --skills DIR             Root location of agent skills (repeatable,
                           required by execution policy \"strict\")
  --require-explicit-target
                           Require request port for scripts and commands when
                           multiple PowerView instances are registered
  --request-timeout SECONDS
                           End-to-end wait limit for native/instance requests
                           (default: 60; finite positive seconds). Script,
                           command and status requests use their own timeout

Local Native Extensions (opt-in):
  --native-tools           Enable 14 local native inspection/evidence tools
  --read-only              Hide and reject script, command and instance mutation
  --target-config FILE     Session capability declarations in a JSON file
  --artifacts DIR          Absolute evidence directory (writes are opt-in)
  --log-file FILE          Append server events as JSONL
  --transcript FILE        Append MCP request lifecycle events as JSONL
  --config FILE            Host composition and MCP child-plugin config

Native hardware requests accept an optional port; with multiple registered
instances it is required. Native calls share the script worker and never
auto-halt or retry. --read-only is not a sandbox for expressions or PER/MMIO.
Deadlines include queueing and connection, but cannot cancel blocked vendor
calls. If processing started, completion and target state may remain unknown.
Legacy --t32chat has been replaced by --execution-policy unrestricted."
    );
}

fn configured_ports(
    policy: execution_policy::ExecutionPolicy,
    mut ports: Vec<u16>,
) -> Result<Vec<u16>, &'static str> {
    if ports.is_empty() {
        if policy == execution_policy::ExecutionPolicy::Strict {
            return Err("--execution-policy strict requires --port <port>");
        }
        ports.push(20000);
    }
    Ok(ports)
}

fn parse_request_timeout(argument: &str) -> Result<Duration, &'static str> {
    let invalid = "--request-timeout requires finite positive seconds within the supported range";
    let seconds = argument.parse::<f64>().map_err(|_| invalid)?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err(invalid);
    }
    let timeout = Duration::try_from_secs_f64(seconds).map_err(|_| invalid)?;
    if timeout.is_zero() || Instant::now().checked_add(timeout).is_none() {
        return Err(invalid);
    }
    Ok(timeout)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut bind_address: IpAddr = "127.0.0.1".parse().expect("default is valid");
    let mut http_port: Option<u16> = None;
    let mut token: Option<String> = None;
    let mut allowed_origins: Vec<String> = Vec::new();
    let mut t32_ports: Vec<u16> = Vec::new();
    let mut policy: Option<execution_policy::ExecutionPolicy> = None;
    let mut skill_roots: Vec<PathBuf> = Vec::new();
    let mut skills_source = docs::DEFAULT_SKILLS_SOURCE.to_string();
    let mut native_tools = false;
    let mut read_only = false;
    let mut require_explicit_target = false;
    let mut request_timeout = Duration::from_secs(60);
    let mut request_timeout_set = false;
    let mut native_options = native::NativeOptions::default();
    let mut log_file_path: Option<PathBuf> = None;
    let mut transcript_path: Option<PathBuf> = None;
    let mut plugin_config_path: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "--version" => {
                print_version();
                return ExitCode::SUCCESS;
            }
            "--native-tools" => native_tools = true,
            "--read-only" => read_only = true,
            "--require-explicit-target" => require_explicit_target = true,
            "--request-timeout" => {
                let Some(value) = args.next() else {
                    eprintln!("error: --request-timeout requires seconds");
                    return ExitCode::from(2);
                };
                request_timeout = match parse_request_timeout(&value) {
                    Ok(timeout) => timeout,
                    Err(error) => {
                        eprintln!("error: {error}");
                        return ExitCode::from(2);
                    }
                };
                request_timeout_set = true;
            }
            "--target-config" => {
                let Some(path) = args.next() else {
                    eprintln!("error: --target-config requires a JSON file");
                    return ExitCode::from(2);
                };
                match TargetConfig::load(std::path::Path::new(path.trim_matches('"'))) {
                    Ok(config) => native_options.target_config = config,
                    Err(error) => {
                        eprintln!("error: {error}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--artifacts" => {
                let Some(directory) = args.next() else {
                    eprintln!("error: --artifacts requires an absolute directory");
                    return ExitCode::from(2);
                };
                let directory = directory.trim_matches('"');
                let path = PathBuf::from(directory);
                if directory.trim().is_empty()
                    || directory.chars().any(char::is_control)
                    || !path.is_absolute()
                {
                    eprintln!("error: --artifacts requires a nonempty, absolute directory");
                    return ExitCode::from(2);
                }
                native_options.artifacts_base = path;
            }
            "--log-file" | "--transcript" => {
                let option = arg.clone();
                let Some(value) = args.next() else {
                    eprintln!("error: {option} requires a file path");
                    return ExitCode::from(2);
                };
                let path = PathBuf::from(value.trim_matches('"'));
                if path.as_os_str().is_empty() {
                    eprintln!("error: {option} requires a nonempty file path");
                    return ExitCode::from(2);
                }
                if option == "--log-file" {
                    log_file_path = Some(path);
                } else {
                    transcript_path = Some(path);
                }
            }
            "--config" => {
                let Some(value) = args.next() else {
                    eprintln!("error: --config requires a JSON file");
                    return ExitCode::from(2);
                };
                plugin_config_path = Some(PathBuf::from(value.trim_matches('"')));
            }
            "--t32chat" => {
                eprintln!(
                    "error: --t32chat is no longer supported; explicitly select \
                     --execution-policy unrestricted instead"
                );
                return ExitCode::from(2);
            }
            "--execution-policy" => match args
                .next()
                .as_deref()
                .map(execution_policy::ExecutionPolicy::parse)
            {
                Some(Some(p)) => {
                    policy = match policy {
                        Some(prev) => Some(prev.max(p)),
                        None => Some(p),
                    };
                }
                _ => {
                    eprintln!("error: --execution-policy requires unrestricted, scripts or strict");
                    return ExitCode::from(2);
                }
            },
            // just for debugging the mcp server
            "--skills-source" => match args.next() {
                Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                    skills_source = url.trim_end_matches('/').to_string();
                }
                _ => {
                    eprintln!("error: --skills-source requires an http(s) URL");
                    return ExitCode::from(2);
                }
            },
            "--skills" => match args.next() {
                Some(dir) => match std::path::absolute(&dir) {
                    Ok(root) if root.is_dir() => skill_roots.push(root),
                    _ => {
                        eprintln!("error: --skills is not a directory: {dir}");
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --skills requires a directory argument");
                    return ExitCode::from(2);
                }
            },
            "--http" => match args.next() {
                Some(port) => match port.parse() {
                    Ok(p) if p > 0 => http_port = Some(p),
                    _ => {
                        eprintln!("error: invalid --http port: {port}");
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --http requires a port argument");
                    return ExitCode::from(2);
                }
            },
            "--token" => match args.next() {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => {
                    eprintln!("error: --token requires a non-empty token");
                    return ExitCode::from(2);
                }
            },
            "--bind" => match args.next() {
                Some(t) if !t.is_empty() => match t.parse::<IpAddr>() {
                    Ok(ip) => bind_address = ip,
                    Err(_) => {
                        eprintln!("error: --bind requires an IP address, e.g. 127.0.0.1");
                        return ExitCode::from(2);
                    }
                },
                _ => {
                    eprintln!("error: --bind requires an IP address, e.g. 127.0.0.1");
                    return ExitCode::from(2);
                }
            },
            "--allow-origin" => match args.next() {
                Some(o) if o.starts_with("http://") || o.starts_with("https://") => {
                    allowed_origins.push(o.trim_end_matches('/').to_string());
                }
                _ => {
                    eprintln!(
                        "error: --allow-origin requires an origin, e.g. http://localhost:6274"
                    );
                    return ExitCode::from(2);
                }
            },
            "--port" => match args.next() {
                Some(port) => match port.parse() {
                    Ok(p) if p > 0 => {
                        if t32_ports.contains(&p) {
                            eprintln!("warning: ignoring duplicate --port: {p}");
                        } else {
                            t32_ports.push(p);
                        }
                    }
                    _ => {
                        eprintln!("error: invalid --port: {port}");
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --port requires a port argument");
                    return ExitCode::from(2);
                }
            },
            _ => {
                eprintln!("error: unknown argument: {arg}");
                return ExitCode::from(2);
            }
        }
    }

    let mut loaded_host_config = None;
    if let Some(path) = &plugin_config_path {
        match t32mcp::plugins::load_host_config(path) {
            Ok(config) => loaded_host_config = Some(config),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(2);
            }
        }
    }

    let policy = match policy {
        Some(policy) => policy,
        None => match loaded_host_config.as_ref().and_then(|config| {
            execution_policy::ExecutionPolicy::parse(&config.host.execution_policy)
        }) {
            Some(policy) => policy,
            None => {
                eprintln!("error: --execution-policy must be set: [unrestricted, scripts, strict]");
                return ExitCode::FAILURE;
            }
        },
    };

    if !request_timeout_set && let Some(config) = &loaded_host_config {
        request_timeout = Duration::from_secs(config.host.request_timeout_seconds);
    }

    if policy == execution_policy::ExecutionPolicy::Strict && skill_roots.is_empty() {
        eprintln!("error: --execution-policy strict requires --skills <directory>");
        return ExitCode::from(2);
    }

    let t32_ports = match configured_ports(policy, t32_ports) {
        Ok(ports) => ports,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };

    // --token wins over the environment variable
    // note that an argument is visible in the process list
    let token = token.or_else(|| std::env::var("T32MCP_TOKEN").ok().filter(|t| !t.is_empty()));
    if token.is_some() && http_port.is_none() {
        eprintln!("warning: --token and T32MCP_TOKEN are ignored without --http");
    }
    if !allowed_origins.is_empty() && http_port.is_none() {
        eprintln!("warning: --allow-origin is ignored without --http");
    }

    // A non-loopback --bind makes the server reachable from the network:
    // without authentication and an allowed origin, any host could reach it
    if http_port.is_some() && !bind_address.is_loopback() {
        if token.is_none() {
            eprintln!(
                "error: --bind {bind_address} is not a loopback address, it requires --token (or T32MCP_TOKEN)"
            );
            return ExitCode::from(2);
        }
        if allowed_origins.is_empty() {
            eprintln!(
                "error: --bind {bind_address} is not a loopback address, it requires --allow-origin"
            );
            return ExitCode::from(2);
        }
    }

    let mut tools = match policy {
        execution_policy::ExecutionPolicy::Unrestricted => vec![
            trace32_get_status::entry(),
            trace32_connect_target::entry(),
            trace32_run_script::entry(policy, &skills_source),
            trace32_manage_instances::entry(),
            trace32_run_command::entry(),
        ],
        execution_policy::ExecutionPolicy::Scripts => vec![
            trace32_get_status::entry(),
            trace32_connect_target::entry(),
            trace32_run_script::entry(policy, &skills_source),
            trace32_manage_instances::entry(),
        ],
        execution_policy::ExecutionPolicy::Strict => vec![
            trace32_get_status::entry(),
            trace32_connect_target::entry(),
            trace32_run_script::entry(policy, &skills_source),
        ],
    };
    if read_only {
        tools.retain(|entry| entry.tool.name == "trace32_get_status");
    }
    if native_tools {
        tools.extend(native::entries());
    }
    tools::normalize_annotations(&mut tools);

    let mut instructions = docs::server_instructions(policy, &skills_source);
    if read_only {
        instructions.push_str(
            "\nLocal --read-only is active: scripts, commands and instance management \
             are disabled. Only status and explicitly enabled native tools are available. \
             Native expressions and PER/MMIO reads are not a hardware side-effect sandbox.\n",
        );
    }
    if native_tools {
        instructions.push_str(
            "\nLocal --native-tools is active. Native operations share the script worker, \
             never auto-halt or retry, and require an explicit registered port when several \
             instances exist. Native requests use the currently selected core; they never \
             select one implicitly. Save evidence only when explicitly requested.\n",
        );
    }
    if require_explicit_target {
        instructions.push_str(
            "\nLocal --require-explicit-target is active. Script and command requests \
             must specify a registered port whenever multiple PowerView instances exist. \
             Ambiguous execution is rejected without connecting to any instance.\n",
        );
        for entry in &mut tools {
            if matches!(
                entry.tool.name.as_str(),
                "trace32_run_script" | "trace32_run_command"
            ) && let Some(description) = &mut entry.tool.description
            {
                description.push_str(
                    "\nWith this server's --require-explicit-target option, port is \
                     required when multiple instances are registered; omitted ports \
                     are rejected instead of trying another instance.",
                );
            }
        }
    }

    instructions.push_str(&format!(
        "\nWorker requests have end-to-end deadlines that include queueing and connection. \
         Script, command and status requests use their timeout argument (default: 5 seconds); \
         native and instance-management requests use --request-timeout ({} seconds). \
         An expired queued request is not_started and cannot execute later. If work already \
         started, timeout reports unknown_completion: it only stops waiting, does not cancel \
         an in-progress vendor API call or terminate PRACTICE, and target state is unknown. \
         Do not automatically retry. Worker queue saturation rejects requests as not_started.\n",
        request_timeout.as_secs_f64(),
    ));

    let mut plugins = Vec::new();
    if let Some(mut config) = loaded_host_config {
        config.host.read_only |= read_only;
        let resolved = match t32mcp::plugins::resolve_enabled(&config) {
            Ok(resolved) => resolved,
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(2);
            }
        };
        let builtin_names = tools
            .iter()
            .map(|entry| entry.tool.name.clone())
            .collect::<Vec<_>>();
        let mut sessions = Vec::new();
        for plugin in &resolved {
            match t32mcp::plugins::PluginSession::spawn(plugin.clone()) {
                Ok(session) => sessions.push(session),
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::from(2);
                }
            }
        }
        let inventories = sessions
            .iter()
            .map(|session| (&session.plugin, session.tools.as_slice()))
            .collect::<Vec<_>>();
        if let Err(error) = t32mcp::plugins::validate_exposed_names(&builtin_names, &inventories) {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
        plugins = sessions;
        instructions.push_str(&format!(
            "\n{} MCP child plugin(s) loaded after initialize/tools/list handshake.\n",
            plugins.len()
        ));
    }

    let mut worker = t32::Worker::new(t32_ports).with_explicit_target(require_explicit_target);
    let (worker_tx, worker_rx) =
        mpsc::sync_channel::<t32::QueuedRequest>(t32::WORKER_QUEUE_CAPACITY);
    let worker_handle = std::thread::spawn(move || {
        worker.run(worker_rx);
    });

    let transcript = match transcript_path {
        Some(path) => match t32mcp::transcript::EventWriter::open(&path) {
            Ok(writer) => Some(writer),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    let log_file = match log_file_path {
        Some(path) => match t32mcp::transcript::EventWriter::open(&path) {
            Ok(writer) => Some(writer),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    let ctx = tools::Context {
        event_queue: VecDeque::new(),
        instructions,
        policy,
        skill_roots,
        read_only,
        native: native_tools.then_some(native_options),
        request_started: Instant::now(),
        request_timeout,
        tools,
        worker_tx,
        transcript,
        log_file,
        plugins,
    };

    let exit_code = if let Some(port) = http_port {
        remote_mcp(bind_address, port, token, allowed_origins, ctx)
    } else {
        local_mcp(ctx)
    };

    let _ = worker_handle.join();

    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use execution_policy::ExecutionPolicy::{Scripts, Strict, Unrestricted};

    #[test]
    fn default_port_does_not_bypass_explicit_strict_configuration() {
        for policy in [Unrestricted, Scripts] {
            assert_eq!(configured_ports(policy, Vec::new()).unwrap(), vec![20000]);
        }
        assert!(configured_ports(Strict, Vec::new()).is_err());
        for policy in [Unrestricted, Scripts, Strict] {
            assert_eq!(
                configured_ports(policy, vec![20001, 20002]).unwrap(),
                vec![20001, 20002]
            );
        }
    }

    #[test]
    fn request_timeout_accepts_finite_positive_seconds() {
        assert_eq!(
            parse_request_timeout("60").unwrap(),
            Duration::from_secs(60)
        );
        assert_eq!(
            parse_request_timeout("0.025").unwrap(),
            Duration::from_millis(25)
        );
        assert_eq!(
            parse_request_timeout("1e-9").unwrap(),
            Duration::from_nanos(1)
        );
    }

    #[test]
    fn request_timeout_rejects_nonpositive_nonfinite_and_overflow_values() {
        for value in [
            "",
            "bad",
            "0",
            "-1",
            "-0",
            "NaN",
            "inf",
            "-inf",
            "1e999",
            "1e300",
            "18446744073709551616",
            "1e-99",
        ] {
            assert!(parse_request_timeout(value).is_err(), "{value}");
        }
    }
}
