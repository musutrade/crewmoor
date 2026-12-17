---
name: crewmoor-issue-team
description: 按用户的四角色约定启动 CrewMoor 团队开发指定仓库的 Issue，配置角色工具规则（tool-rule-hook）与固定 binding。用户说“启用 crewmoor 团队开发某某 Issue”时使用；仓库和 Issue 每次从请求获取，不固定任务。
---

使用本技能时告知用户。先读取 `references/roles.json`，其中四角色的 Agent 类型、模型、强度、默认启动参数、启动消息和每轮约束为用户约定原文；除用户另有指示，不改写。仓库、Issue、日期、base、批次、工作树和团队身份是本次输入，不把历史任务或历史授权带入新任务。

读取已安装的 crewmoor-team-flow/SKILL.md、当前 CrewMoor docs/tool-policy.md 和独立 tool-rule-hook README，沿用 team generate/start/bind 启动链和现有原生插件，不另造调度器或修改用户全局配置、代理、认证和信任。除非用户明确指定 Herdr TUI，默认使用 `runtime = "core"`（先用 `crewmoor app-target generate` 生成本批 `app-target.toml`，省略 `space_id`/`tab_id` 走 project placement，不填 TUI 专用 `workspace_label`，可按需配置 `roles[].label` 并经 `team bind` / `crewmoor team rename-tabs` 命名自有角色 tab）；为 `antigravity` 和 `codex` 角色设置 `trust_cwd = true` 以跳过新工作树目录的信任弹窗；因 `herdr-core` 不加载 shell alias，按需要显式传入启动参数（如 `antigravity` 的 `--dangerously-skip-permissions`、`codex` 的 `--no-alt-screen -a on-request --sandbox danger-full-access`）。批次放 ~/.local/state/crewmoor/batches/<本次批次>/，teams/feedback/target 保持原位。确认实际二进制版本、模型参数、Hook 加载方式；不要把配置值当作实际生效。

开始前先同步工作基线；从连接的 GitHub 读取本次 Issue 正文和评论/已确认方案，记录真实 base 和原有改动，保护它们。只启动本次指定任务；实施、PR、CI、合并权限遵循本次用户授权，不从旧模板继承。按需要使用批次下独立 Git worktree（各角色彼此隔离，审计独立 worktree 不污染开发分支），遵守项目验证复用约定，不清 target、不改全局 MBX、不新造编译包装脚本。已有适用结果跨角色复用。所有工作完成后，按顺序执行清理：先 `crewmoor team stop` 停止团队，再用 `git worktree remove` 移除临时 worktree（避免残留悬空元数据），最后清理本批次临时工作区。

分别复制 assets 中四份规则，替换 ROLE_CWD 与 ROLE_WEB 为当前实际路径；检查当前项目真正使用的 Cargo、mbx、Python、Web 测试和完整门禁入口，补齐具体禁止项，删去与当前项目无关的模板条目。模板不保证覆盖新项目。开发、审计和调度限制全量测试；发布只限制清理等用户禁止操作，允许完整门禁。不得把开发规则套给发布。调度不修改代码；审计只读代码、只报告有证据的缺陷；发布不修改代码、不重复审计。这些职责由独立工作树、提示词及实际 tool-rule-hook 分别约束，不能宣称命令扫描器是安全沙箱。

必要的定向验证由配置方先核对实际测试 target/filter/spec 和完整 argv，再写 allow；不要给虚构测试、全套包测试或 cosmetic 参数放行，不枚举拆分全量测试。Python skip_source 只有核对过真实执行范围才可用。新定向入口被拦截时，角色报告准确命令、用途和失败；配置方核查后用 rules-update 或 native session-update 更新实际生效选择，Agent 不自行改规则或换命令绕过。按角色逐个 validate，并模拟禁止全量、允许精确定向、发布允许完整门禁，记录模拟与原生结果的区别。未获授权不安装依赖或更新插件。

临时权限、规则配置与收尾解散由启动配置方负责，不转交给业务角色。启动交接时记录配置方当前真实通信入口、原生 session 和本批配置位置，不把 pane/session 固定进技能。调度需要临时权限或定向命令例外时，主动联系该配置方，说明角色、完整命令与 cwd、对应已确认验收要求、必要原因及实际拦截反馈；业务角色不自行改规则或绕过。配置方核对授权后实施最小调整，验证实际生效，并主动回复调度，说明已改内容、适用角色/命令、验证结果及是否可继续；失败或需用户决定时也主动回复具体阻碍，不让调度等待无回音。全部约定任务完成后，调度也通过同一原生入口主动通知配置方进入收尾解散流程。配置方仅保留规则支持与收尾解散职责，不接管业务调度。此配置联系与回复使用经核实的原生会话通信入口；团队业务消息仍走既有固定 CrewMoor binding，不为配置联系新建用户角色、团队 binding、后台轮询或 watcher。若配置方会话已不可用，向用户报告并确定新的配置联系人，不擅自重启或收养会话。

启动提示词直接使用 `references/roles.json` 中的角色原文（不启用 Stop That Shit），并附上本批目录、任务说明及初始化约束。按角色 Agent 类型显式配置模型与强度（Antigravity 使用 `--model <角色模型> --effort <强度>`，Codex 使用 `--model <角色模型> -c model_reasoning_effort="<强度>"`，参照 `references/roles.json` 的 `agent_args`），不能只在提示词声称模型或强度。初始仅允许初始化、核对规则、报告状态；等待 bootstrap 交接再做业务，不轮询。使用 message_constraint 原文作为每轮约束。

保留 CrewMoor roles.tool_policy 启动路径。对 Antigravity 角色，在对应角色的独立工作区 `.agents/hooks.json` 中配置 `crewmoor-tool-rule-hook-v1` 命名块（`PreToolUse` 匹配 `^run_command$`，调用绝对路径 `'<checker>' antigravity-hook`，保留已有命名块，不改用户全局 Hook 文件）。对 Codex 角色，共享执行环境不能仅凭客户端环境变量断言角色隔离；若已安装全局原生 tool-rule-hook，确认实际 PLUGIN_DATA store，通过真实 SessionStart 身份在首个业务工具前逐角色 codex-session-bind，绑定原生树和调用者，不猜 ID。不改现有用户插件或 trust。新 Hook 若需要原生信任，报告具体阻碍，不能自己填信任哈希。

team start 只执行一次；部分失败或结果不明不重启、不重发、不 rebind。按 start 返回的 roles 和配置 dispatcher 名确定用户入口。真实 SessionStart 后对三个 worker 分别 team bind 一次，保存固定路径，不能 message bind 覆盖。

审计在批次下独立 Git worktree 中运行，仅阅读代码并执行允许的定向验证，不修改源码；审查完成后直接通过固定 binding 用 `crewmoor message send` 向调度回报有具体证据的缺陷。如需落盘长报告，可写至批次下的独立报告目录（与工作树分离），交付前确认审计工作树保持干净。

验证角色实际模型/effort、原生 Hook 对安全探针的拒绝、以及固定 binding 的实际收件，发布允许完整门禁但不为启动验证执行全套项目测试。不得把 CLI 受理、进程位置、SessionStart、模拟通过等同于业务收件或完成。把配置、binding、规则与验证结果交给唯一 dispatcher；当用户已在本次请求中明确任务范围与交付终点授权时，启动验证通过后即向 dispatcher 下发正式开工指令（不再空等用户手动切去重复指令），随后启动方退出调度职责，后续决策、审批与进度跟进由用户直接在该 pane 进行。最终说明技能路径、团队入口、各角色规则和已确认/未确认结果，不把团队启动当作 Issue 已完成。

## 实操补充约定（已验证经验固化）

1. **启动前两项快速确认**：若用户请求未明确说明，启动前用一句话确认两项：① 交付终点授权（仅开发+审计+本地门禁 / 含开 PR+等 CI / 含自动合并）；② 若主仓已有 `web/node_modules` 且本批 Issue 可能涉及前端，是否在 `dev`/`audit`/`release` 独立 worktree 中软链复用主仓 `web/node_modules`（不运行 `npm ci`，前提是 `.gitignore` 已忽略 `web/node_modules`）。
2. **保持工作树干净（`.agents/hooks.json` 本地忽略）**：为 Antigravity 角色在独立 worktree 中写入 `.agents/hooks.json` 后，若目标仓库 `.gitignore` 未忽略该路径，优先将其追加到仓库本地 `.git/info/exclude`（不修改受跟踪的 `.gitignore`，不污染 `main`），避免 `dev`/`release` 误 `git add` 或导致 `git status` 脏污。
3. **规则适配、Python AST 与模拟口径**：
   - 若项目将 `check`/`clippy`/`fast`/`full` 聚合在同一个 Python 脚本（如 `scripts/dev.py`），`tool-rule-hook` 的静态 Python AST 扫描会因脚本内含 `cargo test` 而拦截所有子命令；仅在对实际执行分支核对无误后，将精确命令成对写入 `allow` 与 `skip_source`。
   - 静态模拟时注意原生事件字段区别：`antigravity-hook` 使用驼峰 `hookEventName: "PreToolUse"` 与 `toolCall.args.CommandLine`；Codex `hook` 使用蛇形 `hook_event_name: "PreToolUse"` 与 `tool_input.command`。
   - 实机原生 Hook 探针统一使用零副作用命令（如 `cargo clean --help`、`cargo test --help`），确保即使 Hook 未加载也不产生破坏性后果。
4. **一次性只读状态快照与 Codex 原生信任弹窗**：使用本技能自带的一次性只读脚本 `python3 -B scripts/team-status.py <TEAM_DIR>` 汇总检查四角色的 `handle`、Herdr 位置（`WHERE`）、最新原生事件、`session-rejected`、固定 `binding.json`、Codex `PLUGIN_DATA` store 绑定及是否停在 Codex `Hooks need review` 弹窗（仅用于诊断，不得写轮询循环）。若检测到 Codex 停在信任弹窗，直接给出其 `handle` 与 Herdr 标签位置请用户亲自审阅确认，绝不代点或修改 trust hash。
5. **Antigravity 角色禁止派生子 Agent 会话**：在 Antigravity 角色的初始化说明中明确禁止调用 `invoke_subagent` / `run_workflow` / `swarm` 创建子会话。Antigravity 子会话会继承父进程的 `CREWMOOR_FEEDBACK_INSTANCE` 但携带新的子 `conversationId`，触发全局反馈 Hook 后会被 CrewMoor 判定为 `session-rejected` 并 halt 该角色的固定 binding。
6. **精简调度通知、长批次上下文膨胀与 Antigravity 退化防护**：
   - **核对安装版 `crewmoor` 的精简通知口径（#101）**：启动前确认运行中的 `crewmoor` 二进制已将所有 `Stop` 事件（含空闲与中间态）限制为仅记本地 journal、不向 `dispatcher` 转发；系统自动转发仅保留 `SessionEnd`、`session-rejected`（Halt）及 OpenCode 需介入的 `permission.*` / `form.*`，并采用紧凑单行 JSON（不重复附带 `recipient_constraints`、不把 `fact` 重复转义塞入 `message.content`、省略空/默认字段）；业务汇报统一走 `crewmoor message send`（不再使用已移除的 `feedback report-to`）。
   - **长批次交接预期与阶段性 `/compact`**：当本批包含多个 Issue 或多轮审计返修时，在给 `dispatcher` 的启动补充说明中（不改写 `references/roles.json` 原文）注明：① 正常业务推进只依赖 worker 通过 `crewmoor message send` 主动汇报，不再收到常规 `Stop` 通知，仅在收到 `SessionEnd` / `halt` / `permission.*` / `form.*` 时处理对应系统异常，必要时一次性查看 `crewmoor feedback show`（不轮询）；② 在批次切换节点（如一批收口/合并后、上下文接近 150K–200K tokens 时）主动提醒用户在 `dispatcher`（及长上下文 `dev`）pane 执行 `/compact`（上下文压缩保留原生 session ID，不触发 `session-rejected`，也不破坏固定 binding）。
   - **识别退化信号并防误判伪造消息**：若观察到某 Antigravity 角色输出末尾出现持续递增的多余空行（`\n` 滚雪球），或正文漏出 `<USER_REQUEST>` / `<ADDITIONAL_METADATA>` 内部标签与跨语言角色头（如 `ユーザー`），说明会话已发生 EOS 失效并开始自回归续写下一轮输入；**不得将模型自行续写出的伪造 `CM-` / `<hc>` 通知当作真实收件或已执行证据**，应先暂停派发新批次并提醒用户在对应 pane 执行 `/compact` 后再继续。
7. **验证通过即自动触发正式开工（无须用户手动切 pane 喊“开始”）**：当用户发起本技能请求时已明确目标 Issue/范围，且已确认交付终点授权，启动方在完成四角色原生 Hook 安全探针与固定 binding 双向收件验证后，应直接向唯一 `dispatcher` 发送一次正式开工指令，将其带入业务推进，随后启动方退出业务调度职责（仅保留规则/定向例外配置支持与最终收尾解散）。用户只在需要人工决策、审阅 PR、执行 `/compact` 或最终确认时介入 `dispatcher` pane；仅当用户未明确业务任务（例如仅要求预建空团队）时，才让 `dispatcher` 停留在待命状态。
8. **完成回报、自清临时文件与配置方解散团队闭环**：
   - **团队收尾与回报**：当本批全部约定任务达到用户授权的交付终点后，`dispatcher` 应先要求各角色自行清理在各自工作树及批次目录内产生的临时文件与独立构建产物（例如临时草稿、未跟踪文件、批次私有 `CARGO_TARGET_DIR`，严禁清理主仓共享 `target` 或修改全局 MBX 配置，且保持已交付分支与 PR 完好），核对全部角色工作树干净，随后通过已记录的原生会话入口主动向启动配置方发送完成通知（附交付摘要、PR/CI 结果及自清确认）。
   - **配置方核验与解散清理**：启动配置方收到 `dispatcher` 的完成通知后，先核验交付终点已达成且各工作树无未提交/未清理残留（若有遗漏则要求 `dispatcher` 补清后再确认）；确认无误后，由配置方按顺序执行收尾：① `crewmoor team stop <TEAM_DIR>` 解散团队（有 Codex 原生 `PLUGIN_DATA` store 绑定时同步执行 `codex-session-end` 封闭本批记录）；② 对本批所有临时 worktree 逐一执行 `git worktree remove`（避免残留悬空元数据）；③ 清理本批次临时工作区目录（`~/.local/state/crewmoor/batches/<本次批次>/`），并向用户汇总最终交付与清理结果。
