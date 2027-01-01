# CrewMoor

一个轻量级 CLI，用于跨容器协调 AI Agent 完成开发任务：分配需求、传递消息、记录反馈、跟踪交付。

当前支持 **Herdr TUI** 和 **Herdr App**（通过 herdr-core），未来计划支持 Orca。

[English](../README.md)

[Antigravity CLI](runtime-launch.md#antigravity-cli) 支持在两种容器里使用原生终端界面和固定会话派工。

```mermaid
flowchart TD
    You["你\n需求 / 决策"]
    D["团队创建的 dispatcher"]
    W["开发 / 评审 / 发布 Agent"]
    You -->|"直接在 dispatcher pane 输入"| D
    D -->|"message send"| W
    W -->|"message send / Hook 通知"| D
    D -->|"进展 / 决策"| You
```

## 容器兼容性

| 容器 | 状态 |
|---|---|
| Herdr TUI | 已支持 |
| Herdr App（herdr-core） | 已支持 |
| Orca | 计划中 |

一个团队运行在一个容器实例中，不同团队可使用不同容器。

用户直接面对 `team start` 创建的 dispatcher，在它的 pane 中下达需求和决策。
dispatcher 使用固定 worker binding 派工并接收回报，只设这一层调度。
启动方交出返回的团队目录和 dispatcher 位置后，由 dispatcher 继续协调；
不把用户既有会话收养进团队。

## 子命令

| 子命令 | 职责 |
|---|---|
| `crewmoor team` | 发现配置事实、启动/停止团队、绑定 worker、零写入 `status`、受控换班 `rotate`、`compact`、`constraint`、`allow-rule`、`rename-tabs` |
| `crewmoor message` | 绑定通道、`send`（文件或 `-` stdin 直传，可选 `--verify-handoff`）、零写入 `query` 回执、`reconcile` 撤销孤儿 Antigravity 票据、客观验真 `verify-handoff`、`source` |
| `crewmoor trace` | 零写入、零建锁、FIFO 安全的统一因果时间线，跨角色归并 `receipts.jsonl`、`events.jsonl` 与 `rotations/`（支持 `--compact` / `--json` / `--sanitize`） |
| `crewmoor project` | 校验官方版本化的 `.crewmoor/project.json` 仓库开发流契约（`validate PATH [--json]`） |
| `crewmoor batch` | 原子化批次原语：`prepare`（独立 per-worktree git exclude + 失败全自动回滚）、零写入 `check` 与守卫式 `disband` |
| `crewmoor trust-check` | 跨组件信任锚与协议握手（`crewmoor`、`tool-rule-hook`、`crewmoor-rattle-authority` SHA-256 与版本漂移检测） |
| `crewmoor feedback` | 注册实例、处理 `hook`、查看 `show` / `show --summary`、`repair` 修复损坏日志、本地 `report`、管理 `hooks` |
| `crewmoor issue` | 分配 GitHub Issue，查询完成状态，取下一项 |
| `crewmoor app-target` | 从运行中的 herdr-core 生成 `app-target.toml` |
| `crewmoor tool-policy` | 校验受信任角色 `tool-rule-hook` 上下文 |

## 快速上手

> **前提**：手动 GitHub issue 命令需要已登录的 `gh`，容器使用以下之一：
> - **Herdr TUI**：`herdr` 正在运行
> - **Herdr App**：`hc`（herdr-core）正在运行并已连接 Herdr App；准备好指向活跃 socket 的 `app-target.toml`

### 1. 安装

```bash
cargo install --path . --bin crewmoor
```

### 2. 注册 Hook 回调

```bash
crewmoor feedback hooks plan claude install REGISTRY BINARY PLAN_DIR
crewmoor feedback hooks apply PLAN_DIR
```

对团队使用的每种 Agent（`claude`、`codex`、`antigravity`）分别安装，保留其他处理器并完成原生
Hook 审阅。仅收集已注册的任务实例；`team bind` 后，worker 的 `SessionEnd` 与会话变更 halt
才会自动转发给 dispatcher（`Stop` 仅记本地日志，不打断调度）。详见 [Hook 安装](agent-feedback.md) 和版本化的
[crewmoor-team-flow 技能](../skills/crewmoor-team-flow/SKILL.md)。

### 3. 启动团队

**Herdr TUI**（`runtime = "tui"`，配置含 `host`）：

```bash
crewmoor team generate /absolute/team-template.toml --output /absolute/team.toml
crewmoor team start /absolute/team.toml /absolute/state
# 使用返回的 team_dir；可绑定单个 worker 或一次性绑定全部未绑 worker。
crewmoor team bind /absolute/state/teams/sample-team worker
crewmoor team bind /absolute/state/teams/sample-team --all
# 为受限角色原子追加可审计作用域白名单（支持 --reason / --for-message / --expires / --until-rotate，换班或到期自动收敛）：
TOOL_RULE_HOOK_EXECUTABLE=/absolute/bin/tool-rule-hook crewmoor team allow-rule /absolute/state/teams/sample-team worker --reason "定向验证" --for-message req-001 --until-rotate -- cargo test --locked --test team
# 校验仓库契约、原子化批次管理与跨组件信任锚握手：
crewmoor project validate /absolute/repo/.crewmoor/project.json --json
crewmoor batch prepare /absolute/batch-spec.json --json
crewmoor batch check /absolute/batch-dir --json
crewmoor batch disband /absolute/batch-dir --json
crewmoor trust-check --compact
# 零写入只读团队状态快照：
crewmoor team status /absolute/state/teams/sample-team --compact
# 受控换班或空闲压缩：
crewmoor team rotate /absolute/state/teams/sample-team worker --compact
crewmoor team compact /absolute/state/teams/sample-team worker
```

**Herdr App / herdr-core**（`runtime = "core"`，配置含 `app_target`）：

```bash
crewmoor team generate /absolute/core-template.toml --output /absolute/team-core.toml
crewmoor team start /absolute/team-core.toml /absolute/state
crewmoor team bind /absolute/state/teams/sample-core-team worker
```

配置模板见 [`examples/team-core.toml`](../examples/team-core.toml)。

生成器读取实际可执行路径、版本及服务端事实，保留模板中的任务、角色、cwd、参数和
prompt。生成模板见 [TUI](../examples/team-generate-tui.toml) 和
[core](../examples/team-generate-core.toml)。TUI 必须明确选择已有 server socket；
core 必须引用已有 app-target，不创建隐藏 sidecar。不传 `--output` 时 stdout 仅为
可审阅 TOML，指定输出必须是新文件；生成过程不启动 Agent 或服务。TUI 客户端与
服务端版本分别记录；当前 core 启动/绑定合同不支持版本不一致，生成时明确拒绝。
详见 [生成字段和校验语义](team-launch.md#generate-factual-fields-from-the-existing-environment)。

从启动结果的 `roles[]` 中找到配置 `dispatcher` 指定的角色，打开它返回的 `handle`
（TUI pane 或 core terminal），直接用自然语言输入任务。用户不需要另注册角色或
建立自发自收 binding。启动方把 `team_dir`、CLI 路径和 worker binding 路径交给
dispatcher。两端原生关联建立后（Codex、Claude 和 Antigravity 通过 SessionStart，[OpenCode v2](opencode.md) 通过原生 API 创建的主 session），逐一绑定 worker。OpenCode 即使在 UI 浏览其他会话时，消息仍固定发往该绑定主 session。缺少 session
或 binding 时只报告一次，不轮询、重复启动或收养会话。启动请求 `accepted` 不代表
Agent ready 或业务完成。完整链路见 [团队启动与交接](team-launch.md)。

### 4. 分配和跟踪需求

```bash
# 把 Issue #42 分配给调度实例
crewmoor issue assign ~/.local/state/crewmoor/feedback musutrade/crewmoor 42 <instance>

# 查看当前分配
crewmoor issue current ~/.local/state/crewmoor/feedback <instance>

# 查询 Issue 是否已关闭
crewmoor issue done ~/.local/state/crewmoor/feedback <instance>

# 取下一项可开发 Issue（默认 label=ready）
crewmoor issue next musutrade/crewmoor
crewmoor issue next musutrade/crewmoor --label sprint
```

### 5. 发送、查询与对账消息

```bash
# 首选：经 stdin 管道直传平铺 JSON（复用 team bind 生成的固定 binding，不重复绑定）。
printf '%s\n' '{"id":"request-001","from":"lead","to":"worker","reply_to":null,"content":"实现已分配需求并主动回报结果。"}' |
  crewmoor message send --compact /absolute/state/teams/sample-team/roles/worker/binding.json -
# 或传消息 JSON 文件：
crewmoor message send /absolute/state/teams/sample-team/roles/worker/binding.json /absolute/request.json
# 零写入回执查询、安全撤销孤儿 Antigravity 票据、交接客观验真与统一因果时间线：
crewmoor message query --compact -- /absolute/state/teams/sample-team/roles/worker/binding.json request-001
crewmoor message reconcile --compact -- /absolute/state/teams/sample-team/roles/worker/binding.json request-001
crewmoor message verify-handoff --compact /absolute/handoff-message.json
crewmoor trace /absolute/state/teams/sample-team --compact --sanitize
```

dispatcher 创建平铺请求，例如
`{"id":"request-001","from":"lead","to":"worker","reply_to":null,"content":"实现已分配需求并主动回报结果。"}`。
worker 用同一 binding 主动回复：新 `id`、交换 `from` / `to`，
`reply_to: "request-001"`。`reply_to` 指原请求消息 ID，不是角色名。
`transport: accepted` 仅代表提交受理；主动回复才证明实际收件和业务进展。
团队成员不把底层 `herdr agent prompt` / `hc send` 当作另一条业务通信通道。
详见 [消息语义](messages.md)。

### 6. 查看反馈记录

```bash
crewmoor feedback show ~/.local/state/crewmoor/feedback <instance> --summary
crewmoor feedback repair ~/.local/state/crewmoor/feedback <instance>
```

业务结束后，仅清理团队记录的自有资源：

```bash
crewmoor team stop /absolute/state/teams/sample-team
```

## Herdr App / herdr-core

`runtime = "core"` 的团队通过 **app-target 文件**连接已运行的 herdr-core 实例。

### 生成 app-target.toml

```bash
# 打印到 stdout（审阅后再保存）
crewmoor app-target generate

# 直接写入新文件（拒绝覆盖已有文件）
crewmoor app-target generate --output app-target.toml

# 指定非默认 socket
crewmoor app-target generate --socket /run/user/1000/herdr-core/other.sock --output app-target.toml
```

该命令从活跃 socket 只读查询 `server.status` 与 `doc.get`，自动填写 `session`、`socket`、`core_id` 和 `machine`，并将可用 space/tab 以注释列出（默认省略两者以使用 project placement 模式）：

```toml
# app-target.toml
session   = "my-session"
socket    = "/run/user/1000/herdr-core/default.sock"
core_id   = "<hc server status 中的 id>"
machine   = "<机器名>"
space_id  = "<Herdr App 中的 space id>"   # 可选；省略则使用 project placement
tab_id    = "<已有或新的 tab id>"         # 与 space_id 同时省略或同时填写
```

CrewMoor 读取该文件、核对运行中的 core 身份，并通过已有 socket 完成所有终端发送，不启动也不停止 core 进程。

### 每角色独立 App tab

使用 project placement（`app-target.toml` 同时省略 `space_id` 和 `tab_id`）时，全队共享 dispatcher 的项目 Space，每个角色自动获得独立 Tab（即使跨 worktree）。使用显式 ID 时，所有角色默认共享 `app-target.toml` 指定的 tab；可在 `team.toml` 中为单个角色设置 `tab_id` 覆写。

- 仅 `runtime = "core"` 团队允许角色级 `tab_id`。
- 显式选择的 space 须已存在，`app-target.toml` 须同时指定 `space_id` 和 `tab_id`。
- `app-target.toml` 的 `tab_id` 和角色级 `tab_id` 都可使用新 ID，由已连接的 App 按原生标签自动收养并创建未命名 tab，无需预建。ID 格式及精确 `<machine>/` 前缀受校验；合法但写错的 ID 会多出一个 tab。自有终端结束后，App 移除空的新 tab；CrewMoor 不写布局或删除用户的 tab/space。示例见 [team-core.toml](../examples/team-core.toml)。

## 会话完整性

角色可配置可选 `initial_prompt` 传入用户明确授权的初始化文本：Codex 和 Claude 使用原生交互位置参数，Antigravity 单角色启动使用 `--prompt-interactive`（`team start` 默认延迟提交一次，可用 `CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS=0` 恢复 argv），OpenCode 在原生 API 创建的主 session 上使用 `--prompt`。CrewMoor 限制其非空、不超过 4096 UTF-8 字节、无控制字符且不以 `-` 开头；配置快照和启动 argv 会保留正文，请勿放入密钥或 token。详见 [初始化与失败处理](team-launch.md#optional-initialization-with-initial_prompt)。

CrewMoor 在绑定时记录每个 Agent 的原生会话身份：Codex、Claude 和 Antigravity 来自各自原生 Hook；OpenCode 固定绑定原生 API 创建的主 session 与私有端点，UI 切换页面不影响投递。对 Hook 角色，不同原生 session 会留下可见的 `session-rejected` 事实，后续涉及该 dispatcher 或 worker 的普通发送均拒绝，保留原 binding 和关联；Antigravity 每次投递前还会由 PreInvocation Hook 核对实时 `conversationId`。发现会话变化应立即停止向该角色派工并报告用户，不自动 rebind、重启或恢复。worker 每条被拒的 Hook 事件可向未变更的 dispatcher 转发一条 halt 通知；dispatcher 自己的事件保留在本地，由用户直接查看。两端事实均可用 `feedback show` 查看；轮次结束不等于业务完成。详见 [Antigravity 消息投递](messages.md#antigravity-cli) · [OpenCode 传输](opencode.md)。

## 无后台进程

没有常驻进程，也没有状态机。Hook 回调记录原生事件并转发已绑定 worker 的通知，
不查询 GitHub 或派发需求。

## 自动接续暂停

Stop Hook 已移除需求完成状态查询、下一项选择及交付。通过这条 Hook 路径自动接续
下一项的能力暂停，承接方案待 [#51](https://github.com/musutrade/crewmoor/issues/51)
讨论确定；本步没有替代触发机制或后台实现。

业务 Agent 仍可显式使用 `issue assign/current/done/next`。Stop 只表示本轮停止，
不代表业务完成。

## 质量门禁

CRAP ≤ 10，非测试代码无 `unwrap()`，零 Clippy 豁免。

```bash
cargo +stable run --locked --manifest-path tools/quality/Cargo.toml -- verify
```

详见 [quality-gates.md](quality-gates.md)。
