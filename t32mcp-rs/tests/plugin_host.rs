// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const STARTUP_FAILURE_MARKER: &str = "FAKE_PLUGIN_STARTUP_FAILURE";
const STDERR_LIMIT: usize = 64 * 1024;

fn find_python() -> Option<PathBuf> {
    let mut candidates = vec![("python", Vec::new())];
    #[cfg(windows)]
    candidates.insert(0, ("py", vec!["-3"]));
    candidates.push(("uv", vec!["run", "--no-project", "--offline", "python"]));

    for (command, args) in candidates {
        let output = match Command::new(command)
            .args(args)
            .args(["-c", "import sys; print(sys.executable)"])
            .env("UV_OFFLINE", "1")
            .output()
        {
            Ok(output) => output,
            Err(_) => continue,
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let path = PathBuf::from(text.trim());
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn python_or_skip() -> Option<PathBuf> {
    let python = find_python();
    if python.is_none() {
        eprintln!(
            "skipping plugin-host test: no usable Python found via python, py -3, or offline uv"
        );
    }
    python
}

fn unused_local_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind an unused loopback port");
    listener.local_addr().unwrap().port()
}

struct PluginHost {
    child: Child,
    stdin: Option<ChildStdin>,
    responses: Receiver<Result<String, String>>,
    stderr: Arc<Mutex<String>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    next_id: u64,
    _tempdir: tempfile::TempDir,
}

impl PluginHost {
    fn start(python: &Path, mode: &str, startup_timeout_ms: u64, call_timeout_ms: u64) -> Self {
        Self::start_with_overrides(python, mode, startup_timeout_ms, call_timeout_ms, true)
    }

    fn start_without_cli_overrides(
        python: &Path,
        mode: &str,
        startup_timeout_ms: u64,
        call_timeout_ms: u64,
    ) -> Self {
        Self::start_with_overrides(python, mode, startup_timeout_ms, call_timeout_ms, false)
    }

    fn start_with_overrides(
        python: &Path,
        mode: &str,
        startup_timeout_ms: u64,
        call_timeout_ms: u64,
        cli_overrides: bool,
    ) -> Self {
        let tempdir = tempfile::tempdir().expect("create plugin-host tempdir");
        let manifest_path = tempdir.path().join("t32mcp.repo.json");
        let config_path = tempdir.path().join("t32mcp.config.json");
        let plugin_script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fake_mcp_plugin.py");
        assert!(
            plugin_script.is_file(),
            "fixture not found: {}",
            plugin_script.display()
        );

        let python_text = python.to_string_lossy().into_owned();
        let script_text = plugin_script.to_string_lossy().into_owned();
        let manifest = json!({
            "schema": "t32mcp.repo/v1",
            "repo_id": "fake",
            "display_name": "Fake MCP plugin",
            "kind": "mcp-plugin",
            "tool_interface": "fake/tools/v1",
            "plugin": {
                "protocol": "mcp-stdio",
                "command": python_text,
                "args": [script_text, mode],
                "tool_prefix": "fake__",
                "startup_timeout_ms": startup_timeout_ms,
                "call_timeout_ms": call_timeout_ms,
                "max_frame_bytes": 1024 * 1024,
                "allow_read_only": false
            },
            "capabilities": []
        });
        std::fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .expect("write plugin manifest");

        let config = json!({
            "schema": "t32mcp.host/v1",
            "host": {
                "execution_policy": "unrestricted",
                "request_timeout_seconds": 5,
                "read_only": false
            },
            "repositories": [{
                "manifest": manifest_path.to_string_lossy(),
                "enabled": true,
                "command": python.to_string_lossy(),
                "cwd": tempdir.path().to_string_lossy(),
                "args": [plugin_script.to_string_lossy(), mode],
                "env": {},
                "tool_prefix": "fake__",
                "startup_timeout_ms": startup_timeout_ms,
                "call_timeout_ms": call_timeout_ms,
                "max_frame_bytes": 1024 * 1024
            }]
        });
        std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap())
            .expect("write host config");

        let port = unused_local_port().to_string();
        let mut command = Command::new(env!("CARGO_BIN_EXE_t32mcp"));
        command
            .args(["--config", config_path.to_str().unwrap(), "--port", &port])
            .current_dir(tempdir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if cli_overrides {
            command.args([
                "--execution-policy",
                "unrestricted",
                "--request-timeout",
                "2",
            ]);
        }
        let mut child = command.spawn().expect("spawn t32mcp host");

        let stdin = child.stdin.take().expect("host stdin");
        let stdout = child.stdout.take().expect("host stdout");
        let stderr_pipe = child.stderr.take().expect("host stderr");

        let (response_tx, responses) = mpsc::channel();
        let stdout_thread = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let message = line.map_err(|error| error.to_string());
                let failed = message.is_err();
                if response_tx.send(message).is_err() || failed {
                    return;
                }
            }
        });

        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_target = Arc::clone(&stderr);
        let stderr_thread = thread::spawn(move || {
            let reader = BufReader::new(stderr_pipe);
            for line in reader.lines() {
                let Ok(line) = line else {
                    return;
                };
                let mut text = stderr_target
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if text.len() >= STDERR_LIMIT {
                    continue;
                }
                let remaining = STDERR_LIMIT - text.len();
                let prefix = line
                    .char_indices()
                    .take_while(|(index, ch)| index + ch.len_utf8() <= remaining.saturating_sub(1))
                    .map(|(_, ch)| ch)
                    .collect::<String>();
                text.push_str(&prefix);
                text.push('\n');
            }
        });

        Self {
            child,
            stdin: Some(stdin),
            responses,
            stderr,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            next_id: 1,
            _tempdir: tempdir,
        }
    }

    fn initialize(&mut self) {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "plugin-host-test", "version": "1"}
            }),
            Duration::from_secs(15),
        );
        assert_eq!(
            response["result"]["protocolVersion"], "2025-11-25",
            "initialize response: {response}"
        );
    }

    fn list_tools(&mut self) -> Value {
        self.request("tools/list", json!({}), Duration::from_secs(10))
    }

    fn call_tool(&mut self, name: &str, arguments: Value, timeout: Duration) -> Value {
        self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
        )
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        {
            let stdin = self.stdin.as_mut().expect("host stdin is open");
            writeln!(stdin, "{message}").expect("write host request");
            stdin.flush().expect("flush host request");
        }

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!(
                    "host did not answer {method} id={id} within {timeout:?}\nstderr:\n{}",
                    self.stderr_text()
                );
            }
            let received = self.responses.recv_timeout(remaining);
            match received {
                Ok(Ok(line)) => {
                    let value: Value = serde_json::from_str(&line).unwrap_or_else(|error| {
                        panic!("host emitted non-JSON stdout line {line:?}: {error}")
                    });
                    if value.get("id") == Some(&json!(id)) {
                        return value;
                    }
                }
                Ok(Err(error)) => {
                    panic!(
                        "failed reading host stdout: {error}\nstderr:\n{}",
                        self.stderr_text()
                    );
                }
                Err(RecvTimeoutError::Timeout) => {
                    panic!(
                        "host did not answer {method} id={id} within {timeout:?}\nstderr:\n{}",
                        self.stderr_text()
                    );
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!(
                        "host stdout closed before answering {method} id={id}\nstderr:\n{}",
                        self.stderr_text()
                    );
                }
            }
        }
    }

    fn stderr_text(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn assert_running(&mut self) {
        assert!(
            self.child.try_wait().expect("poll host").is_none(),
            "host exited unexpectedly\nstderr:\n{}",
            self.stderr_text()
        );
    }

    fn wait_for_exit(&mut self, timeout: Duration) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait().expect("poll host") {
                Some(status) => {
                    self.finish_readers();
                    return status;
                }
                None if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(25));
                }
                None => {
                    panic!(
                        "host did not exit within {timeout:?}\nstderr:\n{}",
                        self.stderr_text()
                    );
                }
            }
        }
    }

    fn shutdown(&mut self) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(25));
                }
                Ok(None) | Err(_) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        self.finish_readers();
    }

    fn finish_readers(&mut self) {
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn tool_names(response: &Value) -> Vec<String> {
    response["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list response has no tools: {response}"))
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(ToOwned::to_owned))
        .collect()
}

fn tool_text(response: &Value) -> String {
    response["result"]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("tool response has no content: {response}"))
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_tool_error(response: &Value, needle: &str) {
    assert_eq!(
        response["result"]["isError"].as_bool(),
        Some(true),
        "expected a tool error: {response}"
    );
    let text = tool_text(response);
    assert!(
        text.contains(needle),
        "tool error did not contain {needle:?}: {text}"
    );
}

#[test]
fn normal_plugin_is_listed_and_echoes_without_trace32() {
    let Some(python) = python_or_skip() else {
        return;
    };
    let mut host = PluginHost::start(&python, "normal", 10_000, 2_000);
    host.initialize();

    let listed = host.list_tools();
    let names = tool_names(&listed);
    assert!(
        names.iter().any(|name| name == "trace32_get_status"),
        "built-in tools missing: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "fake__echo"),
        "plugin tool missing: {names:?}"
    );
    let echo = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == "fake__echo")
        .expect("fake echo tool");
    assert_eq!(echo["annotations"]["readOnlyHint"], true);
    assert_eq!(echo["annotations"]["idempotentHint"], true);

    let started = Instant::now();
    let response = host.call_tool(
        "fake__echo",
        json!({"text": "hello-plugin"}),
        Duration::from_secs(5),
    );
    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    assert!(
        tool_text(&response).contains("hello-plugin"),
        "echo text missing: {response}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "plugin call unexpectedly waited for TRACE32: {:?}",
        started.elapsed()
    );
    host.assert_running();
    host.shutdown();
}

#[test]
fn startup_failure_reports_repo_and_child_stderr() {
    let Some(python) = python_or_skip() else {
        return;
    };
    let mut host = PluginHost::start(&python, "startup_fail", 5_000, 500);
    let status = host.wait_for_exit(Duration::from_secs(10));
    let stderr = host.stderr_text();

    assert!(
        !status.success(),
        "host served requests after plugin startup failure\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("plugin fake"),
        "repo identity missing from startup error:\n{stderr}"
    );
    assert!(
        stderr.contains(STARTUP_FAILURE_MARKER),
        "child stderr marker missing from startup error:\n{stderr}"
    );
    assert!(
        !stderr.contains("Local MCP server started"),
        "host started serving despite startup failure:\n{stderr}"
    );
    host.shutdown();
}

#[test]
fn timeout_marks_plugin_unavailable_and_keeps_builtins_alive() {
    let Some(python) = python_or_skip() else {
        return;
    };
    let mut host = PluginHost::start(&python, "timeout", 10_000, 400);
    host.initialize();
    assert!(
        tool_names(&host.list_tools())
            .iter()
            .any(|name| name == "fake__echo")
    );

    let first = host.call_tool(
        "fake__echo",
        json!({"text": "will-timeout"}),
        Duration::from_secs(5),
    );
    assert_tool_error(&first, "timed out");
    assert_tool_error(&first, "unavailable");

    let started = Instant::now();
    let second = host.call_tool(
        "fake__echo",
        json!({"text": "after-timeout"}),
        Duration::from_secs(2),
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "unavailable plugin call did not fail promptly: {:?}",
        started.elapsed()
    );
    assert_tool_error(&second, "unavailable");
    assert_tool_error(&second, "timed out");

    let names = tool_names(&host.list_tools());
    assert!(
        names.iter().any(|name| name == "trace32_get_status"),
        "built-in tools disappeared after plugin timeout: {names:?}"
    );
    host.assert_running();
    host.shutdown();
}

#[test]
fn no_stdin_large_call_times_out_and_keeps_builtins_alive() {
    let Some(python) = python_or_skip() else {
        return;
    };
    let mut host = PluginHost::start(&python, "no_stdin", 10_000, 800);
    host.initialize();
    assert!(
        tool_names(&host.list_tools())
            .iter()
            .any(|name| name == "fake__echo")
    );

    let started = Instant::now();
    let response = host.call_tool(
        "fake__echo",
        json!({"text": "x".repeat(512 * 1024)}),
        Duration::from_secs(6),
    );
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "large write did not respect the plugin deadline: {:?}",
        started.elapsed()
    );
    assert_tool_error(&response, "unavailable");
    assert_tool_error(&response, "stdin write timed out");

    let names = tool_names(&host.list_tools());
    assert!(
        names.iter().any(|name| name == "trace32_get_status"),
        "built-in tools disappeared after blocked plugin write: {names:?}"
    );
    host.assert_running();
    host.shutdown();
}

#[test]
fn malformed_and_exit_failures_return_clean_tool_errors() {
    let Some(python) = python_or_skip() else {
        return;
    };
    for (mode, expected) in [("malformed", "malformed JSON"), ("exit", "exited")] {
        let mut host = PluginHost::start(&python, mode, 10_000, 800);
        host.initialize();
        let response = host.call_tool("fake__echo", json!({"text": mode}), Duration::from_secs(5));
        assert_tool_error(&response, "unavailable");
        assert_tool_error(&response, expected);
        let names = tool_names(&host.list_tools());
        assert!(
            names.iter().any(|name| name == "trace32_get_status"),
            "built-in tools disappeared after {mode}: {names:?}"
        );
        host.assert_running();
        host.shutdown();
    }
}

#[test]
fn duplicate_response_fails_the_next_call_instead_of_hanging() {
    let Some(python) = python_or_skip() else {
        return;
    };
    let mut host = PluginHost::start(&python, "duplicate", 10_000, 800);
    host.initialize();

    let first = host.call_tool(
        "fake__echo",
        json!({"text": "first"}),
        Duration::from_secs(5),
    );
    assert_eq!(first["result"]["isError"].as_bool(), Some(false));
    assert!(tool_text(&first).contains("first"));

    let started = Instant::now();
    let second = host.call_tool(
        "fake__echo",
        json!({"text": "second"}),
        Duration::from_secs(2),
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "duplicate response did not fail promptly: {:?}",
        started.elapsed()
    );
    assert_tool_error(&second, "unavailable");
    assert_tool_error(&second, "duplicate response id");
    let names = tool_names(&host.list_tools());
    assert!(
        names.iter().any(|name| name == "trace32_get_status"),
        "built-in tools disappeared after duplicate response: {names:?}"
    );
    host.assert_running();
    host.shutdown();
}

#[test]
fn host_config_supplies_policy_and_timeout_when_cli_omits_them() {
    let Some(python) = python_or_skip() else {
        return;
    };
    let mut host = PluginHost::start_without_cli_overrides(&python, "normal", 10_000, 2_000);
    host.initialize();

    let names = tool_names(&host.list_tools());
    assert!(
        names.iter().any(|name| name == "trace32_get_status"),
        "host did not apply composition execution_policy: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "fake__echo"),
        "plugin tool missing after config-only startup: {names:?}"
    );
    let response = host.call_tool(
        "fake__echo",
        json!({"text": "config-only"}),
        Duration::from_secs(5),
    );
    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    assert!(tool_text(&response).contains("config-only"));
    host.shutdown();
}
