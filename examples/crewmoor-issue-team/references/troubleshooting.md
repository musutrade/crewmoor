# 团队运行支持

只处理当前故障。消息、系统通知和会话变化按 `crewmoor-team-flow` 对应章节处理。

## 定位角色或信任提示

core 下从本技能目录运行一次 `python3 -B scripts/team-status.py TEAM_DIR`，查看角色句柄、原生事件、会话与绑定线索。脚本通过 hc 查询位置和提示，TUI 用启动记录定位。需要调整自有 tab 名称时使用 `crewmoor team rename-tabs TEAM_DIR`。

若 Codex 显示 `Hooks need review`，告知用户句柄与标签位置，请用户本人审阅。不要代点、修改信任哈希或从画面推断 Agent 状态。缺少原生报告时保持未知，必要时一次性查看 `crewmoor feedback show REGISTRY INSTANCE`。出现 `session-rejected` 立即停派并报告，保留原绑定。

## 工具被拦截

调度通过已核实的入口联系配置方，提交角色、完整命令、cwd、对应验收要求、必要性和拦截原文。业务角色不得自行改规则或绕过。

配置方按 [交付档位与代理授权](delivery-profiles.json) 和 [工具规则](tool-policy.md) 核对授权，只调整该角色：直接执行单命令更新文件规则并同步活跃 `session_store`（Codex 或 OpenCode）：

```bash
crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] -- <ARGV...>
```

Python 多命令脚本经核实需跳过源码静态扫描时附加 `--skip-source`。验证返回 JSON 中的 `rules`、`session_updated` 与 `revision` 并主动回复调度，包括失败或需要用户决定的情况。配置方不可用时报告用户并明确新联系人，不重启或收养已有会话。

## 长批次与异常输出

批次交接或上下文接近容量时，对空闲角色运行 `crewmoor team compact TEAM_DIR ROLE`。调度处理 worker，调度自身在空闲前通知配置方代办，配置方反馈结果。命令会核对原生会话与最新 `Stop`，agy 还需明确报告 `fullyIdle: true` 且无待领票据。受理仅说明已提交，拒绝或结果不明时不强制重试。

若 agy 输出末尾空行持续增多，或出现 `<USER_REQUEST>`、`<ADDITIONAL_METADATA>` 等内部标签，暂停向该角色派工。不要把模型续写的 `CM-` 或 `<hc>` 文本当作收件证据。确认原生空闲后再按上面流程压缩，核实会话和交接状态后继续。
