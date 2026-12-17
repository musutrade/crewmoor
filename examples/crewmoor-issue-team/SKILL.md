---
name: crewmoor-issue-team
description: 用户要求用 CrewMoor 四角色团队开发指定仓库的 Issue 时使用，负责启动、交接、运行支持和解散。单独审阅 Issue 或已有团队传消息时跳过。
---

告知用户使用本技能。你是配置方，业务只由 `dispatcher` 调度。团队协议遵循已安装的 `crewmoor-team-flow`，按需查阅启动、收发或会话变更章节。不修改用户全局配置、代理、认证或信任哈希。

## 确认范围和交付终点

- 从本次请求确定仓库和 Issue。核对正文、评论与已确认方案，同步基线，记录真实 base，保护已有改动。历史授权不沿用。
- 仅补问尚未明确的事项。交付到本地开发、审计和门禁，还是包含开 PR 并等 CI，或授权自动合并？涉及前端且主仓已有 `web/node_modules` 时，一并确认是否软链复用。仅在已忽略该目录时复用，复用时不跑 `npm ci`。
- 读取 [四角色配置](references/roles.json)。核对本机 CrewMoor、所选容器、Agent 与检查器版本和能力，包括 `message send --compact`、`team compact`、常规 Stop 仅记本地。缺项报告用户，未经授权不安装或升级。

## 准备批次和规则

在 `~/.local/state/crewmoor/batches/<批次>/` 下放置 `brief.md`、`config/`、`rules/`、`messages/`、`evidence/`、`reports/` 和四个独立 Git worktree。保留原有 `teams/`、`feedback/`、`target/`。开发使用独立分支，其他角色不改源码。审计长报告放在 `reports/`，并行验证各用独立的 `CARGO_TARGET_DIR`。

把 Issue、已确认方案、交付终点和以下共同约束写入 `brief.md`，供四个角色初始化时读取。

- 按 `crewmoor-team-flow` 用 `crewmoor message send --compact` 主动交接，不轮询。`reply_to` 填原请求消息 ID。复用已有适用结果，遇阻向调度说明原因和最小方案。
- 仅发布角色运行完整门禁。不得自行改规则、拆分枚举全量测试或用脚本绕过。不清 target、不改全局 MBX、不加编译包装脚本。遇锁报告，不中断他人构建。
- 仅限这四个角色，不派生子会话。Antigravity 禁用 `invoke_subagent`、`run_workflow` 和 `swarm`。

按 [工具规则](references/tool-policy.md) 为每个角色生成独立规则并校验。默认用 core，先执行 `crewmoor app-target generate`，省略 `space_id` 和 `tab_id` 走项目放置，不填 `workspace_label`。用户指定 Herdr TUI 时按其配置启动。

## 启动、绑定和验证

1. 按角色原样使用 Agent、`trust_cwd`、`agent_args` 和 `message_constraint`，核对模型和强度已由参数显式指定。将 `startup_message` 原文作为 `initial_prompt` 开头，附本批目录、brief 路径和初始化要求。保持单行、总长不超过 4096 UTF-8 字节。
2. 指示各角色先读 brief，只核对任务、规则和状态，交接前不做业务。不要启用 Stop That Shit。向调度提供配置方的实际联系入口和压缩分工。
3. 团队名限 1–24 字符。用 `crewmoor team generate` 生成配置，`crewmoor team start` 只执行一次。按返回的 `roles[]` 与配置确定唯一调度入口。部分失败或结果不明时保留记录，不重启、不重发、不重新绑定。
4. 核对四个角色的原生 SessionStart。按工具规则在首个业务工具前绑定 Codex 插件，再对三名 worker 各执行一次 `crewmoor team bind`，保留各自的 `binding.json`，不用 `message bind` 覆盖。需要定位或信任审阅时查 [排障指南](references/troubleshooting.md)。
5. 核对实际启动参数和界面显示的模型、强度，完成原生规则探针。让调度和每名 worker 通过固定绑定用 `crewmoor message send --compact` 双向验证收件。分别记录受理、原生 Hook 生效和主动回报，未确认项如实说明。

## 交接和运行支持

将 CLI、团队目录、绑定、规则、验证结果与联系入口交给调度。用户已指定任务和交付终点且验证通过时，配置方直接通知调度开工，无需用户再次下令。任务未明确时待命。向用户报告技能路径、团队入口、各角色规则和验证缺口，区分启动与业务完成。

交接后退出业务调度。团队主动交接，不轮询。规则拦截、身份异常、长批次压缩或输出异常时查 [排障指南](references/troubleshooting.md)。配置方负责规则支持、调度自身的空闲压缩和最终解散。

## 核验交付并解散

调度确认达到授权终点后，请各角色清理自产临时文件和批次私有构建产物，核对所有工作树干净，向配置方提交交付摘要、适用的 PR/CI 结果和清理确认。禁止 `cargo clean`、清理共享 target、改全局 MBX 或删除已提交分支。

配置方独立核验交付和工作树，有遗漏先退回补齐。按顺序执行，失败时保留未清理的资源和记录并报告。

1. 用 `crewmoor team stop TEAM_DIR` 解散本批团队，用 `codex-session-end` 结束本批 Codex 插件绑定。
2. 用 `git worktree remove` 逐个移除本批临时工作树。
3. 仅清理本批次临时目录，向用户汇总交付和清理结果。
