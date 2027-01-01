---
name: crewmoor-issue-team
description: 用户要求用 CrewMoor 四角色团队开发指定仓库的 Issue 时使用，负责启动、交接、运行支持和解散。单独审阅 Issue 或已有团队传消息时跳过。
---

告知用户使用本技能。你是配置方，业务只由 `dispatcher` 调度。团队协议遵循已安装的 `crewmoor-team-flow`，按需查阅启动、收发或会话变更章节。不修改用户全局配置、代理、认证或信任哈希。

## 确认范围、默认档位与项目契约

- 从本次请求确定仓库和 Issue。核对正文、评论与已确认方案，同步基线，记录真实 base，保护已有改动。历史授权不沿用。
- 读取 [交付档位与代理授权](references/delivery-profiles.json)：用户仅给 Issue 号（如 `/crewmoor-issue-team #120`）时，默认采用 **`full` 全闭环档**，不再反问交付终点；仅在目标仓库不确定或用户需求存在矛盾时补问。用户显式说的覆盖约束（如“不发本机”“合并前确认”）始终优先于档位默认值。
- 优先读取目标仓库 `<repo>/.crewmoor/project.json`，不存在时回退读取本技能 `references/projects/<repo_slug>.json`（CrewMoor 仓库见 [crewmoor.json](references/projects/crewmoor.json)），复用其中的干净子环境、完整门禁、受限规则定制、前置探针与本机发布契约。涉及前端且主仓已有已忽略的 `web/node_modules` 时，确认是否软链复用且不跑 `npm ci`。
- 读取 [四角色配置](references/roles.json)。核对本机 CrewMoor、所选容器、Agent 与检查器版本和能力（`team bind --all`、`team allow-rule`、`message send --compact ... -`、`team rotate`、`team compact`、常规 Stop 仅记本地）。缺项报告用户，未经授权不安装或升级。

## 准备批次与规则

在 `~/.local/state/crewmoor/batches/<批次>/` 下统一准备 `brief.md`、`config/`、`rules/`、`messages/`、`evidence/`、`reports/`、`issues/`、四个独立 Git worktree 与私有 `targets/<角色>`。保留原有 `teams/`、`feedback/`、`target/`。推荐直接运行确定性脚本一次生成并校验：

```bash
python3 -B scripts/batch-prepare.py --repo /path/to/repo --issue <N> [--profile full|pr|local] [--allow "cargo test --locked --test <name>"]
```

脚本自动完成主仓基线核对、`gh issue view --json` 非空快照、配置方容器入口识别（`HC_TERMINAL_ID` / `HERDR_PANE_ID`）、4 个 worktree（`dev` 独立分支，其余 detached）、Antigravity `.agents/hooks.json` 临时合入与撤回清单、按项目契约渲染四份 `rules/<角色>.json`（Codex 角色在已安装全局插件 store 时自动写入 `session_store`）、`tool-rule-hook validate` 与合成 `PreToolUse` 校验、`app-target.toml`（默认 core 项目放置）及 `team.toml` 生成。若目标仓库设有 CRAP 门禁，准备 `dev` 规则（或首轮 `crewmoor team allow-rule TEAM_DIR dev [--skip-source] -- <ARGV...>`）时须一并放行仓库规定的改动范围/定向 CRAP 校验入口（如增量改动函数 CRAP 脚本或覆盖改动模块的定向 `cargo llvm-cov --test <name>`），不得让 `dev` 因默认规则拦截跳过 CRAP 自检。

审阅生成的 `brief.md` 与 `config/team.toml`，确认已包含 Issue、已确认方案、交付档位、卡点 1/卡点 2 与共同约束：

- 按 `crewmoor-team-flow` 全员默认优先通过 `stdin` 管道（`crewmoor message send --compact "$BINDING" -`）单步主动交接（仅超长正文或确需留存草稿时传文件路径），严禁用 shell `sleep` 忙等轮询。`reply_to` 填原请求消息 ID。复用已有适用结果，遇阻向调度说明原因和最小方案。
- **防无声卡死双端规程（原生 `schedule` 条件看门狗 + 后台命令强制超时）**：
  - `dispatcher`（Antigravity）每次向 worker 派单准备结束本轮等待前，**必须挂一次性条件看门狗** `schedule(DurationSeconds=600~900, TimerCondition="any", Prompt=...)`（重型完整门禁/CI 可设 `900~1200` 秒；禁 `CronExpression` / `IsDaemon: true`）。**注意：`TimerCondition="any"` 仅会被子 agent 或后台任务消息自动取消，不会被终端注入的用户消息（含 `CM-` 票据）自动取消**；滞留看门狗会使最新 `Stop` 持续为 `fully_idle=false` 并阻塞外部 `crewmoor team compact`，因此收到 worker 交接回复后，以及进入卡点、压缩或解散待命前，**必须显式调用 `manage_task(kill)` 取消该轮看门狗**。若超时被看门狗唤醒，立即运行零写入 `crewmoor team status TEAM_DIR --json` 与 `crewmoor message query` 核查：对长时间卡在后台任务或已 `Stop` 漏发交接的未停派 worker 发送一条简短进度核查消息敲醒（并续挂下一段一次性 `schedule`），若已停派（`halted`/`SessionEnd`）或敲醒后仍无响应则立即通过配置方联系入口主动告警。
  - Antigravity 角色（`dev`/`release` 等）执行任何可能转入后台的构建/测试/CRAP/门禁命令时，**必须显式设置 `NotificationTimeoutSeconds`**（如定向测试 `180~300` 秒、完整门禁 `600` 秒，严禁留空），并对非交互命令加 `< /dev/null`（或有界 `timeout`）防子进程卡在等 `stdin`；因 `NotificationTimeoutSeconds` 仅提醒一次，收到 `Background command is still running` 后须用 `manage_task(status)` 核查输出——若输出停滞或卡在交互输入立即 `manage_task(kill)` 排查，若确仍在正常推进需继续等待，**结束本轮前必须挂 `schedule(DurationSeconds=300, TimerCondition="any")` 复查**，严禁裸等。
- **开发交接必验 CRAP**：凡目标仓库设有 CRAP 门禁（如 `CRAP <= 10`），`dev` 在完成代码与定向测试后、向 `dispatcher` 提交交接送审前，**必须完成本次新增与修改范围的 CRAP 校验并确认达标**（严禁用 `--base HEAD` 清空应查变更、降阈值或以规则拦截为由跳过；缺白名单须先报 `dispatcher` 申请 `allow-rule` 放行并跑通），在交接回执附上实际执行的 CRAP 命令与结果。`dispatcher` 收到缺 CRAP 实证或未达标的开发交接须直接退回 `dev`，严禁流转至 `audit`；同一候选 SHA 且输入未变时，`audit` 核对口径与结果、`release` 负责完整门禁与 CI。
- 仅发布角色运行无差别全量扫库完整门禁。不得自行改规则、拆分枚举全量测试或用脚本绕过。不清 target、不改全局 MBX、不加编译包装脚本。遇锁报告，不中断他人构建。
- 仅限这四个角色，不派生子会话。Antigravity 禁用 `invoke_subagent`、`run_workflow` 和 `swarm`。不启用 Stop That Shit。

## 启动、批量绑定与首轮前置自检

1. 按 [四角色配置](references/roles.json) 原样使用 Agent、`trust_cwd`、`agent_args` 和 `message_constraint`，确认模型和强度已由参数显式指定，`initial_prompt` 保持单行且不超过 4096 UTF-8 字节。
2. 团队名限 1–24 字符。`crewmoor team start` 只执行一次；按返回的 `roles[]` 与配置确定唯一调度入口。部分失败或结果不明时保留记录，不重启、不重发、不重新绑定。
3. 核对四个角色的原生 `SessionStart` 后，执行一次 **`crewmoor team bind TEAM_DIR --all`** 完成全量预检、Codex `session_store` 自动绑定与三名 worker 绑定（全有或全无，任一缺失 0 写入且不覆盖已绑角色；也支持按需单角色 `crewmoor team bind TEAM_DIR WORKER`，绝不用 `message bind` 覆盖）。需要定位或信任审阅时查 [排障指南](references/troubleshooting.md)。
4. 核对实际启动参数与界面显示的模型/强度后，直接向 `dispatcher` 下达交接材料与首轮开工指令，不再单独空转一轮纯探针 Phase 0。
5. **首轮前置自检（Inline Pre-flight Probe）**：每个角色（`dispatcher` 及三名 worker）在执行任何业务命令前，本轮第一个工具调用必须先执行项目契约规定的无副作用原生探针（详见 [工具规则](references/tool-policy.md)）：
   - 受限角色（`dispatcher`/`dev`/`audit`）：执行 `cargo test --help`（或项目等效禁令），确认被 `tool-rule-hook` 原生拒绝；
   - 发布角色（`release`）：执行 `cargo clean --help` 确认清理禁令拒绝，再执行 `cargo test --help` 确认测试入口放行；
   - 若未按预期拒绝，立即停止一切后续操作并报告配置方；确认生效后同轮直接推进业务，并在交接回执中附上探针实证。

## 交接、代理授权与运行支持

将 CLI、团队目录、绑定、规则、交付档位与配置方联系入口交给 `dispatcher`；交接后退出业务调度。

- **配置方默认代理权限**：在不扩大 Issue 需求范围、不降低门禁、不修改用户全局配置/信任哈希的前提下，配置方直接拍板常规技术实现细节，并使用 `crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] -- <ARGV...>` 一次性完成文件规则校验更新与活跃 Codex/OpenCode `session_store` 快照刷新。
- 仅在需求范围变化、破坏性兼容调整或宿主出现 `Hooks need review` 需用户审阅时打扰用户。故障与长批次压缩处理见 [排障指南](references/troubleshooting.md)。

## 强制卡点、核验交付与确定性解散

1. **卡点 1（开 PR 前配置方验收）**：`audit` PASS 且 `release` 本地完整门禁 PASS 后，暂停推送与开 PR，由 `dispatcher` 回调配置方独立验收；`local` 档在此收口，`pr`/`full` 档获配置方放行后推分支、开 PR（`Closes #<N>`）并等 CI 全绿。
2. **合并与本机发布（仅 `full` 档）**：CI 全绿后使用 `--squash` 合并（不加 `--delete-branch`，合并后单独删远端分支）；若项目契约定义了本机发布（如 `crewmoor.json` 的快进主仓、构建 release、备份旧版并原子替换双路径与 SHA256 核验），按契约执行且不触碰 `~/.gemini/config/`。
3. **卡点 2（发布后核验再清理）**：`dispatcher` 回调配置方核验合并/发布结果；获清理指令后，各角色清空私有 `targets/<角色>` 并核对 4 个 worktree 干净（严禁 `cargo clean`、清理共享 target、改全局 MBX 或删已提交本地分支）。
4. **确定性解散**：配置方运行一次解散脚本（先硬校验 4 个 worktree 干净且 `targets/<角色>` 全空，否则拒绝清理并保留全部现场；再依次执行 `crewmoor team stop`、核验 Codex `session_store` 已 `ended: true`、仅撤回本批临时 `.agents/hooks.json`、逐个 `git worktree remove`、清理空的 `targets/` 与 `worktrees/`，保留批次归档）：

```bash
python3 -B scripts/batch-disband.py TEAM_DIR BATCH_DIR
```

最后向用户汇总交付、发布与清理结果。
