Set-PSReadLineOption: C:\Users\Tacrolimus\Documents\PowerShell\Microsoft.PowerShell_profile.ps1:10
Line |
  10 |  Set-PSReadLineOption -PredictionSource History
     |  ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
     | The predictive suggestion feature cannot be enabled because the console output doesn't support virtual terminal
     | processing or it's redirected.
Set-PSReadLineOption: C:\Users\Tacrolimus\Documents\PowerShell\Microsoft.PowerShell_profile.ps1:11
Line |
  11 |  Set-PSReadLineOption -PredictionViewStyle ListView
     |  ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
     | The handle is invalid.
# t32mcp 通用诊断与插件化重构计划

## 目标

把真实 TRACE32 使用过程中遇到的故障转化为 `t32mcp` 的通用能力、结构化错误、工具注解、服务端 transcript 和回归测试。

本计划服务于三个目标：

1. 用户能够判断失败发生在供电、探针、PowerView、Remote API、PRACTICE 还是目标命令层。
2. 目标连接和 reset 都经过显式、可审查的工具操作，系统不自动猜测或执行 reset。
3. `t32mcp` 能通过稳定的 MCP child-plugin 边界加载 `t32perf` 和第三个独立插件。

不把 CVM0144 私有脚本、某个板卡初始化流程或某个客户的 PowerView 配置变成核心接口。

## 目标架构

```mermaid
flowchart LR
    C["MCP Client"] --> H["t32mcp Host"]

    H --> P["Protocol Front Door\nstdio / HTTP"]
    H --> R["Tool Registry\nannotations / version / routing"]
    H --> D["Diagnostics\nlast error / doctor / transcript"]
    H --> I["Instance Registry\nport / identity / restart detection"]

    R --> B["Built-in TRACE32 Tools"]
    B --> W["Serialized TRACE32 Worker"]
    W --> T["TRACE32 Remote API"]

    R --> X["MCP Child Plugins"]
    X --> F["t32perf"]
    X --> Q["Third Plugin"]
```

核心原则：

- TRACE32 原生调用继续通过同一个 worker 串行化。
- `t32perf` 和第三插件继续独立构建、独立版本和独立发布。
- 插件边界使用标准 MCP stdio，不使用 Rust ABI、动态库私有接口或内部模块引用。
- 主机在启动时完成插件初始化、工具 inventory 和名称冲突校验。
- plugin 的领域状态、artifact 和信任模型由 plugin 自己拥有。
- host 只负责 MCP 入口、配置、路由、边界、超时和生命周期。

## 配置模型

每个 repo 提供一个提交到版本库的产品 manifest：

```text
t32mcp/t32mcp.repo.json
t32perf/t32mcp.repo.json
third-plugin/t32mcp.repo.json
```

部署环境另提供一个 host composition 文件：

```text
t32mcp.config.json
```

repo manifest 描述稳定信息，不写绝对路径、token、私有 key 或部署机器上的 artifact 路径。
host config 描述当前机器如何启动和组合这些 repo。

### Repo manifest

建议 schema：`t32mcp.repo/v1`。

```json
{
  "schema": "t32mcp.repo/v1",
  "repo_id": "t32perf",
  "display_name": "TRACE32 Performance Observability",
  "kind": "mcp-plugin",
  "tool_interface": "t32perf/perf-surface/v1",
  "plugin": {
    "protocol": "mcp-stdio",
    "command": "t32perf",
    "args": ["mcp"],
    "tool_prefix": "",
    "startup_timeout_ms": 15000,
    "call_timeout_ms": 900000,
    "max_frame_bytes": 1048576
  },
  "capabilities": [
    "performance.capture",
    "performance.analysis",
    "performance.artifacts"
  ]
}
```

`tool_prefix` 默认使用 `<repo_id>__`，只有经过明确配置的稳定 facade 才允许空 prefix。
这样第三插件默认暴露为：

```text
third__capture
third__analyze
third__get_status
```

### Host composition

```json
{
  "schema": "t32mcp.host/v1",
  "host": {
    "execution_policy": "scripts",
    "request_timeout_seconds": 60,
    "read_only": false
  },
  "repositories": [
    {
      "manifest": "E:/t32perf/t32mcp.repo.json",
      "enabled": true,
      "command": "E:/t32perf/target/release/t32perf.exe",
      "cwd": "E:/t32perf",
      "args": [
        "--artifact-root",
        "E:/t32perf/.t32perf",
        "mcp"
      ],
      "tool_prefix": ""
    },
    {
      "manifest": "E:/third-plugin/t32mcp.repo.json",
      "enabled": true,
      "command": "E:/third-plugin/target/release/third-plugin.exe",
      "cwd": "E:/third-plugin",
      "tool_prefix": "third__"
    }
  ]
}
```

加载规则：

1. 读取并严格校验 host config。
2. 读取每个 repo manifest，校验 schema、repo ID、工具接口和能力声明。
3. 采用 host config 的路径、args、cwd、env、prefix 和 timeout 覆盖值。
4. 使用直接 argv 启动 child，禁止通过 shell 拼接命令。
5. 对 child 执行 `initialize`、`notifications/initialized` 和 `tools/list`。
6. 校验工具名称、input schema、output schema、帧大小和名称冲突。
7. 任一显式启用的 plugin 无法完成握手时，host 启动失败并显示 manifest、command 和原因。
8. `--read-only` 下默认不加载外部 plugin；只有 manifest 明确允许时才可加载。

## 阶段一：冻结诊断和工具契约

### 工作项

- 定义 `t32mcp/diagnostics/v1` 结构化错误模型。
- 定义 `t32mcp/instance/v1` 实例身份模型。
- 定义 `t32mcp/transcript/v1` 日志事件模型。
- 定义 `t32mcp.repo/v1` 和 `t32mcp.host/v1` 配置 schema。
- 定义 `trace32_connect_target` 的成功、失败和确认请求结果。
- 统一 MCP tool annotations 的构造方式。
- 增加 `tool_interface` 和 `script_interface` 版本字段。

### 主要数据结构

```text
Trace32LastError
  api_error_code
  message
  cmdline
  position
  collected_at
  collection_error

Trace32InstanceIdentity
  instance_id
  port
  pid?
  started_at?
  process_name?
  command_line?
  software_version?
  build?

Trace32TargetSnapshot
  state
  cpu
  usecore
  core_count
  selected_core
  pc?
  practice_stack_depth

DiagnosticHint
  code
  severity
  message
  suggested_action?
  requires_confirmation
```

### 完成标准

- 结构化错误能够保留原始 Remote API 错误码。
- 二次读取错误上下文失败时不会覆盖主错误。
- 配置 schema 可以拒绝未知字段、错误版本和不安全的路径/参数。
- 结果结构可同时被 Rust 工具、Python 测试和 MCP 客户端消费。

## 阶段二：增强 Remote API 错误上下文

### 工作项

对应文件：

```text
t32mcp-rs/src/t32api.rs
t32mcp-rs/src/t32.rs
t32mcp-rs/src/diagnostics.rs
```

- 增加统一的 `read_last_error` best-effort helper。
- `T32_Cmd`、`T32_ExecuteFunction`、连接和 attach 失败都调用该 helper。
- 在错误文本中追加 `ERROR.MESSAGE()`、`ERROR.CMDLINE()` 和可用的 `ERROR.POSITION()`。
- 增加 `trace32_last_error` 原生工具。
- `doctor` 增加 `last_error` 阶段。
- 保留错误采集失败原因，例如 Remote API 已断开时的 `collection_error`。

### 预期错误

```text
T32_Cmd failed (Remote API error 1)
TRACE32 ERROR.MESSAGE(): target is not ready
TRACE32 ERROR.CMDLINE(): SYStem.Up
TRACE32 ERROR.POSITION(): 1
```

错误信息不应把以下原因混成一个无法行动的字符串：

- 目标未上电。
- SWD/JTAG 未连接。
- probe 被其他 PowerView 或 IDE 占用。
- PowerView 正忙。
- PRACTICE 命令不合法。
- Remote API 连接已失效。

## 阶段三：增加受控的目标连接工具

### 工具

```text
trace32_connect_target
```

输入：

```json
{
  "port": 20000,
  "cpu": "CortexM4F",
  "debug_port_type": "SWD",
  "jtag_clock": "10MHz",
  "mode": "attach",
  "acknowledge_side_effects": true
}
```

行为：

- 通过 worker 执行固定、可审计的连接序列。
- `attach` 默认不 reset。
- `reset` 必须显式指定 `mode=reset`。
- attach 和 reset 都要求 `acknowledge_side_effects=true`，因为连接过程可能 halt 目标。
- `--read-only` 下拒绝该工具。
- MCP annotation 使用 `destructiveHint=true`。
- 返回 state、CPU、USECORE、selected core、PC、last error、实例身份和耗时。

### Reset 确认流程

attach 失败且检测到 reset 可能是可用恢复动作时，返回：

```json
{
  "status": "confirmation_required",
  "code": "ATTACH_FAILED_RESET_AVAILABLE",
  "question": "Attach failed. Execute the reset sequence now?",
  "proposed_action": {
    "mode": "reset",
    "requires_acknowledge_side_effects": true
  },
  "last_error": {}
}
```

系统不自动 reset，也不把“请手工 reset”作为唯一恢复说明。客户端确认后，使用显式的第二次工具调用执行 reset。

## 阶段四：修复运行控制脚本

当前仓库需要先确认脚本位置。现有目录中的对应文件是：

```text
skills/lauterbach-trace32-debug-basic/scripts/set_running.cmm
```

工作项：

- 修正 `Register(PP)` 为 `Register(PC)`。
- 清理 `&wait` 和 `&wait_seconds` 的变量语义。
- 将长时间 `Screen.WAIT` 改成 1 秒分片轮询。
- 总等待时间限制为 30 秒。
- 每个周期检查 `STATE.RUN()`。
- 超时返回 `STATE.TARGET()`、PC、耗时和 last error。
- 保证脚本结束时不会留下未预期的 PRACTICE 栈帧。
- 继续遵守 strict script interface 和参数边界。

预期状态：

```text
running
stopped
timeout
error
```

## 阶段五：扩展状态与实例身份

### 状态字段

`trace32_get_status` 和 `get_debugger_status` 增加：

```text
usecore
core_count
selected_core
practice_stack_depth
instance_id
port
software_version
build
target_state
diagnostic_hints[]
```

当 `practice_stack_depth > 0` 时返回：

```text
A PRACTICE script is still on the stack; collect or abort it before starting a new run.
```

`CORE=1` 不再被单独解释为物理调试核。结果必须同时说明逻辑 USECORE、当前选中核和可见核数量。

### PowerView 重启检测

第一阶段至少保证：

- port
- instance_id
- software_version
- build

Windows/Linux 平台扩展可增加：

- pid
- started_at
- process_name
- command_line

如果同一端口对应的实例身份发生变化，返回：

```text
PowerView instance restarted; symbols/config may be stale; re-run init/symbol load.
```

重启后必须重新采集目标状态，不能继续使用旧的符号、CPU、core 和初始化假设。

## 阶段六：服务端日志和 transcript

新增 CLI 参数：

```text
--log-file <path>
--transcript <path>
```

`--log-file` 记录服务端运行和协议事件。
`--transcript` 记录 MCP 工具调用的开始、完成、错误、超时和 unknown completion。

每条事件包含：

- UTC 时间戳。
- request ID。
- tool 名称。
- 端口和 instance ID。
- t32mcp 版本和 tool interface。
- PowerView software version/build。
- target state、CPU、USECORE。
- PRACTICE stack depth。
- 调用耗时。
- 错误码和 last error 摘要。
- 返回结果摘要。

边界：

- token 和敏感参数脱敏。
- 命令和脚本只记录摘要、长度和 SHA-256，避免无限增长。
- 每个事件有固定最大大小。
- stdout 只能输出 MCP frame，日志不能污染 stdout。
- 日志打开失败时服务端启动失败并说明路径。

## 阶段七：版本和工具面固定

`doctor`、`trace32_get_status` 和 `initialize` 都应能识别：

```text
t32mcp_version
tool_interface
script_interface
mcp_protocol_versions
```

文档增加 0.2.x 到 0.3.x 的迁移表：

| 旧工具 | 当前工具 | 说明 |
|---|---|---|
| `execute_practice_skill` | `trace32_run_script` | 工具参数和 strict skill 入口变化 |
| `collect_practice_skill_response` | 无公共等价物 | 不再暴露旧的 collect 面 |
| `abort_practice_skill` | 无公共等价物 | abort 属于内部/受控流程 |
| execute/collect/abort 流程 | run script 和专用工具 | 使用当前工具 inventory |

安装文档要求固定 release tag 或 commit，不直接安装 `main`。
客户端启动时应校验 server version 和 tool interface，不匹配时明确失败。

## 阶段八：补齐 MCP tool annotations

统一工具注解：

| 工具 | readOnlyHint | idempotentHint | destructiveHint |
|---|---:|---:|---:|
| `trace32_get_status` | true | true | false |
| `trace32_last_error` | true | true | false |
| `trace32_run_command` | false | false | true |
| `trace32_run_script` | false | false | true |
| `trace32_manage_instances` | false | false | true |
| `trace32_connect_target` | false | false | true |
| `read_registers` | true | true | false |
| `lookup_symbols` | true | true | false |
| `read_memory` | 按 MMIO 语义确认 | 按实际行为确认 | 按实际行为确认 |

MCP annotation 只是客户端提示，真实安全边界仍由执行策略、`--read-only` 和工具实现强制执行。

## 阶段九：插件 host 和第三插件验证

### 插件生命周期

```mermaid
sequenceDiagram
    participant H as t32mcp Host
    participant P as MCP Plugin
    H->>P: spawn(argv, cwd, env)
    H->>P: initialize
    P-->>H: protocolVersion / serverInfo
    H->>P: notifications/initialized
    H->>P: tools/list
    P-->>H: tool inventory
    H->>H: validate names / schemas / limits
    H->>P: tools/call
    P-->>H: result or protocol error
```

### 插件边界

- child stdout 只能是 MCP JSON frame。
- child stderr 进入 host 日志，不进入 MCP 返回值。
- host 为每个 plugin 分配独立生命周期和工具 owner。
- plugin timeout 后终止 child，并把该 plugin 标记为不可用。
- malformed frame、重复响应、过大 frame 和初始化版本不匹配都失败关闭。
- 工具名称冲突在 host 启动阶段拒绝。
- `t32perf` 通过空 prefix 暴露已有 `perf_*` facade。
- 第三个 plugin 默认使用 `<repo_id>__` prefix。

### 验收场景

1. 只运行 t32mcp 内置 TRACE32 工具。
2. 加载 t32perf，inventory 同时包含 TRACE32 和 `perf_*` 工具。
3. 再加载第三插件，工具名称没有冲突。
4. 第三插件启动失败时，host 给出 manifest、command 和 stderr/协议原因。
5. t32perf 退出后，TRACE32 内置工具仍能返回明确状态。
6. `--read-only` 默认不加载可能产生目标副作用的外部插件。

## 回归测试矩阵

### 诊断

- `state=0`、`cpu=NONE` 时 doctor 返回明确 hint。
- `T32_Cmd` 失败时错误包含 `ERROR.MESSAGE()`。
- `ERROR.CMDLINE()` 和 `ERROR.POSITION()` 缺失时保留原始错误。
- Remote API 断开时不会把二次采集失败误报为主错误。

### 连接和 reset

- attach 默认不执行 reset。
- attach 失败返回 `confirmation_required`。
- 未显式确认时拒绝 reset。
- `mode=reset` 且 ack 为 true 时才允许 reset 序列。
- `--read-only` 隐藏并拒绝 `trace32_connect_target`。
- 连接结果包含 state、CPU、USECORE、实例身份和耗时。

### 运行控制

- `wait=60000.` 时最多 30 秒返回。
- 使用 `Register(PC)`。
- 每秒检查 `STATE.RUN()`。
- 超时包含 `STATE.TARGET()` 和 last error。

### 状态和实例

- `CORE()` 缺省时返回 `usecore=1` 和 `selected_core`。
- `practice_stack_depth > 0` 返回明确提示。
- PowerView 实例变化后报告 restart hint。
- software version、build 和 port 出现在状态中。

### 日志和版本

- transcript 包含成功、失败、超时和 unknown completion。
- 日志不污染 stdout。
- `doctor` 返回 t32mcp version 和 tool interface。
- 旧工具面和新工具面能被明确区分。

### 插件

- repo manifest 版本错误被拒绝。
- host config 未知字段被拒绝。
- 默认 prefix 能隔离第三插件。
- 显式空 prefix 能保留 T32Perf 的 `perf_*` 名称。
- duplicate tool name 在启动时失败。
- child malformed JSON、超时、退出和过大 frame 都有明确错误。

## 主要文件落点

```text
t32mcp.repo.json
t32mcp.config.example.json
docs/troubleshooting.md
docs/plugin-contract.md
docs/configuration.md

t32mcp-rs/src/t32api.rs
t32mcp-rs/src/t32.rs
t32mcp-rs/src/diagnostics.rs
t32mcp-rs/src/inspection.rs
t32mcp-rs/src/capabilities.rs
t32mcp-rs/src/tools/trace32_get_status.rs
t32mcp-rs/src/tools/trace32_manage_instances.rs
t32mcp-rs/src/tools/trace32_connect_target.rs
t32mcp-rs/src/tools/native.rs
t32mcp-rs/src/plugins.rs

skills/lauterbach-trace32-debug-basic/scripts/set_running.cmm
tests/test_diagnostics.py
tests/test_connect_target.py
tests/test_instance_identity.py
tests/test_transcript.py
tests/test_plugin_contract.py
```

## 完成定义

重构完成的最低标准：

- 用户从 `Remote API error 1` 能看到可行动的 TRACE32 错误上下文。
- attach 失败不会自动 reset，也不会把用户直接推向手工 reset；客户端能收到确认请求。
- `trace32_connect_target` 的 destructive 行为受到参数和执行策略双重约束。
- 状态能区分逻辑 core、selected core、PowerView 实例和 PRACTICE 栈。
- PowerView 重启后能提示符号和初始化状态可能过期。
- 所有 MCP 工具有准确的 annotations。
- 服务端 transcript 能重建一次调用的时间线。
- t32mcp、t32perf 和第三插件可以独立发布，并通过配置组合。
- 新增第三插件不需要修改 TRACE32 worker 或 t32perf 内部代码。
- 现有 t32mcp 回归测试全部通过，新增测试覆盖以上故障场景。
