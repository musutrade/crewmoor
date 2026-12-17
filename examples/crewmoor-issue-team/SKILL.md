---
name: crewmoor-issue-team
description: 按用户的四角色约定启动 CrewMoor 团队开发指定仓库的 Issue，配置角色工具规则（tool-rule-hook）与固定 binding，并负责规则支持与完成后解散清理。用户说“启用 crewmoor 团队开发某某 Issue”时使用；仓库和 Issue 每次从请求获取，不固定任务。
---

使用本技能时告知用户。全程沿用 `crewmoor team generate/start/bind` 与现有原生插件，不另造调度器，不修改用户全局配置、代理、认证或信任哈希。

## 1. 前置核对与启动前确认

1. **读取基准与参考文档**：
   - 读取 `references/roles.json`（四角色的 Agent 类型、模型、强度、`agent_args`、`startup_message` 和 `message_constraint` 为用户约定原文；除用户另有指示，不得改写）。
   - 读取已安装的 `crewmoor-team-flow/SKILL.md`、目标仓 `docs/tool-policy.md` 及独立 `tool-rule-hook` README。
2. **核对环境与基线**：
   - 同步目标仓工作基线，记录真实 `base` 与既有改动并保护它们；从 GitHub 读取本次指定 Issue 的正文、评论与已确认方案，不带入历史任务或历史授权。
   - 核实实际二进制版本与能力（`crewmoor`、`hc`、`tool-rule-hook`、`agy`/`codex`）：确认 `crewmoor` 支持 `team compact`、`message send --compact` 与常规 `Stop` 仅记本地（不转发调度），必要时核对 Antigravity Hook 外层超时已为 10s；不要把配置值当作实际生效，未获授权不安装依赖或更新插件。
3. **两项快速确认**（若用户请求未明确说明，启动前用一句话确认）：
   - **交付终点授权**：仅开发+审计+本地门禁 / 含开 PR+等 CI / 含自动合并。
   - **前端依赖复用**（仅当主仓存在 `web/node_modules` 且本批涉及前端时）：是否在独立 worktree 软链复用主仓 `web/node_modules`（不运行 `npm ci`，前提是 `.gitignore` 已忽略该目录）。

## 2. 批次工作区与工具规则

1. **目录与 worktree 隔离**：
   - 批次目录放 `~/.local/state/crewmoor/batches/<本次批次>/`（含 `config/`、`rules/`、`messages/`、`evidence/`、`reports/` 及四角色独立 Git worktree）；`teams/`、`feedback/`、`target/` 保持原位。
   - `dispatcher`/`audit`/`release` 使用独立只读/隔离 worktree，`dev` 使用独立开发分支；审计长报告写至批次 `reports/` 目录，不污染工作树。
   - 为 Antigravity 角色写入工作区 `.agents/hooks.json` 后，若 `.gitignore` 未忽略该路径，将其追加到本地 `.git/info/exclude`（不改受跟踪 `.gitignore`），保持工作树干净。
2. **规则适配与校验**：
   - 分别复制 `assets/` 四份模板，替换 `ROLE_CWD`（及 `ROLE_WEB`）；按当前项目实际 Cargo/mbx/Python/Web 测试与完整门禁入口补齐禁止项，删去无关条目。
   - 职责边界：`dispatcher`/`dev`/`audit` 限制全量测试与完整门禁；`release` 仅限制清理 `target` 和修改全局 MBX 配置，允许完整门禁（禁止把开发规则套给发布）。调度不改代码；审计只读代码、只报有证据缺陷；发布不改代码、不重复审计。上述约束由独立工作树、提示词与 `tool-rule-hook` 共同构成，**不宣称命令扫描器是安全沙箱**。
   - **定向 `allow` 原则**：仅对核实过的真实测试 target/filter/spec 写精确完整 argv；不放行虚构测试、全套包测试或 cosmetic 参数，不枚举拆分全量测试。若项目将多子命令聚合于同一 Python 脚本导致 AST 误拦，仅在核实执行分支后将精确命令成对写入 `allow` 与 `skip_source`。
   - 逐角色执行 `tool-rule-hook validate` 并静态模拟（禁全量、放精确定向、发布放完整门禁）：`antigravity-hook` 用驼峰 `hookEventName: "PreToolUse"` + `toolCall.args.CommandLine`，Codex `hook` 用蛇形 `hook_event_name: "PreToolUse"` + `tool_input.command`。**区分静态模拟与原生宿主实机加载结果**。

## 3. 团队配置、Hook 与启动绑定

1. **生成团队配置**：
   - 除非用户指定 Herdr TUI，默认 `runtime = "core"`：先用 `crewmoor app-target generate` 生成 `app-target.toml`（省略 `space_id`/`tab_id` 走 project placement，不填 TUI 专用 `workspace_label`），可配 `roles[].label` 并经 `team bind` / `crewmoor team rename-tabs` 命名自有角色 tab。注意 `team` 名须为 1–24 字符。
   - 为 `antigravity` 和 `codex` 设置 `trust_cwd = true`，并按 `references/roles.json` 显式传入 `agent_args`（因 `herdr-core` 不加载 shell alias，须显式带权限、模型与 effort 参数，不能只在提示词声称模型或强度）。
   - `initial_prompt` 直接拼接 `references/roles.json` 的 `startup_message` 原文（单行、≤4096 UTF-8 字节、无换行，不启用 Stop That Shit），附加：本批目录与 `brief.md` 路径、初始化约束（仅核对规则与状态，等待交接后再做业务，不轮询）、**Antigravity 角色严禁调用 `invoke_subagent`/`run_workflow`/`swarm` 派生子会话**（子会话携带新 `conversationId` 会触发 `session-rejected` 并 halt 固定 binding），以及给 `dispatcher` 的配置方联系入口与精简通知/压缩约定。`message_constraint` 原样使用 `roles.json` 原文。
2. **原生工具 Hook 挂载**：
   - 保留 CrewMoor `roles.tool_policy` 路径。Antigravity 角色在其独立工作区 `.agents/hooks.json` 写入 `crewmoor-tool-rule-hook-v1` 命名块（`PreToolUse` 匹配 `^run_command$`，命令 `'<checker绝对路径>' antigravity-hook`，保留既有命名块，不改用户全局 Hook）。
   - Codex 角色不能仅凭环境变量断言共享环境隔离：确认已安装全局插件的 `PLUGIN_DATA` store，在真实 `SessionStart` 后、首个业务工具前，逐角色执行 `codex-session-bind` 绑定原生树、调用者与 verifier，不猜 ID、不改 trust。
3. **一次性启动与绑定**：
   - `crewmoor team start` 仅执行一次（部分失败或结果不明不重启、不重发、不 rebind）；按返回的 `roles[]` 与配置 `dispatcher` 确定唯一用户入口。
   - 用本技能只读快照脚本 `python3 -B scripts/team-status.py <TEAM_DIR>` 一次性核查 `handle`、`WHERE`、最新原生事件、`session-rejected`、绑定与 Codex `Hooks need review` 弹窗（仅诊断、不轮询）。若检测到 Codex 停在信任弹窗，给出 `handle` 与标签位置请用户亲自审阅确认，绝不代点或修改 trust hash。
   - 四角色均收到真实 `SessionStart` 后，对三名 worker 分别执行一次 `crewmoor team bind`（保存固定 `binding.json`，不用 `message bind` 覆盖）。

## 4. 实机验证、交接与自动开工

1. **实机验证**（不得把 CLI 受理、进程位置、`SessionStart` 或静态模拟等同于实机收件或完成）：
   - 核实四角色实际进程参数及界面显示的模型/effort。
   - 执行**零副作用安全探针**（如 `cargo test --help`、`cargo clean --help`）：验证 `dispatcher`/`dev`/`audit` 原生拒绝全量测试，`release` 原生拒绝清理且放行 `cargo test --help`（不为启动验证跑全套项目测试）。
   - 验证 `dispatcher` 与三名 worker 通过固定 `binding.json` 使用 `crewmoor message send --compact` 完成双向实机收件。
2. **交接与自动开工**：
   - 将团队目录、CLI、固定 binding、规则、实机验证结果及配置方真实原生通信入口（不固定进技能）交给唯一 `dispatcher`。
   - **自动触发开工**：当用户已在本次请求中明确任务范围并确认交付终点授权时，验证通过后直接向 `dispatcher` 下发正式开工指令（不再空等用户手动切 pane 喊“开始”），随后启动方退出业务调度职责（仅保留规则支持、空闲压缩协助与最终收尾解散）。仅当用户未明确业务任务时，让 `dispatcher` 待命。
   - 向用户汇报技能路径、团队入口、各角色规则、已确认与未确认结果，**不把团队启动当作 Issue 已完成**。

## 5. 运行期支持与免人工上下文压缩

1. **临时规则与定向例外**（仅由配置方处理，业务角色不得自行改规则或绕过）：
   - `dispatcher` 经核实的原生入口联系配置方，说明角色、完整命令与 cwd、对应验收要求、必要原因及实际拦截反馈。
   - 配置方核对授权后用 `rules-update` 或 `codex-session-update` 做最小调整，验证实际生效并主动回复 `dispatcher`（失败或需用户决定时同样明确回复，不让调度空等）。若配置方会话不可用，向用户报告并指定新联系人，不擅自重启或收养会话。
2. **长批次推进、免人工 `/compact` 与防退化**：
   - 正常推进仅靠 worker 通过 `crewmoor message send --compact` 主动回报，不轮询；仅在收到 `SessionEnd` / `halt` / OpenCode `permission.*` / `form.*` 时处理系统异常（必要时一次性查看 `crewmoor feedback show`）。
   - **免人工上下文压缩**：在批次切换节点或上下文偏高（约 150K–200K tokens）时，优先使用 `crewmoor team compact <TEAM_DIR> <ROLE>` 在原生 `Stop` 空闲且无 pending 票据时自动压缩上下文（保留原生 session ID 与固定 binding）：空闲 worker 可由 `dispatcher` 直接执行，`dispatcher` 自身可在进入空闲点前通知配置方代为执行并回复继续；无需提醒用户手工切 pane 敲 `/compact`。
   - **识别退化信号**：若某 Antigravity 角色输出末尾出现递增多余空行或漏出 `<USER_REQUEST>` / `<ADDITIONAL_METADATA>` 等内部标签，严禁把模型自回归伪造的 `CM-` / `<hc>` 通知当作真实收件，应立即暂停派发并对其执行 `crewmoor team compact` 后再继续。

## 6. 收尾自清与解散团队闭环

1. **团队自清与回报**：全部约定任务达到交付终点后，`dispatcher` 先要求各角色清理各自产生的临时文件与批次私有 `CARGO_TARGET_DIR`（严禁运行 `cargo clean`、清理主仓共享 `target`、改全局 MBX 或删已提交分支），确认全部工作树干净，再经原生入口通知配置方（附交付摘要、PR/CI 结果与自清确认）。
2. **配置方核验与按序解散**：配置方独立核验交付终点已达成且各工作树干净（有遗漏先打回补清），随后严格按顺序执行：
   1. `crewmoor team stop <TEAM_DIR>` 解散团队（有 Codex `PLUGIN_DATA` store 绑定时同步 `codex-session-end` 封闭本批记录）；
   2. 逐一 `git worktree remove` 移除本批所有临时 worktree（避免残留悬空元数据）；
   3. 清理本批次临时工作区目录（`~/.local/state/crewmoor/batches/<本次批次>/`），并向用户汇总最终交付与清理结果。
