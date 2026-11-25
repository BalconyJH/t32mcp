// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const TRANSCRIPT_SCHEMA: &str = "t32mcp/transcript/v1";
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

const MAX_SUMMARY_CHARS: usize = 2048;
const MAX_EVENT_NAME_CHARS: usize = 128;
const MAX_NAME_CHARS: usize = 256;
const MAX_CONTEXT_VALUE_CHARS: usize = 256;
const MAX_CONTEXT_PARSE_BYTES: usize = 128 * 1024;
const MAX_EVIDENCE_CHARS: usize = 16 * 1024;
const MAX_ARGUMENT_KEYS: usize = 64;
const TRACKED_ARGUMENT_KEYS: [&str; 5] =
    ["command", "script", "content", "script_path", "script_name"];

static SHUTDOWN_LOGGING: OnceLock<ShutdownLogging> = OnceLock::new();
static PANIC_HOOK_INSTALLED: OnceLock<()> = OnceLock::new();

struct ShutdownLogging {
    transcript: Option<SharedEventWriter>,
    log_file: Option<SharedEventWriter>,
    transport: &'static str,
    written: AtomicBool,
}

#[derive(Debug)]
pub struct EventWriter {
    file: File,
    max_event_bytes: usize,
}

pub type SharedEventWriter = Arc<Mutex<EventWriter>>;

impl EventWriter {
    pub fn open(path: &Path) -> Result<SharedEventWriter, String> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| format!("cannot open event file {:?}: {error}", path))?;
        Ok(Arc::new(Mutex::new(Self {
            file,
            max_event_bytes: MAX_EVENT_BYTES,
        })))
    }

    pub fn write(&mut self, mut event: Value) -> Result<(), String> {
        redact(&mut event);
        let payload_limit = self.max_event_bytes.saturating_sub(1);
        let mut bytes = serde_json::to_vec(&event).map_err(|error| error.to_string())?;
        if bytes.len() > payload_limit {
            let summary = event
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("event exceeded the fixed transcript size limit")
                .to_string();
            bytes = truncated_event(&event, &summary, payload_limit)?;
        }
        self.file
            .write_all(&bytes)
            .and_then(|_| self.file.write_all(b"\n"))
            .and_then(|_| self.file.flush())
            .map_err(|error| format!("cannot write event file: {error}"))
    }

    pub fn write_text(&mut self, message: &str) -> Result<(), String> {
        self.write(build_event(
            "log",
            json!({
                "summary": message,
            }),
        ))
    }
}

/// Append one structured event. The event name, schema and version fields
/// always win over values supplied by callers, so a malformed field value
/// cannot change the event envelope. Secrets are redacted and the serialized
/// line is bounded before it is written.
pub fn record_event(writer: &SharedEventWriter, event: &str, fields: Value) -> Result<(), String> {
    let value = build_event(event, fields);
    writer
        .lock()
        .map_err(|_| "event writer lock poisoned".to_string())?
        .write(value)
}

/// Install process-level best-effort shutdown logging.
///
/// This covers panic, Ctrl+C/SIGINT, SIGTERM and Windows console
/// close/logoff/shutdown events. An untrappable SIGKILL or TerminateProcess
/// cannot be observed by the process; the event file is flushed after every
/// regular event, so already-written events remain intact.
pub fn install_shutdown_logging(
    transcript: Option<SharedEventWriter>,
    log_file: Option<SharedEventWriter>,
    transport: &'static str,
) {
    if transcript.is_none() && log_file.is_none() {
        return;
    }
    if SHUTDOWN_LOGGING
        .set(ShutdownLogging {
            transcript,
            log_file,
            transport,
            written: AtomicBool::new(false),
        })
        .is_err()
    {
        return;
    }
    install_panic_hook();
    install_signal_handler();
}

/// Write the one `server_stop` event for this process. Returns false when the
/// event was already written or no shutdown logging is installed.
pub fn record_shutdown_once(reason: &str, detail: Value) -> bool {
    let Some(logging) = SHUTDOWN_LOGGING.get() else {
        return false;
    };
    if logging
        .written
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return false;
    }

    let mut fields = match detail {
        Value::Object(fields) => fields,
        Value::Null => Map::new(),
        other => {
            let mut fields = Map::new();
            fields.insert("detail".to_string(), other);
            fields
        }
    };
    fields.insert("transport".to_string(), json!(logging.transport));
    fields.insert("reason".to_string(), json!(reason));
    let event = build_event("server_stop", Value::Object(fields));

    let mut wrote = false;
    if let Some(writer) = &logging.transcript {
        wrote |= write_event_with_retry(writer, event.clone());
    }
    if let Some(writer) = &logging.log_file {
        wrote |= write_event_with_retry(writer, event);
    }
    wrote
}

fn write_event_with_retry(writer: &SharedEventWriter, event: Value) -> bool {
    for _ in 0..20 {
        if let Ok(mut writer) = writer.try_lock() {
            return writer.write(event).is_ok();
        }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

fn install_panic_hook() {
    if PANIC_HOOK_INSTALLED.set(()).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = record_shutdown_once("panic", json!({ "panic": info.to_string() }));
        previous(info);
    }));
}

#[cfg(unix)]
fn install_signal_handler() {
    thread::spawn(|| {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        let reason = runtime.block_on(async {
            use tokio::signal::unix::{SignalKind, signal};

            let mut terminate = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => "sigint",
                _ = async {
                    if let Some(signal) = terminate.as_mut() {
                        signal.recv().await
                    } else {
                        std::future::pending::<Option<()>>().await
                    }
                } => "sigterm",
            }
        });
        let _ = record_shutdown_once(reason, json!({ "signal": reason }));
        std::process::exit(130);
    });
}

#[cfg(windows)]
fn install_signal_handler() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    // Failure to register only reduces shutdown coverage; it must not stop
    // the MCP server from starting.
    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
    }
}

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };

    let reason = match ctrl_type {
        CTRL_C_EVENT => "ctrl_c",
        CTRL_BREAK_EVENT => "ctrl_break",
        CTRL_CLOSE_EVENT => "console_close",
        CTRL_LOGOFF_EVENT => "logoff",
        CTRL_SHUTDOWN_EVENT => "system_shutdown",
        _ => "console_event",
    };
    let _ = record_shutdown_once(reason, json!({ "ctrl_type": ctrl_type }));
    if ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT {
        std::process::exit(130);
    }
    // Close/logoff/shutdown handlers have a short OS grace period. Returning
    // TRUE lets Windows terminate after the flushed event write.
    1
}

#[cfg(not(any(unix, windows)))]
fn install_signal_handler() {}

fn build_event(event: &str, fields: Value) -> Value {
    let mut object = match fields {
        Value::Object(object) => object,
        Value::Null => Map::new(),
        other => {
            let mut object = Map::new();
            object.insert("detail".to_string(), other);
            object
        }
    };
    let (timestamp, unix_seconds) = utc_now();
    object.insert("schema".to_string(), json!(TRANSCRIPT_SCHEMA));
    object.insert(
        "event".to_string(),
        json!(take_chars(event, MAX_EVENT_NAME_CHARS)),
    );
    object.insert("ts_utc".to_string(), timestamp);
    object.insert("ts_unix_seconds".to_string(), json!(unix_seconds));
    object.insert(
        "t32mcp_version".to_string(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    object.insert(
        "tool_interface".to_string(),
        json!(crate::TOOL_INTERFACE_VERSION),
    );
    object.insert(
        "script_interface".to_string(),
        json!(crate::execution_policy::SCRIPT_INTERFACE_VERSION),
    );
    Value::Object(object)
}

fn truncated_event(event: &Value, summary: &str, limit: usize) -> Result<Vec<u8>, String> {
    let mut keep = summary.chars().count().min(MAX_SUMMARY_CHARS);
    loop {
        let envelope = truncation_envelope(event, summary, keep);
        let bytes = serde_json::to_vec(&envelope).map_err(|error| error.to_string())?;
        if bytes.len() <= limit {
            return Ok(bytes);
        }
        if keep == 0 {
            let minimal = json!({
                "schema": TRANSCRIPT_SCHEMA,
                "event": "truncated",
                "truncated": true,
            });
            let bytes = serde_json::to_vec(&minimal).map_err(|error| error.to_string())?;
            if bytes.len() <= limit {
                return Ok(bytes);
            }
            return Err(format!(
                "event size limit {limit} is too small for a transcript event"
            ));
        }
        keep /= 2;
    }
}

fn truncation_envelope(event: &Value, summary: &str, summary_chars: usize) -> Value {
    let mut object = Map::new();
    object.insert("schema".to_string(), json!(TRANSCRIPT_SCHEMA));
    let event_name = event
        .get("event")
        .and_then(Value::as_str)
        .map(|event| take_chars(event, MAX_EVENT_NAME_CHARS))
        .unwrap_or_else(|| "truncated".to_string());
    object.insert("event".to_string(), json!(event_name));
    for key in [
        "ts_utc",
        "ts_unix_seconds",
        "t32mcp_version",
        "tool_interface",
        "script_interface",
        "request_id",
        "method",
        "tool",
        "status",
    ] {
        if let Some(value) = event.get(key) {
            let value = match value {
                Value::String(text) => json!(take_chars(text, MAX_NAME_CHARS)),
                Value::Number(_) | Value::Bool(_) | Value::Null => value.clone(),
                _ => continue,
            };
            object.insert(key.to_string(), value);
        }
    }
    object.insert("truncated".to_string(), json!(true));
    if summary_chars > 0 {
        object.insert(
            "summary".to_string(),
            json!(summary.chars().take(summary_chars).collect::<String>()),
        );
    }
    Value::Object(object)
}

fn utc_now() -> (Value, u64) {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => (
            json!(format_rfc3339(duration.as_secs(), duration.subsec_millis())),
            duration.as_secs(),
        ),
        Err(_) => (Value::Null, 0),
    }
}

fn format_rfc3339(seconds: u64, millis: u32) -> String {
    let days = seconds / 86_400;
    let remaining = seconds % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        remaining / 3_600,
        (remaining % 3_600) / 60,
        remaining % 60
    )
}

fn civil_from_days(days_since_unix_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_unix_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day as u32)
}

fn redact(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, value) in object.iter_mut() {
                let lower = key.to_ascii_lowercase();
                if is_sensitive_key(&lower) {
                    *value = json!("[REDACTED]");
                } else {
                    redact(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        Value::String(text) => {
            *text = redact_text(text);
        }
        _ => {}
    }
}

fn is_sensitive_key(lowercase_key: &str) -> bool {
    lowercase_key.contains("token")
        || lowercase_key.contains("password")
        || lowercase_key.contains("secret")
        || lowercase_key.contains("private_key")
}

fn redact_text(text: &str) -> String {
    const MARKERS: [&str; 5] = ["bearer ", "token=", "password=", "secret=", "private_key="];
    let lowercase = text.to_ascii_lowercase();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut search_from = 0;
    loop {
        let Some((marker, index)) = MARKERS
            .iter()
            .filter_map(|marker| {
                lowercase[search_from..]
                    .find(marker)
                    .map(|index| (*marker, search_from + index))
            })
            .min_by_key(|(_, index)| *index)
        else {
            break;
        };
        if index < cursor {
            search_from = cursor;
            continue;
        }
        let value_start = index + marker.len();
        let mut value_end = value_start;
        for (offset, character) in text[value_start..].char_indices() {
            if character.is_whitespace() || matches!(character, ',' | ';' | '"' | '\'' | '}' | ']')
            {
                break;
            }
            value_end = value_start + offset + character.len_utf8();
        }
        output.push_str(&text[cursor..value_start]);
        output.push_str("[REDACTED]");
        cursor = value_end;
        search_from = value_end;
    }
    output.push_str(&text[cursor..]);
    output
}

pub fn record_request(
    writer: &SharedEventWriter,
    event: &str,
    request: &crate::mcp::JsonrpcRequest,
    response: Option<&Value>,
    duration_ms: Option<u128>,
) -> Result<(), String> {
    let phase = match event {
        "start" | "request_start" => "start",
        "complete" | "request_complete" => "complete",
        _ => event,
    };
    let event_name = match phase {
        "start" => "request_start",
        "complete" => "request_complete",
        _ => event,
    };
    let mut fields = Map::new();
    fields.insert("phase".to_string(), json!(phase));
    let request_id = serde_json::to_value(&request.id).unwrap_or(Value::Null);
    fields.insert(
        "request_id".to_string(),
        match request_id {
            Value::String(text) => json!(take_chars(&text, MAX_NAME_CHARS)),
            value => value,
        },
    );
    fields.insert(
        "method".to_string(),
        json!(take_chars(&request.method, MAX_NAME_CHARS)),
    );
    if let Some(tool) = request.params.get("name").and_then(Value::as_str) {
        fields.insert("tool".to_string(), json!(take_chars(tool, MAX_NAME_CHARS)));
    }
    if let Some(arguments) = request.params.get("arguments") {
        fields.insert("arguments".to_string(), summarize_arguments(arguments));
    }
    let status = if phase == "start" {
        "started"
    } else {
        classify_status(response)
    };
    fields.insert("status".to_string(), json!(status));
    fields.insert(
        "duration_ms".to_string(),
        duration_ms
            .map(|duration| json!(duration.min(u64::MAX as u128) as u64))
            .unwrap_or(Value::Null),
    );
    if let Some(response) = response {
        if let Some(summary) = result_summary(response.get("result")) {
            fields.insert("summary".to_string(), json!(summary));
        }
        if let Some(error) = response.get("error") {
            let error = summarize_error(error);
            if let Some(code) = error.get("code") {
                fields.insert("error_code".to_string(), code.clone());
            }
            if let Some(message) = error.get("message") {
                fields.insert("error_message".to_string(), message.clone());
            }
            fields.insert("error".to_string(), error);
        }
        if let Some(Value::Object(context)) = extract_target_context(response) {
            fields.extend(context);
        }
    }
    record_event(writer, event_name, Value::Object(fields))
}

fn classify_status(response: Option<&Value>) -> &'static str {
    let Some(response) = response else {
        return "error";
    };
    let evidence = status_evidence(response);
    if evidence.contains("unknown_completion") {
        return "unknown_completion";
    }
    if evidence.contains("timeout")
        || evidence.contains("timed out")
        || evidence.contains("deadline exceeded")
        || evidence.contains("deadline expired")
    {
        return "timeout";
    }
    if response.get("error").is_some() {
        return "error";
    }
    let is_error = response
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(Value::as_bool);
    if is_error == Some(true) {
        return "error";
    }
    if response.get("result").is_some() {
        "ok"
    } else {
        "error"
    }
}

fn status_evidence(response: &Value) -> String {
    let mut evidence = String::new();
    if let Some(error) = response.get("error") {
        if let Some(message) = error.get("message").and_then(Value::as_str) {
            push_evidence(&mut evidence, message);
        } else if let Some(message) = error.as_str() {
            push_evidence(&mut evidence, message);
        }
        if let Some(data) = error.get("data") {
            if let Some(data) = data.as_str() {
                push_evidence(&mut evidence, data);
            } else if let Ok(data) = serde_json::to_string(data) {
                push_evidence(&mut evidence, &data);
            }
        }
    }
    if let Some(result) = response.get("result") {
        if let Some(content) = result.get("content").and_then(Value::as_array) {
            for item in content {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    push_evidence(&mut evidence, text);
                }
            }
        }
        if let Some(structured) = result.get("structuredContent") {
            for key in ["status", "message", "error"] {
                if let Some(text) = structured.get(key).and_then(Value::as_str) {
                    push_evidence(&mut evidence, text);
                }
            }
        }
    }
    evidence.to_ascii_lowercase()
}

fn push_evidence(buffer: &mut String, text: &str) {
    if buffer.chars().count() >= MAX_EVIDENCE_CHARS {
        return;
    }
    let remaining = MAX_EVIDENCE_CHARS.saturating_sub(buffer.chars().count());
    buffer.extend(text.chars().take(remaining));
    buffer.push('\n');
}

fn result_summary(result: Option<&Value>) -> Option<String> {
    let result = result?;
    if let Some(text) = first_text_content(result) {
        return Some(bound_summary(text));
    }
    if let Some(structured) = result.get("structuredContent") {
        return serde_json::to_string(structured)
            .ok()
            .map(|text| bound_summary(&text));
    }
    None
}

fn first_text_content(result: &Value) -> Option<&str> {
    result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find_map(|item| item.get("text").and_then(Value::as_str))
        })
}

fn bound_summary(text: &str) -> String {
    let redacted = if text.len() <= MAX_CONTEXT_PARSE_BYTES
        && text.trim_start().starts_with('{')
        && let Ok(mut value) = serde_json::from_str::<Value>(text)
    {
        redact(&mut value);
        serde_json::to_string(&value).unwrap_or_else(|_| redact_text(text))
    } else {
        redact_text(text)
    };
    take_chars(&redacted, MAX_SUMMARY_CHARS)
}

fn summarize_error(error: &Value) -> Value {
    if let Some(message) = error.as_str() {
        return json!({
            "code": Value::Null,
            "message": bound_summary(message),
        });
    }
    let code = match error.get("code") {
        Some(Value::String(text)) => json!(take_chars(text, MAX_NAME_CHARS)),
        Some(value @ (Value::Number(_) | Value::Bool(_) | Value::Null)) => value.clone(),
        _ => Value::Null,
    };
    json!({
        "code": code,
        "message": error
            .get("message")
            .and_then(Value::as_str)
            .map(bound_summary)
            .unwrap_or_default(),
    })
}

fn summarize_arguments(arguments: &Value) -> Value {
    let mut redacted = arguments.clone();
    redact(&mut redacted);
    let serialized = serde_json::to_vec(&redacted).unwrap_or_default();
    let mut summary = Map::new();
    if let Some(object) = redacted.as_object() {
        let mut all_keys = object.keys().collect::<Vec<_>>();
        all_keys.sort();
        let keys = all_keys
            .iter()
            .take(MAX_ARGUMENT_KEYS)
            .map(|key| take_chars(key, MAX_NAME_CHARS))
            .collect::<Vec<_>>();
        summary.insert("keys".to_string(), json!(keys));
        summary.insert("key_count".to_string(), json!(all_keys.len()));
        if all_keys.len() > MAX_ARGUMENT_KEYS {
            summary.insert("keys_truncated".to_string(), json!(true));
        }
    } else {
        summary.insert("keys".to_string(), json!([]));
        summary.insert("key_count".to_string(), json!(0));
    }
    summary.insert("bytes".to_string(), json!(serialized.len()));
    summary.insert("sha256".to_string(), json!(sha256_hex(&serialized)));
    if let Some(object) = redacted.as_object() {
        for key in TRACKED_ARGUMENT_KEYS {
            let Some(value) = object.get(key) else {
                continue;
            };
            let serialized = serde_json::to_vec(value).unwrap_or_default();
            let (length, bytes, digest) = match value {
                Value::String(text) => (
                    text.chars().count(),
                    text.len(),
                    sha256_hex(text.as_bytes()),
                ),
                _ => (serialized.len(), serialized.len(), sha256_hex(&serialized)),
            };
            summary.insert(
                key.to_string(),
                json!({
                    "length": length,
                    "bytes": bytes,
                    "sha256": digest,
                }),
            );
        }
    }
    Value::Object(summary)
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn extract_target_context(response: &Value) -> Option<Value> {
    let result = response.get("result")?;
    let object = structured_result_object(result)?;
    let (source, instance_count) = match object.get("instances").and_then(Value::as_array) {
        Some(instances) if !instances.is_empty() => {
            let connected = instances.iter().find(|instance| {
                instance.get("state").and_then(Value::as_str) == Some("connected")
            });
            (
                connected.unwrap_or_else(|| &instances[0]),
                Some(instances.len()),
            )
        }
        _ => (&object, None),
    };
    let target = source
        .get("target")
        .filter(|value| value.is_object())
        .unwrap_or(source);
    let first_core = source
        .get("cores")
        .or_else(|| target.get("cores"))
        .and_then(Value::as_array)
        .and_then(|cores| {
            cores
                .iter()
                .find(|core| core.get("selected").and_then(Value::as_bool) == Some(true))
                .or_else(|| cores.first())
        });
    let mut context = Map::new();
    copy_scalar(
        &mut context,
        "instance_port",
        source
            .get("instance_port")
            .or_else(|| source.get("port"))
            .or_else(|| target.get("instance_port"))
            .or_else(|| target.get("port")),
    );
    copy_scalar(
        &mut context,
        "instance_id",
        source
            .get("instance_id")
            .or_else(|| target.get("instance_id")),
    );
    copy_scalar(
        &mut context,
        "target_state",
        source
            .get("target_state")
            .or_else(|| target.get("target_state"))
            .or_else(|| first_core.and_then(|core| core.get("state")))
            .or_else(|| target.get("state").filter(|value| is_target_state(value)))
            .or_else(|| source.get("state").filter(|value| is_target_state(value))),
    );
    copy_scalar(
        &mut context,
        "cpu",
        source
            .get("cpu")
            .or_else(|| target.get("cpu"))
            .or_else(|| first_core.and_then(|core| core.get("cpu"))),
    );
    copy_scalar(
        &mut context,
        "usecore",
        source.get("usecore").or_else(|| target.get("usecore")),
    );
    copy_scalar(
        &mut context,
        "selected_core",
        source
            .get("selected_core")
            .or_else(|| target.get("selected_core")),
    );
    copy_scalar(
        &mut context,
        "practice_stack_depth",
        source
            .get("practice_stack_depth")
            .or_else(|| target.get("practice_stack_depth")),
    );
    copy_scalar(
        &mut context,
        "core_count",
        source
            .get("core_count")
            .or_else(|| target.get("core_count")),
    );
    copy_scalar(
        &mut context,
        "software_version",
        source
            .get("software_version")
            .or_else(|| target.get("software_version")),
    );
    copy_scalar(
        &mut context,
        "build",
        source.get("build").or_else(|| target.get("build")),
    );
    if let Some(instance_count) = instance_count {
        context.insert("instance_count".to_string(), json!(instance_count));
    }
    (!context.is_empty()).then_some(Value::Object(context))
}

fn structured_result_object(result: &Value) -> Option<Value> {
    if let Some(structured) = result.get("structuredContent")
        && structured.is_object()
        && structured
            .as_object()
            .is_some_and(|object| !object.is_empty())
    {
        return Some(structured.clone());
    }
    let text = first_text_content(result)?;
    if text.len() > MAX_CONTEXT_PARSE_BYTES {
        return None;
    }
    let value = serde_json::from_str::<Value>(text).ok()?;
    value.is_object().then_some(value)
}

fn is_target_state(value: &Value) -> bool {
    !matches!(value.as_str(), Some("connected") | Some("not reachable"))
}

fn copy_scalar(context: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    let Some(value) = value else {
        return;
    };
    match value {
        Value::String(text) => {
            context.insert(
                key.to_string(),
                json!(take_chars(&redact_text(text), MAX_CONTEXT_VALUE_CHARS)),
            );
        }
        Value::Number(_) | Value::Bool(_) | Value::Null => {
            context.insert(key.to_string(), value.clone());
        }
        _ => {}
    }
}

fn take_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn read_events(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn request(tool: &str, arguments: Value) -> crate::mcp::JsonrpcRequest {
        let mut params = Map::new();
        params.insert("name".to_string(), json!(tool));
        params.insert("arguments".to_string(), arguments);
        crate::mcp::JsonrpcRequest {
            id: crate::mcp::RequestId::Integer(7),
            jsonrpc: "2.0".to_string(),
            method: "tools/call".to_string(),
            params,
        }
    }

    fn completion(content: &str, is_error: Option<bool>) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": {
                "content": [{"type": "text", "text": content}],
                "isError": is_error,
            },
        })
    }

    #[test]
    fn record_event_has_schema_timestamp_and_versions() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        record_event(
            &writer,
            "server_start",
            json!({
                "transport": "stdio",
                "schema": "caller-schema",
                "event": "caller-event",
                "t32mcp_version": "caller-version",
                "script_interface": 99,
                "ts_utc": "caller-time",
            }),
        )
        .unwrap();
        let events = read_events(&path);
        let event = &events[0];
        assert_eq!(event["schema"], TRANSCRIPT_SCHEMA);
        assert_eq!(event["event"], "server_start");
        assert_eq!(event["t32mcp_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(event["tool_interface"], crate::TOOL_INTERFACE_VERSION);
        assert_eq!(
            event["script_interface"],
            crate::execution_policy::SCRIPT_INTERFACE_VERSION
        );
        let timestamp = event["ts_utc"].as_str().unwrap();
        assert!(timestamp.ends_with('Z'), "{timestamp}");
        assert_eq!(&timestamp[4..5], "-");
        assert_eq!(&timestamp[7..8], "-");
        assert_eq!(&timestamp[10..11], "T");
        assert_eq!(format_rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn redacts_sensitive_keys_and_text() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        record_event(
            &writer,
            "test",
            json!({
                "token": "top-secret-token",
                "nested": {"password": "hunter2", "safe": "visible"},
                "summary": "Authorization: Bearer abcdef123456 token=also-secret",
            }),
        )
        .unwrap();
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("[REDACTED]"));
        assert!(!text.contains("top-secret-token"));
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("abcdef123456"));
        assert!(!text.contains("also-secret"));
        assert!(text.contains("visible"));
    }

    #[test]
    fn classifies_ok_error_timeout_and_unknown_completion() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        let request = request("trace32_get_status", json!({}));
        for (response, expected) in [
            (completion("ok", None), "ok"),
            (completion("ordinary tool failure", Some(true)), "error"),
            (
                completion("Request deadline exceeded: timed out", Some(true)),
                "timeout",
            ),
            (
                completion("Request deadline exceeded (unknown_completion)", Some(true)),
                "unknown_completion",
            ),
            (
                json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "error": {"code": -32601, "message": "Method not found"},
                }),
                "error",
            ),
        ] {
            record_request(&writer, "complete", &request, Some(&response), Some(3)).unwrap();
            let events = read_events(&path);
            assert_eq!(events.last().unwrap()["status"], expected);
        }
        let event = read_events(&path).pop().unwrap();
        assert_eq!(event["error"]["code"], -32601);
        assert_eq!(event["error"]["message"], "Method not found");
        assert_eq!(event["error_code"], -32601);
        assert_eq!(event["error_message"], "Method not found");
    }

    #[test]
    fn summarizes_arguments_without_raw_long_content() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        let long_command = "A".repeat(100_000);
        let request = request(
            "trace32_run_command",
            json!({
                "command": long_command,
                "token": "super-secret",
                "timeout": 5,
            }),
        );
        let response = completion("ok", None);
        record_request(&writer, "complete", &request, Some(&response), Some(9)).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&"A".repeat(1000)));
        assert!(!text.contains("super-secret"));
        assert!(text.len() < MAX_EVENT_BYTES);
        let event = &read_events(&path)[0];
        let arguments = &event["arguments"];
        assert_eq!(arguments["keys"], json!(["command", "timeout", "token"]));
        assert!(arguments["bytes"].as_u64().unwrap() > 0);
        assert_eq!(arguments["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(arguments["command"]["length"], 100_000);
        assert_eq!(
            arguments["command"]["sha256"],
            sha256_hex(long_command.as_bytes())
        );
        assert_eq!(event["request_id"], 7);
        assert_eq!(event["method"], "tools/call");
        assert_eq!(event["tool"], "trace32_run_command");
        assert_eq!(event["duration_ms"], 9);
    }

    #[test]
    fn extracts_target_context_from_structured_content() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        let request = request("trace32_get_status", json!({}));
        let response = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": {
                "content": [{"type": "text", "text": "status"}],
                "isError": false,
                "structuredContent": {
                    "instances": [{
                        "port": 20000,
                        "state": "connected",
                        "instance_id": "abc123",
                        "usecore": 2,
                        "selected_core": 1,
                        "practice_stack_depth": 3,
                        "software_version": "R.2025.02",
                        "build": "12345",
                        "cores": [{
                            "cpu": "CortexM4",
                            "state": "halted"
                        }]
                    }]
                }
            }
        });
        record_request(&writer, "complete", &request, Some(&response), Some(1)).unwrap();
        let event = &read_events(&path)[0];
        assert_eq!(event["status"], "ok");
        assert_eq!(event["instance_port"], 20000);
        assert_eq!(event["instance_id"], "abc123");
        assert_eq!(event["target_state"], "halted");
        assert_eq!(event["cpu"], "CortexM4");
        assert_eq!(event["usecore"], 2);
        assert_eq!(event["selected_core"], 1);
        assert_eq!(event["practice_stack_depth"], 3);
        assert_eq!(event["software_version"], "R.2025.02");
        assert_eq!(event["build"], "12345");
        assert_eq!(event["instance_count"], 1);
    }

    #[test]
    fn extracts_target_context_from_json_text_when_structured_content_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        let request = request("trace32_connect_target", json!({}));
        let response = completion(
            r#"{"status":"connected","port":20001,"cpu":"CortexM7","instance_id":"port-20001","usecore":1,"selected_core":0}"#,
            None,
        );
        record_request(&writer, "complete", &request, Some(&response), Some(1)).unwrap();
        let event = &read_events(&path)[0];
        assert_eq!(event["instance_port"], 20001);
        assert_eq!(event["instance_id"], "port-20001");
        assert_eq!(event["cpu"], "CortexM7");
        assert_eq!(event["usecore"], 1);
        assert_eq!(event["selected_core"], 0);
    }

    #[test]
    fn bounds_oversized_event_lines() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        record_event(
            &writer,
            "huge_event",
            json!({
                "summary": "event summary",
                "blob": "x".repeat(MAX_EVENT_BYTES * 2),
            }),
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            assert!(
                line.len() < MAX_EVENT_BYTES,
                "line was {} bytes",
                line.len()
            );
            let event: Value = serde_json::from_str(line).unwrap();
            assert_eq!(event["schema"], TRANSCRIPT_SCHEMA);
            assert_eq!(event["event"], "huge_event");
            assert_eq!(event["truncated"], true);
            assert_eq!(event["summary"], "event summary");
            assert!(event["ts_utc"].is_string());
        }
    }

    #[test]
    fn bounds_direct_writer_events_with_attacker_controlled_names() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        writer
            .lock()
            .unwrap()
            .write(json!({
                "event": "x".repeat(MAX_EVENT_BYTES * 2),
                "summary": "direct write summary",
            }))
            .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let line = text.lines().next().unwrap();
        assert!(line.len() < MAX_EVENT_BYTES);
        let event: Value = serde_json::from_str(line).unwrap();
        assert_eq!(event["truncated"], true);
        assert_eq!(event["summary"], "direct write summary");
    }

    #[test]
    fn shutdown_event_is_written_with_expected_fields() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let writer = EventWriter::open(&path).unwrap();
        let event = build_event(
            "server_stop",
            json!({
                "transport": "stdio",
                "reason": "normal_exit",
            }),
        );
        assert!(write_event_with_retry(&writer, event));
        let events = read_events(&path);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "server_stop");
        assert_eq!(events[0]["transport"], "stdio");
        assert_eq!(events[0]["reason"], "normal_exit");
    }
}
