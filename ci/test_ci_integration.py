# SPDX-FileCopyrightText: 2026 Lauterbach GmbH
# SPDX-License-Identifier: Apache-2.0

"""CI contracts and mocked shell flows; never build or contact a debugger.

Run with the locked tests environment, which supplies PyYAML. Shell fixtures
replace /dev/tcp with a fake probe before execution and put fake cargo and a
fake simulator first on PATH. A changed socket boundary fails before execution.
"""

import os
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

try:
    import yaml
except ImportError:
    yaml = None

ROOT = Path(__file__).resolve().parents[1]


def bash_executable() -> str | None:
    if os.name == "nt":
        # System32/bash.exe is WSL, not the Git Bash used by these helpers.
        for directory in ("ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"):
            candidate = Path(os.environ.get(directory, "C:/Program Files")) / "Git/bin/bash.exe"
            if candidate.is_file():
                return str(candidate)
        git = shutil.which("git")
        if git:
            candidate = Path(git).resolve().parents[1] / "bin/bash.exe"
            if candidate.is_file():
                return str(candidate)
        return None
    return shutil.which("bash")


@unittest.skipIf(yaml is None, "Use the locked tests environment for PyYAML structural checks")
class ConfigurationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with (ROOT / ".github/workflows/ci.yml").open(encoding="utf-8") as stream:
            cls.github = yaml.safe_load(stream)
        with (ROOT / ".pre-commit-config.yaml").open(encoding="utf-8") as stream:
            cls.hooks = yaml.safe_load(stream)

    def test_github_uses_pinned_language_versions(self):
        with (ROOT / "rust-toolchain.toml").open("rb") as stream:
            rust_version = tomllib.load(stream)["toolchain"]["channel"]
        python_version = (ROOT / ".python-version").read_text().strip()
        job = self.github["jobs"]["native"]
        self.assertEqual(job["env"]["RUSTUP_TOOLCHAIN"], rust_version)
        commands = "\n".join(step.get("run", "") for step in job["steps"])
        self.assertIn(f"rustup toolchain install {rust_version} ", commands)
        setup_uv = next(
            step for step in job["steps"]
            if step.get("uses", "").startswith("astral-sh/setup-uv@")
        )
        self.assertEqual(setup_uv["with"]["python-version"], python_version)

    def test_github_and_hooks_keep_offline_defaults(self):
        environment = self.github["jobs"]["native"]["env"]
        for name in ("T32MCP_HARDWARE", "T32MCP_T32_PORT", "T32SYS", "T32_PORT"):
            self.assertEqual(environment[name], "")
        self.assertEqual(environment["UV_NO_ENV_FILE"], "1")
        hooks = {
            hook["id"]: hook
            for repository in self.hooks["repos"]
            for hook in repository["hooks"]
        }
        self.assertEqual(hooks["cargo-test"]["entry"], "ci/test_rust.sh")
        self.assertIn("--locked", hooks["test"]["entry"])
        self.assertIn("--no-env-file", hooks["test"]["entry"])


class MockedShellTests(unittest.TestCase):
    def setUp(self):
        self.bash = bash_executable()
        if not self.bash:
            self.skipTest("bash is unavailable")
        temporary = tempfile.TemporaryDirectory(prefix="t32mcp-ci-shell-")
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name).resolve()
        (self.directory / "ci").mkdir()
        (self.directory / "tests").mkdir()
        self.bin = self.directory / "bin"
        self.bin.mkdir()
        self.log = self.directory / "calls.log"
        self.state = self.directory / "simulator-ready"
        self.pid = self.directory / "simulator.pid"
        self.installation = self.directory / "t32"
        simulator = self.installation / "bin/pc_linux64/t32mriscv"
        simulator.parent.mkdir(parents=True)
        for name in ("start_sim.sh", "test_rust.sh"):
            source = (ROOT / "ci" / name).read_text()
            boundary = '(: > "/dev/tcp/127.0.0.1/$T32MCP_T32_PORT") 2> /dev/null'
            self.assertEqual(source.count(boundary), 1)
            source = source.replace(boundary, "ci_test_probe")
            # Mock only the timing and socket boundary; exercise the real flow.
            source = source.replace("attempt<150", "attempt<12")
            source = source.replace("sleep 0.2", "sleep 0.01")
            source = source.replace("sleep 0.1", "sleep 0.01")
            self.assertNotIn("/dev/tcp", source)
            self.write_script(self.directory / "ci" / name, source)
        (self.directory / "tests/sim.t32").touch()
        self.write_script(
            self.bin / "cargo",
            'printf "cargo:%s\\n" "$*" >> "$CI_TEST_LOG"\nexit "${CI_TEST_CARGO_EXIT:-0}"\n',
        )
        self.write_script(
            self.bin / "uname",
            'case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; *) exit 2 ;; esac\n',
        )
        self.write_script(
            self.bin / "ci_test_probe",
            'printf "probe:%s\\n" "$T32MCP_T32_PORT" >> "$CI_TEST_LOG"\n'
            '[[ "${CI_TEST_OCCUPIED:-}" == 1 || -f "$CI_TEST_STATE" ]]\n',
        )
        self.write_script(
            simulator,
            'printf "simulator:%s\\n" "$*" >> "$CI_TEST_LOG"\n'
            'cleanup() { rm -f "$CI_TEST_STATE"; printf "simulator-stopped\\n" >> "$CI_TEST_LOG"; }\n'
            'trap cleanup EXIT\ntrap "exit 0" TERM INT\n'
            '[[ "${CI_TEST_SIM_EXIT:-}" != 1 ]] || exit 17\n'
            'printf "%s" "$$" > "$CI_TEST_PID"\n'
            'if [[ "${CI_TEST_NO_READY:-}" != 1 ]]; then : > "$CI_TEST_STATE"; fi\n'
            'while :; do sleep 0.01; done\n',
        )
        # Observe all signals, while allowing them only to the fake process
        # created by these scripts. A live-debugger path must never signal.
        self.bash_env = self.directory / "bash-env"
        self.bash_env.write_text(
            'kill() { printf "kill:%s\\n" "$*" >> "$CI_TEST_LOG"; builtin kill "$@"; }\n'
            'uname() { case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; *) return 2 ;; esac; }\n',
            encoding="utf-8",
            newline="\n",
        )

    @staticmethod
    def write_script(path, source):
        path.write_text("#!/usr/bin/env bash\n" + source, encoding="utf-8", newline="\n")
        path.chmod(0o755)

    def run_script(self, script, **values):
        environment = {
            key: value
            for key, value in os.environ.items()
            if not key.upper().startswith(("T32", "CI_TEST_"))
            and key.upper() not in {"BASH_ENV", "ENV", "CDPATH"}
        }
        environment.update(
            PATH=str(self.bin) + os.pathsep + os.environ.get("PATH", ""),
            TMPDIR=self.directory.as_posix(),
            BASH_ENV=self.bash_env.as_posix(),
            CI_TEST_LOG=self.log.as_posix(),
            CI_TEST_STATE=self.state.as_posix(),
            CI_TEST_PID=self.pid.as_posix(),
        )
        environment.update(values)
        arguments = [self.bash, "--noprofile", "--norc", f"ci/{script}"]
        if script == "start_sim.sh":
            arguments.append("requested.pid")
        result = subprocess.run(
            arguments, cwd=self.directory, env=environment,
            text=True, capture_output=True, timeout=15, check=False,
        )
        calls = self.log.read_text().splitlines() if self.log.exists() else []
        return result, calls

    def assert_unit_tests_only(self, calls):
        self.assertEqual(calls, ["cargo:test --manifest-path t32mcp-rs/Cargo.toml --locked --lib --bins"])

    def test_default_and_partial_opt_ins_never_probe_or_spawn(self):
        for values in (
            {}, {"T32SYS": self.installation.as_posix()},
            {"T32MCP_T32_PORT": "23000"}, {"T32MCP_HARDWARE": "1"},
            {"T32SYS": self.installation.as_posix(), "T32MCP_HARDWARE": "1"},
            {"T32SYS": self.installation.as_posix(), "T32MCP_T32_PORT": "23000"},
            {"T32MCP_HARDWARE": "true", "T32MCP_T32_PORT": "23000"},
        ):
            with self.subTest(values=values):
                self.log.unlink(missing_ok=True)
                result, calls = self.run_script("test_rust.sh", **values)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_unit_tests_only(calls)

    def test_invalid_explicit_ports_fail_before_io_in_both_helpers(self):
        for script in ("test_rust.sh", "start_sim.sh"):
            for port in ("0", "65536", "-1", "word", "1 2", "123456", "1;exit", "00000"):
                with self.subTest(script=script, port=port):
                    self.log.unlink(missing_ok=True)
                    result, calls = self.run_script(
                        script, T32MCP_HARDWARE="1", T32MCP_T32_PORT=port,
                        T32SYS=self.installation.as_posix(),
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("integer from 1 to 65535", result.stderr)
                    self.assertEqual(calls, [])

    def test_start_sim_requires_both_opt_ins_before_io(self):
        for values in (
            {}, {"T32MCP_HARDWARE": "1"}, {"T32MCP_T32_PORT": "23000"},
            {"T32MCP_HARDWARE": "yes", "T32MCP_T32_PORT": "23000"},
        ):
            with self.subTest(values=values):
                result, calls = self.run_script(
                    "start_sim.sh", T32SYS=self.installation.as_posix(), **values,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [])

    def test_explicit_existing_debugger_runs_serially_without_start_or_cleanup(self):
        result, calls = self.run_script(
            "test_rust.sh", T32MCP_HARDWARE="1", T32MCP_T32_PORT="23000",
            T32SYS=self.installation.as_posix(), CI_TEST_OCCUPIED="1",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls, [
            "probe:23000",
            "cargo:test --manifest-path t32mcp-rs/Cargo.toml --locked -- --test-threads=1",
        ])
        self.assertFalse(self.pid.exists())

    def test_authorized_missing_debugger_without_installation_runs_units(self):
        result, calls = self.run_script(
            "test_rust.sh", T32MCP_HARDWARE="1", T32MCP_T32_PORT="23000",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[0], "probe:23000")
        self.assert_unit_tests_only(calls[1:])

    def test_start_sim_refuses_an_occupied_port_without_spawning_or_signalling(self):
        result, calls = self.run_script(
            "start_sim.sh", T32MCP_HARDWARE="1", T32MCP_T32_PORT="23000",
            T32SYS=self.installation.as_posix(), CI_TEST_OCCUPIED="1",
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("occupied", result.stderr)
        self.assertEqual(calls, ["probe:23000"])
        self.assertFalse((self.directory / "requested.pid").exists())

    def test_owns_and_cleans_up_only_its_simulator_on_success_and_cargo_failure(self):
        for status in ("0", "19"):
            with self.subTest(cargo_exit=status):
                self.log.unlink(missing_ok=True)
                result, calls = self.run_script(
                    "test_rust.sh", T32MCP_HARDWARE="1", T32MCP_T32_PORT="02300",
                    T32SYS=self.installation.as_posix(), CI_TEST_CARGO_EXIT=status,
                )
                self.assertEqual(result.returncode, int(status), result.stderr)
                self.assertTrue(any(call.startswith("simulator:") for call in calls), calls)
                self.assertTrue(any(call.startswith("cargo:") for call in calls), calls)
                self.assertIn("simulator-stopped", calls)
                pid = self.pid.read_text()
                signals = [call for call in calls if call.startswith("kill:")]
                self.assertTrue(signals)
                self.assertTrue(
                    all(call.partition(":")[2].rsplit(" ", 1)[-1] == pid for call in signals),
                    signals,
                )
                self.assertIn("probe:2300", calls)
                self.assertFalse(self.state.exists())

    def test_failed_start_and_timeout_clean_up_without_publishing_a_pid(self):
        for values in ({"CI_TEST_SIM_EXIT": "1"}, {"CI_TEST_NO_READY": "1"}):
            with self.subTest(values=values):
                self.log.unlink(missing_ok=True)
                result, calls = self.run_script(
                    "start_sim.sh", T32MCP_HARDWARE="1", T32MCP_T32_PORT="23000",
                    T32SYS=self.installation.as_posix(), **values,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue(any(call.startswith("simulator:") for call in calls), calls)
                self.assertIn("simulator-stopped", calls)
                self.assertFalse((self.directory / "requested.pid").exists())
                self.assertFalse(any(call.startswith("cargo:") for call in calls))
                self.assertFalse(self.state.exists())


if __name__ == "__main__":
    unittest.main()
