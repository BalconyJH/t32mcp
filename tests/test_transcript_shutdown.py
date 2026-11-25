# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

"""Normal EOF shutdown must close the transcript without duplicating events."""

import json
import os
import signal
import subprocess
import time


def test_stdio_eof_writes_one_server_stop(server_executable, offline_port, tmp_path):
    transcript = tmp_path / "events.jsonl"
    request = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "shutdown-test", "version": "1"},
        },
    }
    process = subprocess.run(
        [
            server_executable,
            "--execution-policy",
            "unrestricted",
            "--port",
            str(offline_port),
            "--transcript",
            str(transcript),
        ],
        input=json.dumps(request) + "\n",
        text=True,
        capture_output=True,
        timeout=15,
        check=False,
    )
    assert process.returncode == 0, process.stderr
    events = [
        json.loads(line)
        for line in transcript.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    stops = [event for event in events if event.get("event") == "server_stop"]
    assert len(stops) == 1
    assert stops[0]["transport"] == "stdio"
    assert stops[0]["reason"] == "normal_exit"
    assert stops[0]["cause"] == "stdin_closed"
    assert any(event.get("event") == "server_start" for event in events)


def test_console_interrupt_writes_server_stop(server_executable, offline_port, tmp_path):
    transcript = tmp_path / "interrupt.jsonl"
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
    process = subprocess.Popen(
        [
            server_executable,
            "--execution-policy",
            "unrestricted",
            "--port",
            str(offline_port),
            "--transcript",
            str(transcript),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=flags,
    )
    try:
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if transcript.is_file():
                text = transcript.read_text(encoding="utf-8")
                if '"event":"server_start"' in text:
                    break
            time.sleep(0.05)
        else:
            raise AssertionError("server did not write server_start")

        if os.name == "nt":
            os.kill(process.pid, signal.CTRL_BREAK_EVENT)
            expected_reason = "ctrl_break"
        else:
            os.kill(process.pid, signal.SIGINT)
            expected_reason = "sigint"
        assert process.wait(timeout=10) == 130
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)

    events = [
        json.loads(line)
        for line in transcript.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    stops = [event for event in events if event.get("event") == "server_stop"]
    assert len(stops) == 1
    assert stops[0]["reason"] == expected_reason
