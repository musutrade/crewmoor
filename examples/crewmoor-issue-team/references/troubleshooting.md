# 团队运行支持

只处理当前故障。消息、系统通知和会话变化按 `crewmoor-team-flow` 对应章节处理。

## 定位角色或状态快照

`tui` 与 `core` 均优先使用零写入、零建锁的原生只读入口查看本地事实（不抓屏、不向容器发输入、不轮询）：

```bash
crewmoor team status TEAM_DIR --compact
crewmoor team status TEAM_DIR --json
crewmoor feedback show REGISTRY INSTANCE --summary
```

也可从本技能目录运行一次 `python3 -B scripts/team-status.py TEAM_DIR`（直接复用原生 `crewmoor team status`，已移除 `hc read` 抓屏；仅在显式传入 `--checker` 或环境中已设 `TOOL_RULE_HOOK_EXECUTABLE` 且与角色配置完全一致时查询 `session_store`，否则显示 `unknown` 而不执行外部程序）。需要调整自有 tab 名称时使用 `crewmoor team rename-tabs TEAM_DIR`。

退出码 `0` 仅表示只读查询完成，不能当作派工许可；`Stop` 不证明业务完成。仅 `session-rejected.flag` 或来自 `native-hook` 的 `session-rejected` 构成停派（`halt.status = halted`），应立即停派并报告、保留原绑定；显式 `feedback report` 拒收或 `hook-rejected` 单独展示，不按一概停派处理。若日志存在已完成损坏行，`team status` 与 `feedback show --summary` 会返回已读事实、损坏行号、`incomplete: true` 并以非零退出码退出，需按提示运行 `crewmoor feedback repair REGISTRY INSTANCE`。

若 Codex 需要原生 `/hooks` 信任审阅，告知用户句柄与标签位置，请用户本人审阅；不要代点、修改信任哈希或从终端画面推断 Agent 状态。缺少原生报告时保持 `unknown`。

## 工具被拦截

调度通过已核实的入口联系配置方，提交角色、完整命令、cwd、对应验收要求、必要性和拦截原文。业务角色不得自行改规则或绕过。

配置方按 [交付档位与代理授权](delivery-profiles.json) 和 [工具规则](tool-policy.md) 核对授权，只调整该角色：设置可信的 `TOOL_RULE_HOOK_EXECUTABLE` 锚点后，执行单命令更新文件规则并同步活跃 `session_store`（Codex 或 OpenCode）：

```bash
TOOL_RULE_HOOK_EXECUTABLE=/absolute/bin/tool-rule-hook crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] -- <ARGV...>
```

Python 多命令脚本经核实需跳过源码静态扫描时附加 `--skip-source`。验证返回 JSON 中的 `rules`、`session_updated` 与 `revision` 并主动回复调度，包括失败或需要用户决定的情况。配置方不可用时报告用户并明确新联系人，不重启或收养已有会话。

## 长批次、受控换班与异常输出

- **明确交接边界受控换班（#73，优先于耗时压缩）**：调度收到 worker 业务交接、核对上下文报告（或 `未知`）并确认无在跑工具/待处理审批/未确认发送后，可在交接边界直接换新 worker 会话（仅限 worker，显式拒绝 `dispatcher`；`Stop` 本身不触发换班，不硬编码阈值）：
  ```bash
  crewmoor team rotate TEAM_DIR WORKER_ROLE --compact
  crewmoor team status TEAM_DIR --compact
  crewmoor team bind TEAM_DIR WORKER_ROLE
  ```
  换班自动归档旧代次至 `roles/<worker>/rotations/<seq>/` 并保留旧实例历史日志与 `team.json` 完整配置（模型/effort/cwd/guard/角色约束）；绑定后仅发短交接，不回灌全量历史、不重跑已完成验证。停止或启动失败/结果不明时保留现场证据并回报，绝不盲目重试。
- **需要保留当前会话压缩时**：对空闲角色运行 `crewmoor team compact TEAM_DIR ROLE`。调度处理 worker，调度自身在空闲前通知配置方代办，配置方反馈结果。命令会核对原生会话与最新 `Stop`，agy 还需明确报告 `fullyIdle: true` 且无待领票据。受理仅说明已提交，拒绝或结果不明时不强制重试。
- **agy 异常输出**：若 agy 输出末尾空行持续增多，或出现 `<USER_REQUEST>`、`<ADDITIONAL_METADATA>` 等内部标签，暂停向该角色派工。不要把模型续写的 `CM-` 或 `<hc>` 文本当作收件证据。确认原生空闲后再按上面流程换班或压缩，核实会话和交接状态后继续。
- **防无声卡死看门狗与后台任务复查（零守护进程、零 `sleep` 轮询）**：
  1. **调度条件看门狗**：`dispatcher`（Antigravity）向 worker 派单准备结束本轮前，挂一次性原生定时器 `schedule(DurationSeconds=600~900, TimerCondition="any", Prompt=...)`（重型门禁/CI 设 `900~1200` 秒；禁 `CronExpression`/`IsDaemon`）。**注意：`TimerCondition="any"` 仅会被子 agent 或后台任务消息自动取消，不会被终端注入的用户消息（含 `CM-` 票据）自动取消**；滞留看门狗会使最新 `Stop` 持续为 `fully_idle=false` 并阻塞外部 `crewmoor team compact`，因此收到 worker 回复后，以及进入卡点、压缩或解散待命前，**必须显式调用 `manage_task(kill)` 清理该轮定时器**。仅当超时未收到交接被唤醒时，执行零写入 `crewmoor team status TEAM_DIR --json` 与 `crewmoor message query`：
     - 若 worker 已 `halted`（`session-rejected`）或 `SessionEnd`：严禁继续发信，立即报配置方；
     - 若原消息 `unconfirmed`：严禁原样重发业务请求，先按 `#74` 查回执或报配置方；
     - 若 worker 仍 `not_halted`，但长时间挂在后台任务（`Stop` `fully_idle: false`）或早已空闲（`fully_idle: true` / Codex `Stop`）漏发交接：发送一条新 `id` 的简短进度核查消息敲醒 worker（让其 `manage_task(status/kill)` 自检或补发交接）并续挂一次 `schedule`；连续敲醒仍无响应则立即报配置方告警。
  2. **Worker 后台子进程防死挂**：Antigravity worker 跑可能转后台的构建/测试/门禁命令时必设 `NotificationTimeoutSeconds` 且非交互命令加 `< /dev/null`；由于 `NotificationTimeoutSeconds` 仅触发一次，收到 `Background command is still running` 后须查 `manage_task(status)`——输出停滞或卡交互立即 `manage_task(kill)`，确认正常推进仍需等待时必挂 `schedule(DurationSeconds=300, TimerCondition="any")` 复查。

## 四类故障只读排障对照与进程变更人工恢复（#26 / #62）

全流程禁止自动重试、自动恢复、终端抓屏或静默修改既有 record/binding：

| 故障现象 | 零写入只读诊断命令 | 核查要点 | 人工处置步骤 |
| --- | --- | --- | --- |
| Agent 长时间无响应、Hooks 无状态输出 | `crewmoor team status TEAM_DIR --compact`、`crewmoor feedback show REGISTRY INSTANCE --summary` | 看最新原生事件与 agy 待领票据；缺原生状态时保持 `agent_state: unknown` | 确认是否未启动、等审批或卡住；仅在人工/调度确认后介入 |
| `message send` 返回 `unconfirmed` | `crewmoor message query --compact -- BINDING MESSAGE_ID` | 核对投递回执与反向关联回复；`business_completion` 恒为 `unknown` | **严禁自动重发**；保留原请求与回执并报告一次 |
| `team bind` 失败或 session 不匹配 | `crewmoor team status TEAM_DIR --json`、`crewmoor feedback show REGISTRY INSTANCE --summary` | 区分未注册、`partial`/`conflict`、原生 `session-rejected` 停派与显式 `feedback report` 拒收 | 未注册待原生事件后重绑；`session-rejected` 立即停派并报告，不自动 rebind/收养 |
| core 终端与 record 不一致 / `process changed; refusing operation`（#62）/ 已完成日志行损坏（#61） | `crewmoor team status TEAM_DIR --json`、`crewmoor feedback show REGISTRY INSTANCE --summary`、只读核对 `record.json`/`binding.json` 与进程身份 | `#62` 核查具体角色/组件及 `expected(pid, start_ticks, dev:ino, exe)` vs `actual(...)`（含旧绑定缺 `dev:ino` 遇包替换 `(deleted)`，或进程/二进制确已变更）；`#61` 核查 `corrupt_line` | 保留原 `binding.json` 与日志（严禁静默 `rebind` 或自动重发）；日志行损坏显式执行 `crewmoor feedback repair REGISTRY INSTANCE`；进程/终端变更由用户或调度在确认边界执行 `crewmoor team rotate` + `team bind`（worker）或 `crewmoor team stop` 后换新团队目录重启 |

> 注意：`crewmoor inspect` **非零写入命令**，执行会加锁并改写 `launch/record.json`（成功写 `Observed`，失败可能写 `UnknownOutcome` 并清除 `process_verified`，影响原证据保存与后续 `team rotate`）；仅在明确授权的状态更新操作中使用，不得归入零写入只读排障阶段。
