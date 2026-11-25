// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

//! Versioned MCP child-plugin contract.
//!
//! The host only owns configuration, process lifetime, framing, handshake and
//! routing. A plugin owns its domain state and artifacts. Commands are passed
//! directly to `std::process::Command`; no shell is involved.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const REPO_SCHEMA: &str = "t32mcp.repo/v1";
pub const HOST_SCHEMA: &str = "t32mcp.host/v1";
pub const DEFAULT_MAX_FRAME_BYTES: usize = 1024 * 1024;
const STDERR_TAIL_BYTES: usize = 8 * 1024;
const STATUS_STDERR_TAIL_BYTES: usize = 2 * 1024;
const WRITER_QUEUE_CAPACITY: usize = 8;
const MAX_WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const WRITER_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepoManifest {
    pub schema: String,
    pub repo_id: String,
    pub display_name: String,
    pub kind: String,
    pub tool_interface: String,
    pub plugin: PluginManifest,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub protocol: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub tool_prefix: String,
    #[serde(default = "default_startup_timeout")]
    pub startup_timeout_ms: u64,
    #[serde(default = "default_call_timeout")]
    pub call_timeout_ms: u64,
    #[serde(default = "default_max_frame")]
    pub max_frame_bytes: usize,
    #[serde(default)]
    pub allow_read_only: bool,
}

fn default_startup_timeout() -> u64 {
    15_000
}
fn default_call_timeout() -> u64 {
    900_000
}
fn default_max_frame() -> usize {
    DEFAULT_MAX_FRAME_BYTES
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub schema: String,
    pub host: HostSettings,
    pub repositories: Vec<RepositoryConfig>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostSettings {
    pub execution_policy: String,
    pub request_timeout_seconds: u64,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryConfig {
    pub manifest: PathBuf,
    pub enabled: bool,
    #[serde(default)]
    pub command: Option<PathBuf>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub tool_prefix: Option<String>,
    #[serde(default)]
    pub startup_timeout_ms: Option<u64>,
    #[serde(default)]
    pub call_timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_frame_bytes: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct ResolvedPlugin {
    pub manifest: RepoManifest,
    pub command: PathBuf,
    pub cwd: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub tool_prefix: String,
    pub startup_timeout: Duration,
    pub call_timeout: Duration,
    pub max_frame_bytes: usize,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_prefix(value: &str) -> bool {
    value.is_empty()
        || (value.len() <= 64
            && value.ends_with("__")
            && value[..value.len() - 2]
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')))
}

fn valid_arg(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control) && !value.contains('\0')
}

impl RepoManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != REPO_SCHEMA {
            return Err(format!("unsupported repo manifest schema: {}", self.schema));
        }
        if !valid_id(&self.repo_id) {
            return Err("repo_id must contain only letters, digits, '.', '_' or '-'".to_string());
        }
        if self.kind != "mcp-plugin" {
            return Err(format!("repo {} must have kind=mcp-plugin", self.repo_id));
        }
        if self.plugin.protocol != "mcp-stdio" {
            return Err(format!("repo {} must use protocol=mcp-stdio", self.repo_id));
        }
        if !valid_arg(&self.plugin.command)
            || self.plugin.args.iter().any(|value| !valid_arg(value))
        {
            return Err(format!(
                "repo {} has an invalid command or argument",
                self.repo_id
            ));
        }
        if !valid_prefix(&self.plugin.tool_prefix) {
            return Err(format!("repo {} has an invalid tool_prefix", self.repo_id));
        }
        if self.plugin.startup_timeout_ms == 0
            || self.plugin.call_timeout_ms == 0
            || self.plugin.max_frame_bytes == 0
            || self.plugin.max_frame_bytes > 16 * 1024 * 1024
        {
            return Err(format!(
                "repo {} has invalid timeout/frame limits",
                self.repo_id
            ));
        }
        Ok(())
    }
}

impl HostConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != HOST_SCHEMA {
            return Err(format!("unsupported host config schema: {}", self.schema));
        }
        if self.host.request_timeout_seconds == 0 {
            return Err("host.request_timeout_seconds must be positive".to_string());
        }
        if !matches!(
            self.host.execution_policy.as_str(),
            "unrestricted" | "scripts" | "strict"
        ) {
            return Err(format!(
                "unsupported host.execution_policy: {}",
                self.host.execution_policy
            ));
        }
        let mut manifests = HashSet::new();
        for repository in &self.repositories {
            if !manifests.insert(repository.manifest.clone()) {
                return Err(format!(
                    "duplicate repository manifest: {:?}",
                    repository.manifest
                ));
            }
            if let Some(prefix) = &repository.tool_prefix
                && !valid_prefix(prefix)
            {
                return Err(format!("invalid tool prefix override: {prefix}"));
            }
            if repository
                .args
                .as_ref()
                .is_some_and(|args| args.iter().any(|arg| !valid_arg(arg)))
            {
                return Err("repository args contain a control character or NUL".to_string());
            }
            if repository
                .max_frame_bytes
                .is_some_and(|size| size == 0 || size > 16 * 1024 * 1024)
            {
                return Err("repository max_frame_bytes is outside 1..16777216".to_string());
            }
        }
        Ok(())
    }
}

fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot stat {:?}: {error}", path))?;
    if !metadata.is_file() || metadata.len() > 256 * 1024 {
        return Err(format!(
            "configuration file {:?} must be a regular file <=256 KiB",
            path
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read {:?}: {error}", path))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid JSON in {:?}: {error}", path))
}

pub fn load_repo_manifest(path: &Path) -> Result<RepoManifest, String> {
    let manifest: RepoManifest = read_json_file(path)?;
    manifest.validate()?;
    Ok(manifest)
}

pub fn load_host_config(path: &Path) -> Result<HostConfig, String> {
    let config: HostConfig = read_json_file(path)?;
    config.validate()?;
    Ok(config)
}

pub fn resolve_enabled(config: &HostConfig) -> Result<Vec<ResolvedPlugin>, String> {
    config.validate()?;
    let mut result = Vec::new();
    for repository in &config.repositories {
        if !repository.enabled {
            continue;
        }
        let manifest = load_repo_manifest(&repository.manifest)?;
        if config.host.read_only && !manifest.plugin.allow_read_only {
            return Err(format!(
                "read-only host refuses external plugin {} unless manifest allows it",
                manifest.repo_id
            ));
        }
        let command = repository
            .command
            .clone()
            .unwrap_or_else(|| PathBuf::from(&manifest.plugin.command));
        if command.as_os_str().is_empty() {
            return Err(format!("plugin {} has an empty command", manifest.repo_id));
        }
        let prefix = repository.tool_prefix.clone().unwrap_or_else(|| {
            if manifest.plugin.tool_prefix.is_empty() {
                format!("{}__", manifest.repo_id)
            } else {
                manifest.plugin.tool_prefix.clone()
            }
        });
        if !valid_prefix(&prefix) {
            return Err(format!(
                "plugin {} has invalid resolved prefix",
                manifest.repo_id
            ));
        }
        result.push(ResolvedPlugin {
            startup_timeout: Duration::from_millis(
                repository
                    .startup_timeout_ms
                    .unwrap_or(manifest.plugin.startup_timeout_ms),
            ),
            call_timeout: Duration::from_millis(
                repository
                    .call_timeout_ms
                    .unwrap_or(manifest.plugin.call_timeout_ms),
            ),
            max_frame_bytes: repository
                .max_frame_bytes
                .unwrap_or(manifest.plugin.max_frame_bytes),
            args: repository
                .args
                .clone()
                .unwrap_or_else(|| manifest.plugin.args.clone()),
            cwd: repository.cwd.clone(),
            env: repository.env.clone(),
            tool_prefix: prefix,
            command,
            manifest,
        });
    }
    Ok(result)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PluginTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(rename = "outputSchema", default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub annotations: Option<Value>,
}

#[derive(Debug, Default)]
struct BoundedTail {
    bytes: Vec<u8>,
}

impl BoundedTail {
    fn append(&mut self, chunk: &[u8]) {
        if chunk.len() >= STDERR_TAIL_BYTES {
            self.bytes.clear();
            self.bytes
                .extend_from_slice(&chunk[chunk.len() - STDERR_TAIL_BYTES..]);
            return;
        }
        let excess = self
            .bytes
            .len()
            .saturating_add(chunk.len())
            .saturating_sub(STDERR_TAIL_BYTES);
        if excess > 0 {
            self.bytes.drain(..excess);
        }
        self.bytes.extend_from_slice(chunk);
    }

    fn text(&self) -> String {
        let text = String::from_utf8_lossy(&self.bytes);
        utf8_tail(&text, STDERR_TAIL_BYTES).to_string()
    }
}

type SharedStderr = Arc<Mutex<BoundedTail>>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum PluginHealth {
    Ready,
    Unavailable { reason: String },
}

impl PluginHealth {
    fn state(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Unavailable { .. } => "unavailable",
        }
    }

    fn reason(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::Unavailable { reason } => Some(reason),
        }
    }
}

#[derive(Debug)]
struct WriterRequest {
    message: Value,
    ack: mpsc::Sender<Result<(), String>>,
}

#[derive(Debug)]
pub struct PluginSession {
    pub plugin: ResolvedPlugin,
    child: Child,
    writer: Option<SyncSender<WriterRequest>>,
    writer_thread: Option<JoinHandle<()>>,
    responses: Receiver<Result<Vec<u8>, String>>,
    next_id: u64,
    pub tools: Vec<PluginTool>,
    health: PluginHealth,
    stderr: SharedStderr,
    stderr_thread: Option<JoinHandle<()>>,
    child_terminated: bool,
    seen_response_ids: HashSet<u64>,
}

impl PluginSession {
    pub fn spawn(plugin: ResolvedPlugin) -> Result<Self, String> {
        let mut command = Command::new(&plugin.command);
        command
            .args(&plugin.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &plugin.cwd {
            command.current_dir(cwd);
        }
        command.envs(&plugin.env);
        let mut child = command.spawn().map_err(|error| {
            startup_error_with_stderr(
                format!(
                    "plugin {} failed to spawn {:?}: {error}",
                    plugin.manifest.repo_id, plugin.command
                ),
                "",
            )
        })?;
        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                terminate_detached_child(&mut child);
                return Err(startup_error_with_stderr(
                    format!("plugin {} stdin was not piped", plugin.manifest.repo_id),
                    "",
                ));
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                terminate_detached_child(&mut child);
                return Err(startup_error_with_stderr(
                    format!("plugin {} stdout was not piped", plugin.manifest.repo_id),
                    "",
                ));
            }
        };
        let stderr = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                terminate_detached_child(&mut child);
                return Err(startup_error_with_stderr(
                    format!("plugin {} stderr was not piped", plugin.manifest.repo_id),
                    "",
                ));
            }
        };
        let stderr_buffer = Arc::new(Mutex::new(BoundedTail::default()));
        let stderr_copy = Arc::clone(&stderr_buffer);
        let stderr_thread = thread::spawn(move || drain_stderr(stderr, stderr_copy));
        let (writer, writer_thread) = spawn_writer(stdin, plugin.max_frame_bytes);
        let (response_tx, responses) = mpsc::channel();
        let max_frame = plugin.max_frame_bytes;
        thread::spawn(move || read_frames(stdout, max_frame, response_tx));
        let mut session = Self {
            plugin,
            child,
            writer: Some(writer),
            writer_thread: Some(writer_thread),
            responses,
            next_id: 1,
            tools: Vec::new(),
            health: PluginHealth::Ready,
            stderr: stderr_buffer,
            stderr_thread: Some(stderr_thread),
            child_terminated: false,
            seen_response_ids: HashSet::new(),
        };
        if let Err(error) = session.handshake() {
            return Err(session.startup_failure(error));
        }
        Ok(session)
    }

    fn handshake(&mut self) -> Result<(), String> {
        let initialize = self.request_with_timeout(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "t32mcp", "version": env!("CARGO_PKG_VERSION")}
            }),
            self.plugin.startup_timeout,
        )?;
        if let Some(version) = initialize.get("protocolVersion").and_then(Value::as_str)
            && version != "2025-11-25"
        {
            return Err(format!(
                "plugin {} negotiated unsupported MCP protocol version {version}",
                self.plugin.manifest.repo_id
            ));
        }
        self.notify(
            "notifications/initialized",
            json!({}),
            self.plugin.startup_timeout,
        )?;
        let response =
            self.request_with_timeout("tools/list", json!({}), self.plugin.startup_timeout)?;
        let tools = response
            .get("tools")
            .cloned()
            .ok_or_else(|| "plugin tools/list response has no tools array".to_string())?;
        self.tools = serde_json::from_value(tools)
            .map_err(|error| format!("invalid plugin tool inventory: {error}"))?;
        validate_inventory(&self.plugin, &self.tools)
    }

    fn notify(&mut self, method: &str, params: Value, timeout: Duration) -> Result<(), String> {
        let message = json!({"jsonrpc":"2.0", "method": method, "params": params});
        self.write_message(&message, write_budget(timeout))
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_with_timeout(method, params, self.plugin.call_timeout)
    }

    pub fn stderr_tail(&self) -> String {
        shared_stderr_text(&self.stderr)
    }

    pub fn is_available(&self) -> bool {
        matches!(self.health, PluginHealth::Ready)
    }

    pub fn status(&self) -> Value {
        status_value(
            &self.plugin,
            &self.health,
            self.tools.len(),
            &self.stderr_tail(),
        )
    }

    fn request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if let Some(message) = unavailable_message(&self.plugin, &self.health) {
            return Err(message);
        }
        let started = Instant::now();
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({"jsonrpc":"2.0", "id": id, "method": method, "params": params});
        let remaining = timeout
            .checked_sub(started.elapsed())
            .unwrap_or(Duration::ZERO);
        if let Err(error) = self.write_message(&message, write_budget(remaining)) {
            return Err(error);
        }
        loop {
            let remaining = timeout
                .checked_sub(started.elapsed())
                .unwrap_or(Duration::ZERO);
            if remaining.is_zero() {
                let reason = response_wait_failure(mpsc::RecvTimeoutError::Timeout, timeout);
                return Err(self.fail_closed(reason));
            }
            let frame = match self.responses.recv_timeout(remaining) {
                Ok(frame) => frame,
                Err(error) => {
                    let reason = response_wait_failure(error, timeout);
                    return Err(self.fail_closed(reason));
                }
            };
            let frame = match frame {
                Ok(frame) => frame,
                Err(error) => return Err(self.fail_closed(error)),
            };
            match parse_incoming_frame(&frame, id, &mut self.seen_response_ids) {
                Ok(IncomingFrame::Ignored) => continue,
                Ok(IncomingFrame::Response(result)) => return Ok(result),
                Ok(IncomingFrame::RemoteError(error)) => return Err(error),
                Err(error) => return Err(self.fail_closed(error)),
            }
        }
    }

    fn write_message(&mut self, message: &Value, timeout: Duration) -> Result<(), String> {
        if let Some(message) = unavailable_message(&self.plugin, &self.health) {
            return Err(message);
        }
        let started = Instant::now();
        let (ack, acknowledged) = mpsc::channel();
        let request = WriterRequest {
            message: message.clone(),
            ack,
        };
        let enqueued = match self.writer.as_ref() {
            Some(writer) => enqueue_write(writer, request, timeout),
            None => {
                return Err(self.fail_closed("plugin writer thread is not running"));
            }
        };
        if let Err(error) = enqueued {
            return Err(self.fail_closed(error));
        }
        let remaining = timeout
            .checked_sub(started.elapsed())
            .unwrap_or(Duration::ZERO);
        match acknowledged.recv_timeout(remaining) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(self.fail_closed(error)),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(self.fail_closed(format!(
                "plugin stdin write timed out after {timeout:?} waiting for writer acknowledgement"
            ))),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(self.fail_closed("plugin writer thread exited without acknowledging the frame"))
            }
        }
    }

    fn fail_closed(&mut self, reason: impl Into<String>) -> String {
        if let PluginHealth::Unavailable { reason } = &self.health {
            return unavailable_error(&self.plugin, reason);
        }
        let reason = reason.into();
        self.health = PluginHealth::Unavailable {
            reason: reason.clone(),
        };
        self.terminate_child();
        self.finish_stderr_reader();
        unavailable_error(&self.plugin, &reason)
    }

    fn startup_failure(&mut self, error: String) -> String {
        let message = self.fail_closed(error);
        startup_error_with_stderr(message, &self.stderr_tail())
    }

    fn terminate_child(&mut self) {
        if self.child_terminated {
            return;
        }
        self.child_terminated = true;
        self.writer.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.finish_writer_thread();
    }

    fn finish_stderr_reader(&mut self) {
        let Some(handle) = self.stderr_thread.take() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }

    fn finish_writer_thread(&mut self) {
        let Some(handle) = self.writer_thread.take() else {
            return;
        };
        let deadline = Instant::now() + WRITER_JOIN_TIMEOUT;
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
impl PluginSession {
    fn test_with_writer(
        plugin: ResolvedPlugin,
        child: Child,
        writer: SyncSender<WriterRequest>,
    ) -> Self {
        let (_response_tx, responses) = mpsc::channel();
        Self {
            plugin,
            child,
            writer: Some(writer),
            writer_thread: None,
            responses,
            next_id: 1,
            tools: Vec::new(),
            health: PluginHealth::Ready,
            stderr: Arc::new(Mutex::new(BoundedTail::default())),
            stderr_thread: None,
            child_terminated: false,
            seen_response_ids: HashSet::new(),
        }
    }
}

impl Drop for PluginSession {
    fn drop(&mut self) {
        self.terminate_child();
    }
}

pub fn validate_inventory(plugin: &ResolvedPlugin, tools: &[PluginTool]) -> Result<(), String> {
    let mut names = HashSet::new();
    for tool in tools {
        if tool.name.is_empty() || !names.insert(tool.name.clone()) {
            return Err(format!(
                "plugin {} has duplicate/empty tool name",
                plugin.manifest.repo_id
            ));
        }
        let exposed = format!("{}{}", plugin.tool_prefix, tool.name);
        if exposed.len() > 128 || exposed.chars().any(char::is_control) {
            return Err(format!(
                "plugin {} exposes invalid tool name {exposed:?}",
                plugin.manifest.repo_id
            ));
        }
        if !tool.input_schema.is_object() {
            return Err(format!(
                "plugin tool {exposed} inputSchema must be an object"
            ));
        }
        if tool
            .annotations
            .as_ref()
            .is_some_and(|annotations| !annotations.is_object())
        {
            return Err(format!(
                "plugin tool {exposed} annotations must be an object"
            ));
        }
    }
    Ok(())
}

pub fn validate_exposed_names(
    builtin_names: &[String],
    plugins: &[(&ResolvedPlugin, &[PluginTool])],
) -> Result<(), String> {
    let mut names: HashSet<String> = builtin_names.iter().cloned().collect();
    if names.len() != builtin_names.len() {
        return Err("duplicate built-in tool name".to_string());
    }
    for (plugin, tools) in plugins {
        for tool in *tools {
            let exposed = format!("{}{}", plugin.tool_prefix, tool.name);
            if !names.insert(exposed.clone()) {
                return Err(format!("duplicate exposed tool name: {exposed}"));
            }
        }
    }
    Ok(())
}

fn spawn_writer(
    stdin: ChildStdin,
    max_frame_bytes: usize,
) -> (SyncSender<WriterRequest>, JoinHandle<()>) {
    let (sender, requests) = mpsc::sync_channel(WRITER_QUEUE_CAPACITY);
    let handle = thread::spawn(move || writer_loop(stdin, requests, max_frame_bytes));
    (sender, handle)
}

fn writer_loop(mut stdin: ChildStdin, requests: Receiver<WriterRequest>, max_frame_bytes: usize) {
    while let Ok(request) = requests.recv() {
        let WriterRequest { message, ack } = request;
        let result = write_frame(&mut stdin, &message, max_frame_bytes);
        let fatal = result.is_err();
        let ack_failed = ack.send(result).is_err();
        if fatal || ack_failed {
            return;
        }
    }
}

fn enqueue_write(
    writer: &SyncSender<WriterRequest>,
    request: WriterRequest,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut pending = Some(request);
    loop {
        match writer.try_send(pending.take().expect("writer request is present")) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(request)) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(format!(
                        "plugin stdin write queue timed out after {timeout:?}"
                    ));
                }
                pending = Some(request);
                let wait = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(1));
                thread::sleep(wait);
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err("plugin writer thread exited before accepting the frame".to_string());
            }
        }
    }
}

fn write_budget(remaining: Duration) -> Duration {
    remaining.min(MAX_WRITE_TIMEOUT)
}

fn write_frame(writer: &mut ChildStdin, value: &Value, max: usize) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > max {
        return Err(format!("plugin frame exceeds {max} bytes"));
    }
    writer
        .write_all(&bytes)
        .map_err(|error| format!("plugin stdin write failed: {error}"))?;
    writer
        .flush()
        .map_err(|error| format!("plugin stdin flush failed: {error}"))
}

fn drain_stderr(mut reader: ChildStderr, target: SharedStderr) {
    let mut chunk = [0_u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return,
            Ok(read) => {
                let mut tail = target
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                tail.append(&chunk[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
    }
}

fn read_frames<R: Read>(stdout: R, max: usize, sender: mpsc::Sender<Result<Vec<u8>, String>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = {
            let mut limited = reader.by_ref().take((max as u64).saturating_add(1));
            limited.read_until(b'\n', &mut line)
        };
        match read {
            Ok(0) => {
                let _ = sender.send(Err("plugin exited before completing response".to_string()));
                return;
            }
            Ok(_) if line.len() > max => {
                let _ = sender.send(Err(format!("plugin frame exceeds {max} bytes")));
                return;
            }
            Ok(_) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if sender.send(Ok(line)).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = sender.send(Err(format!("plugin stdout read failed: {error}")));
                return;
            }
        }
    }
}

fn shared_stderr_text(target: &SharedStderr) -> String {
    target
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .text()
}

fn utf8_tail(value: &str, max_bytes: usize) -> &str {
    let mut start = value.len().saturating_sub(max_bytes);
    while !value.is_char_boundary(start) {
        start += 1;
    }
    &value[start..]
}

fn unavailable_error(plugin: &ResolvedPlugin, reason: &str) -> String {
    format!(
        "plugin {} is unavailable: {reason}",
        plugin.manifest.repo_id
    )
}

fn unavailable_message(plugin: &ResolvedPlugin, health: &PluginHealth) -> Option<String> {
    health
        .reason()
        .map(|reason| unavailable_error(plugin, reason))
}

fn startup_error_with_stderr(message: String, stderr_tail: &str) -> String {
    if stderr_tail.is_empty() {
        format!("{message}; child stderr: <empty>")
    } else {
        format!("{message}; child stderr:\n{stderr_tail}")
    }
}

fn status_value(
    plugin: &ResolvedPlugin,
    health: &PluginHealth,
    tool_count: usize,
    stderr_tail: &str,
) -> Value {
    json!({
        "repo_id": plugin.manifest.repo_id,
        "state": health.state(),
        "reason": health.reason(),
        "tool_count": tool_count,
        "stderr_tail": utf8_tail(stderr_tail, STATUS_STDERR_TAIL_BYTES),
    })
}

fn terminate_detached_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Debug)]
enum IncomingFrame {
    Ignored,
    Response(Value),
    RemoteError(String),
}

fn parse_incoming_frame(
    frame: &[u8],
    expected_id: u64,
    seen_response_ids: &mut HashSet<u64>,
) -> Result<IncomingFrame, String> {
    let value: Value = serde_json::from_slice(frame)
        .map_err(|error| format!("plugin returned malformed JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "plugin returned a non-object JSON-RPC frame".to_string())?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err("plugin frame is missing jsonrpc \"2.0\"".to_string());
    }
    if let Some(method) = object.get("method") {
        let method = method
            .as_str()
            .ok_or_else(|| "plugin frame has a non-string method".to_string())?;
        let request_id = object.get("id").filter(|id| !id.is_null());
        let Some(request_id) = request_id else {
            return Ok(IncomingFrame::Ignored);
        };
        // Choice: fail closed instead of replying with -32601. The host does
        // not implement callbacks, and continuing would leave a child blocked
        // while this single-threaded session waits for its actual response.
        return Err(format!(
            "plugin sent unsupported server-to-client request {method:?} (id {request_id})"
        ));
    }
    let id = object
        .get("id")
        .ok_or_else(|| "plugin response is missing id".to_string())?
        .as_u64()
        .ok_or_else(|| "plugin response id must be an unsigned integer".to_string())?;
    if seen_response_ids.contains(&id) {
        return Err(format!("plugin sent duplicate response id {id}"));
    }
    if id != expected_id {
        return Err(format!(
            "plugin response id mismatch: expected {expected_id}, got {id}"
        ));
    }
    let has_result = object.contains_key("result");
    let has_error = object.contains_key("error");
    if has_result == has_error {
        return Err(format!(
            "plugin response {id} must contain exactly one of result or error"
        ));
    }
    seen_response_ids.insert(id);
    if let Some(error) = object.get("error") {
        if !error.is_object() {
            return Err(format!("plugin response {id} error must be an object"));
        }
        return Ok(IncomingFrame::RemoteError(format!(
            "plugin protocol error: {error}"
        )));
    }
    Ok(IncomingFrame::Response(
        object.get("result").cloned().unwrap_or(Value::Null),
    ))
}

fn response_wait_failure(error: mpsc::RecvTimeoutError, timeout: Duration) -> String {
    match error {
        mpsc::RecvTimeoutError::Timeout => {
            format!("plugin call timed out after {timeout:?}")
        }
        mpsc::RecvTimeoutError::Disconnected => {
            "plugin exited before completing response".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn manifest() -> RepoManifest {
        RepoManifest {
            schema: REPO_SCHEMA.to_string(),
            repo_id: "third-plugin".to_string(),
            display_name: "Third".to_string(),
            kind: "mcp-plugin".to_string(),
            tool_interface: "third/v1".to_string(),
            plugin: PluginManifest {
                protocol: "mcp-stdio".to_string(),
                command: "third-plugin".to_string(),
                args: vec!["mcp".to_string()],
                tool_prefix: String::new(),
                startup_timeout_ms: 15_000,
                call_timeout_ms: 900_000,
                max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
                allow_read_only: false,
            },
            capabilities: Vec::new(),
        }
    }

    fn resolved(tool_prefix: &str) -> ResolvedPlugin {
        ResolvedPlugin {
            manifest: manifest(),
            command: PathBuf::from("third-plugin"),
            cwd: None,
            args: vec![],
            env: BTreeMap::new(),
            tool_prefix: tool_prefix.to_string(),
            startup_timeout: Duration::from_secs(1),
            call_timeout: Duration::from_secs(1),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
        }
    }

    fn plugin_tool(name: &str, annotations: Option<Value>) -> PluginTool {
        PluginTool {
            name: name.to_string(),
            description: None,
            input_schema: json!({"type":"object"}),
            output_schema: None,
            annotations,
        }
    }

    fn spawn_idle_child() -> Child {
        #[cfg(windows)]
        {
            Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "Start-Sleep -Seconds 30",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn idle test child")
        }
        #[cfg(not(windows))]
        {
            Command::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn idle test child")
        }
    }

    #[test]
    fn manifest_defaults_to_repo_prefix_and_rejects_unknown_fields() {
        let manifest = manifest();
        manifest.validate().unwrap();
        assert!(serde_json::from_value::<RepoManifest>(json!({"schema": "x"})).is_err());
        let resolved = ResolvedPlugin {
            manifest,
            command: PathBuf::from("third-plugin"),
            cwd: None,
            args: vec![],
            env: BTreeMap::new(),
            tool_prefix: "third__".to_string(),
            startup_timeout: Duration::from_secs(1),
            call_timeout: Duration::from_secs(1),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
        };
        validate_inventory(
            &resolved,
            &[PluginTool {
                name: "capture".to_string(),
                description: None,
                input_schema: json!({"type":"object"}),
                output_schema: None,
                annotations: None,
            }],
        )
        .unwrap();
    }

    #[test]
    fn reset_of_shell_arguments_is_impossible_at_contract_boundary() {
        let mut manifest = manifest();
        manifest.plugin.args = vec!["a\nb".to_string()];
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn exposed_names_reject_collisions_with_builtin_tools() {
        let manifest = manifest();
        let resolved = ResolvedPlugin {
            manifest,
            command: PathBuf::from("third-plugin"),
            cwd: None,
            args: vec![],
            env: BTreeMap::new(),
            tool_prefix: String::new(),
            startup_timeout: Duration::from_secs(1),
            call_timeout: Duration::from_secs(1),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
        };
        let tools = vec![PluginTool {
            name: "trace32_get_status".to_string(),
            description: None,
            input_schema: json!({"type":"object"}),
            output_schema: None,
            annotations: None,
        }];
        assert!(
            validate_exposed_names(&["trace32_get_status".to_string()], &[(&resolved, &tools)],)
                .is_err()
        );
    }

    #[test]
    fn stderr_tail_keeps_only_the_latest_eight_kibibytes() {
        let mut tail = BoundedTail::default();
        tail.append(b"first diagnostic\n");
        tail.append(&vec![b'x'; STDERR_TAIL_BYTES + 64]);
        tail.append(b"\nlast line");

        let text = tail.text();
        assert_eq!(text.len(), STDERR_TAIL_BYTES);
        assert!(text.ends_with("\nlast line"));
        assert!(!text.contains("first diagnostic"));
    }

    #[test]
    fn health_transition_and_status_expose_diagnostics() {
        let plugin = resolved("third__");
        let mut health = PluginHealth::Ready;
        assert_eq!(health.state(), "ready");
        assert_eq!(health.reason(), None);

        let ready = status_value(&plugin, &health, 2, "starting\n");
        assert_eq!(ready["repo_id"], "third-plugin");
        assert_eq!(ready["state"], "ready");
        assert!(ready["reason"].is_null());
        assert_eq!(ready["tool_count"], 2);
        assert_eq!(ready["stderr_tail"], "starting\n");

        health = PluginHealth::Unavailable {
            reason: "plugin call timed out after 1s".to_string(),
        };
        let long_tail = "y".repeat(STATUS_STDERR_TAIL_BYTES + 200);
        let unavailable = status_value(&plugin, &health, 2, &long_tail);
        assert_eq!(unavailable["state"], "unavailable");
        assert_eq!(unavailable["reason"], "plugin call timed out after 1s");
        assert!(unavailable["stderr_tail"].as_str().unwrap().len() <= STATUS_STDERR_TAIL_BYTES);
    }

    #[test]
    fn annotations_are_optional_but_must_be_an_object() {
        let plugin = resolved("third__");
        let without_annotations: PluginTool = serde_json::from_value(json!({
            "name": "no-annotations",
            "inputSchema": {"type": "object"}
        }))
        .unwrap();
        assert!(without_annotations.annotations.is_none());
        validate_inventory(&plugin, &[plugin_tool("no-annotations", None)]).unwrap();
        validate_inventory(
            &plugin,
            &[plugin_tool(
                "with-annotations",
                Some(json!({"readOnlyHint": true})),
            )],
        )
        .unwrap();
        let error = validate_inventory(
            &plugin,
            &[plugin_tool("bad-annotations", Some(json!("readOnly")))],
        )
        .unwrap_err();
        assert!(error.contains("annotations must be an object"), "{error}");
    }

    #[test]
    fn incoming_notifications_are_ignored_and_server_requests_fail_closed() {
        let mut seen = HashSet::new();
        let notification = br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#;
        assert!(matches!(
            parse_incoming_frame(notification, 1, &mut seen),
            Ok(IncomingFrame::Ignored)
        ));
        assert!(seen.is_empty());

        let request = br#"{"jsonrpc":"2.0","id":99,"method":"roots/list","params":{}}"#;
        let error = parse_incoming_frame(request, 1, &mut seen).unwrap_err();
        assert!(error.contains("server-to-client request"), "{error}");
    }

    #[test]
    fn duplicate_and_wrong_response_ids_fail_closed() {
        let mut seen = HashSet::new();
        let response = br#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#;
        assert!(matches!(
            parse_incoming_frame(response, 7, &mut seen),
            Ok(IncomingFrame::Response(_))
        ));

        let duplicate = parse_incoming_frame(response, 8, &mut seen).unwrap_err();
        assert!(duplicate.contains("duplicate response id 7"), "{duplicate}");

        let wrong = br#"{"jsonrpc":"2.0","id":9,"result":{}}"#;
        let mismatch = parse_incoming_frame(wrong, 8, &mut seen).unwrap_err();
        assert!(mismatch.contains("id mismatch"), "{mismatch}");
    }

    #[test]
    fn malformed_non_object_and_unexpected_frames_fail_closed() {
        let mut seen = HashSet::new();
        let malformed = parse_incoming_frame(b"", 1, &mut seen).unwrap_err();
        assert!(malformed.contains("malformed JSON"), "{malformed}");

        let non_object = parse_incoming_frame(b"[]", 1, &mut seen).unwrap_err();
        assert!(non_object.contains("non-object"), "{non_object}");

        let missing_jsonrpc =
            parse_incoming_frame(br#"{"id":1,"result":{}}"#, 1, &mut seen).unwrap_err();
        assert!(missing_jsonrpc.contains("jsonrpc"), "{missing_jsonrpc}");

        let unexpected =
            parse_incoming_frame(br#"{"jsonrpc":"2.0","id":1}"#, 1, &mut seen).unwrap_err();
        assert!(unexpected.contains("exactly one"), "{unexpected}");
    }

    #[test]
    fn wait_failures_are_classified_for_the_host() {
        assert!(
            response_wait_failure(mpsc::RecvTimeoutError::Timeout, Duration::from_millis(250))
                .contains("timed out")
        );
        assert!(
            response_wait_failure(
                mpsc::RecvTimeoutError::Disconnected,
                Duration::from_millis(250)
            )
            .contains("exited")
        );
    }

    #[test]
    fn frame_reader_enforces_the_limit_and_reports_eof() {
        let (sender, receiver) = mpsc::channel();
        read_frames(Cursor::new(b"{}\n".to_vec()), 8, sender);
        assert_eq!(receiver.recv().unwrap().unwrap(), b"{}");
        assert!(
            receiver
                .recv()
                .unwrap()
                .unwrap_err()
                .contains("exited before completing response")
        );

        let (sender, receiver) = mpsc::channel();
        read_frames(Cursor::new(b"123456789".to_vec()), 8, sender);
        assert!(
            receiver
                .recv()
                .unwrap()
                .unwrap_err()
                .contains("exceeds 8 bytes")
        );
    }

    #[test]
    fn writer_queue_and_ack_timeouts_fail_closed() {
        let (writer, queue) = mpsc::sync_channel::<WriterRequest>(1);
        let (first_ack, first_ack_rx) = mpsc::channel();
        writer
            .send(WriterRequest {
                message: json!({"queued": true}),
                ack: first_ack,
            })
            .unwrap();
        let mut session =
            PluginSession::test_with_writer(resolved("third__"), spawn_idle_child(), writer);
        let started = Instant::now();
        let error = session
            .write_message(&json!({"blocked": "queue"}), Duration::from_millis(40))
            .unwrap_err();
        assert!(error.contains("queue timed out"), "{error}");
        assert!(!session.is_available());
        assert_eq!(session.status()["state"], "unavailable");
        assert!(
            session.status()["reason"]
                .as_str()
                .unwrap()
                .contains("queue timed out")
        );
        assert!(session.child.try_wait().unwrap().is_some());
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(queue);
        drop(first_ack_rx);

        let (writer, queue) = mpsc::sync_channel::<WriterRequest>(WRITER_QUEUE_CAPACITY);
        let mut session =
            PluginSession::test_with_writer(resolved("third__"), spawn_idle_child(), writer);
        let started = Instant::now();
        let error = session
            .write_message(
                &json!({"blocked": "acknowledgement"}),
                Duration::from_millis(40),
            )
            .unwrap_err();
        assert!(
            error.contains("waiting for writer acknowledgement"),
            "{error}"
        );
        assert!(!session.is_available());
        assert_eq!(session.status()["state"], "unavailable");
        assert!(session.child.try_wait().unwrap().is_some());
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(queue);
    }

    fn python_executable() -> Option<PathBuf> {
        let mut candidates = vec![("python", Vec::new())];
        #[cfg(windows)]
        candidates.insert(0, ("py", vec!["-3"]));
        for (command, args) in candidates {
            let output = match Command::new(command)
                .args(args)
                .args(["-c", "import sys; print(sys.executable)"])
                .output()
            {
                Ok(output) => output,
                Err(_) => continue,
            };
            if !output.status.success() {
                continue;
            }
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
        None
    }

    #[test]
    fn python_child_timeout_marks_unavailable_and_kills_the_child() {
        let Some(python) = python_executable() else {
            eprintln!("skipping process test: Python executable is unavailable");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("tiny_plugin.py");
        std::fs::write(
            &script,
            r#"
import json
import sys
import time

sys.stderr.write("tiny plugin starting\n")
sys.stderr.flush()

for line in sys.stdin:
    request = json.loads(line)
    if "method" not in request or "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "serverInfo": {"name": "tiny", "version": "1"},
        }
    elif method == "tools/list":
        result = {
            "tools": [{
                "name": "capture",
                "description": "test tool",
                "inputSchema": {"type": "object"},
            }]
        }
    elif method == "tools/call":
        sys.stderr.write("tool call started\n")
        sys.stderr.flush()
        time.sleep(10)
        result = {"content": []}
    else:
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": {"code": -32601, "message": "unknown method"},
        }), flush=True)
        continue
    print(
        json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}),
        flush=True,
    )
"#,
        )
        .unwrap();

        let mut plugin = resolved("tiny__");
        plugin.command = python;
        plugin.args = vec![script.to_string_lossy().into_owned()];
        plugin.startup_timeout = Duration::from_secs(5);
        plugin.call_timeout = Duration::from_millis(200);
        let mut session = PluginSession::spawn(plugin).unwrap();

        assert_eq!(session.status()["state"], "ready");
        assert_eq!(session.tools.len(), 1);
        assert_eq!(session.tools[0].name, "capture");
        let stderr_deadline = Instant::now() + Duration::from_secs(1);
        while !session.stderr_tail().contains("tiny plugin starting")
            && Instant::now() < stderr_deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            session.stderr_tail().contains("tiny plugin starting"),
            "stderr was not captured: {:?}",
            session.stderr_tail()
        );

        let error = session
            .request("tools/call", json!({"name": "capture", "arguments": {}}))
            .unwrap_err();
        assert!(
            error.contains("plugin third-plugin is unavailable"),
            "{error}"
        );
        assert!(error.contains("timed out"), "{error}");
        assert!(!error.contains("tool call started"), "{error}");
        assert_eq!(session.status()["state"], "unavailable");
        assert!(
            session.status()["reason"]
                .as_str()
                .unwrap()
                .contains("timed out")
        );
        assert!(session.child.try_wait().unwrap().is_some());

        let later = session
            .request("tools/call", json!({"name": "capture", "arguments": {}}))
            .unwrap_err();
        assert!(
            later.contains("plugin third-plugin is unavailable"),
            "{later}"
        );
        assert!(!later.contains("tool call started"), "{later}");
        assert!(
            session.status()["stderr_tail"]
                .as_str()
                .unwrap()
                .contains("tool call started")
        );
    }

    #[test]
    fn python_startup_failure_includes_the_bounded_stderr_tail() {
        let Some(python) = python_executable() else {
            eprintln!("skipping process test: Python executable is unavailable");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("failing_plugin.py");
        std::fs::write(
            &script,
            r#"
import sys

sys.stderr.write("x" * 9000)
sys.stderr.write("\nSTARTUP-FAILURE-TAIL\n")
sys.stderr.flush()
sys.exit(3)
"#,
        )
        .unwrap();

        let mut plugin = resolved("failing__");
        plugin.command = python;
        plugin.args = vec![script.to_string_lossy().into_owned()];
        plugin.startup_timeout = Duration::from_secs(5);
        let error = PluginSession::spawn(plugin).unwrap_err();

        assert!(
            error.contains("plugin third-plugin is unavailable"),
            "{error}"
        );
        assert!(error.contains("STARTUP-FAILURE-TAIL"), "{error}");
        assert!(error.contains("child stderr:"), "{error}");
        assert!(error.len() < STDERR_TAIL_BYTES + 1024, "{error}");
    }
}
