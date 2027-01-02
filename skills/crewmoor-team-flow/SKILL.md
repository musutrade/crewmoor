---
name: crewmoor-team-flow
description: 使用 crewmoor team start/bind 与 message send/resend、escalation 与零写入 team status，在用户直接面对的团队 dispatcher 和 worker 之间主动派工、交接、回报与异常升级；处理原生 Hook 通知与会话变更，适用于 Herdr TUI、Herdr App/core 与 Orca。
---

# CrewMoor 团队协作

CrewMoor 提供团队创建、固定双端 binding、消息传输和原生会话核对；Agent
完成业务并主动回报。只设一层 dispatcher：用户直接在 `team start` 创建并记录的
dispatcher pane / terminal 下达任务。启动方完成交接后退出调度职责。

## 1. 启动身份与人类入口

```text
crewmoor team start /absolute/team.toml /absolute/state
crewmoor team bind /returned/team_dir WORKER_ROLE
```

使用 `team start` 返回的 `team_dir` 和 `roles[]`，按配置中的 `dispatcher` 角色名
选择其返回 `handle` 与 `feedback_instance`，不要从侧栏顺序、示例或环境变量猜。
启动方把 CLI、团队目录、角色身份和 worker binding 路径交给该 dispatcher；用户
随后直接在其返回的 pane / terminal 输入自然语言，不需要另建用户角色、自发自收
消息或 binding。不保留外层调度 Agent，不收养既有会话。

`team bind` 需要两端原生关联已建立。Codex、Claude 和 Antigravity 用 SessionStart，OpenCode v2
用本次私有原生 API session.create 返回的主 session。它为每个 worker 写入
一次 `TEAM_DIR/roles/WORKER_ROLE/binding.json`，之后请求与回复都复用该文件；
不要再用独立的 `message bind` 覆盖或重复创建。缺少 session/binding 时报告具体
缺项一次，不轮询、不盲目重复启动、不自动 rebind。启动受理、进程位置和退出事实
只用于资源定位，不等于 Agent ready 或业务完成。

Codex/Claude 的 `initial_prompt` 使用原生交互 positional prompt，Antigravity 单角色启动使用
`--prompt-interactive`（`team start` 默认以 `CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS` 延迟一次提交，
设为 `0` 时恢复 `--prompt-interactive`），OpenCode 在原生 API
建立固定主 session 后使用交互子进程的 `--prompt`；都在 `team bind` 前经同一启动路径
传递一次说明，之后才进入团队消息
协议；core 模式同样如此，不依赖 `HERDR_ENV`。TUI / App/core 使用同一角色与消息
约定，不在不同容器间另造 Agent 状态适配或恢复层。Antigravity 角色还可按角色配置可选的
`auto_compact_override`（正整数、`K`/`M` 缩写或 `1%`..`100%`），在 core/TUI 启动及 `team rotate`
中仅向该角色子进程隔离注入 `AGY_CLI_AUTO_COMPACT_OVERRIDE`，同时通过环境清理防止父进程/宿主泄漏到未配置角色，不修改全局环境或共享常驻服务。

正文只由用户或明确授权的配置提供，不生成工具专用命令或扩大授权。CrewMoor 当前
限制为非空/不全空白、最多 4096 UTF-8 字节、不含控制字符（含换行）、不以 `-`
开头；不是 Agent 原生限制，不截断改写。正文随 `team.json`、launch record 和 argv
保留，禁止放密码、key、token 等秘密。未配置时不添加正文。
generate、bind、Hook、start 返回及普通消息不补发；重复 start/bind 拒绝覆盖，部分
失败或结果不明不 relaunch、重发或 rebind，不承诺 exactly-once。分别核实原生提交、
Agent 实际收到、guard 调用及配置生效；不能确认的事实报 unknown，不能以受理或回复代替。

## 2. 业务消息是平铺 JSON

```json
{
  "id": "request-001",
  "from": "lead",
  "to": "dev",
  "reply_to": null,
  "content": "实现已分配需求，完成验证后主动回报准确提交和证据。"
}
```

- `id`：本批唯一的新消息 ID；`at_most_once` 通道无接收端去重，严禁自动重发；仅 `receiver_dedup` 通道在原投递 `unconfirmed` 后允许人工/调度显式执行 CMRA 门控的 `crewmoor message resend`。
- `from` / `to`：该 binding 已登记且互不相同的角色名；dispatcher 不必命名为 `lead`。
- `reply_to`：回复所针对的原消息 ID；新请求可省略或为 null，不填写角色名。
- `content`：非空、至多 16384 字节的 UTF-8 文本。
- `reply_by` / `sla_hint`（可选，向后兼容）：无轮询活性元数据——`reply_by` 为正整数 UTC 毫秒时间戳（CLI 可用 `--reply-by EPOCH_MS` 或 `--reply-by-secs SECS` 传入），`sla_hint` 为简短单行预期提示（CLI 用 `--sla-hint TEXT`）。仅作为客观时钟参考，绝不推断 Agent 空闲、卡死或业务完成。

所有角色（`dispatcher`、`dev`、`audit`、`release`）日常派工与交接**默认优先通过 `stdin` 管道直传**（`MESSAGE` 参数写 `-`，单次命令直接完成发送与回执，省去先写消息文件的额外工具往返；纯内存读取、不创建消息输入文件或 stdin/TUI 输出捕获临时文件；投递回执仍自动记入同级 `<binding>.receipts.jsonl`，Antigravity 通道既有注册表票据机制不变）；仅当正文较长或确需在 `messages/` 留存草稿原文时改用文件模式。使用任务给定的准确 CLI / binding 路径发送（**每条消息仅执行一次**，在 `--compact` 与默认/`--json` 之间二选一，勿连续执行两条命令导致重复发送）：

```bash
# 默认首选：stdin 管道模式（全角色通用，单步直传、零消息文件落地）
printf '%s\n' '{"id":"reply-001","from":"dev","to":"dispatcher","reply_to":"request-001","content":"实现与定向验证已完成，详见提交与证据路径。"}' |
  "$CREWMOOR" message send --compact "$BINDING" -

# 可选回退：文件模式（适用于超长多行正文或确需在 messages/ 留存原文文件时）
"$CREWMOOR" message send --compact "$BINDING" "$MESSAGE_FILE"
```

- 上述 `--compact` 适合人类/Agent，单行输出双方角色、完整消息 ID 与实际传输结果。
- 需要脚本解析完整 `Receipt` JSON 时，改用不带 `--compact` 的默认形式或显式 `--json`：`"$CREWMOOR" message send --json "$BINDING" -`（或传 `"$MESSAGE_FILE"`）。
- `stdin` 模式与文件模式共用同一 `Message` 校验（`content` 限制为 1..16384 UTF-8 字节，原始 `stdin` JSON 上限 256 KiB）和角色/会话/容器/socket 核对；示例中的角色名、消息 ID、`reply_to` 与 binding 路径必须替换为真实任务值。不写消息文件不等于自动免审批，CLI 执行、读取既有 binding/上下文及访问团队 socket 仍受既有只读/审批约束；传输受理、对方实收与业务完成仍须分别确认，`结果未确认` 绝不自动重发。

不要把接收到的渲染文本或 `{"team":...,"message":...}` 信封作为发送文件。
四种 Agent（Codex、Claude、OpenCode v2、Antigravity CLI）在 TUI 与 App/core 收到普通业务消息时，
统一采用正文优先的可读格式（`【CrewMoor】from → to`、消息头仅在存在 `reply_to` 时显示 `· 回复 <id>`、
完整保留原文/换行/代码块/JSON 示例、非空角色约束置于正文后 `── 角色约束 ──` 下，单次投递仅一份正文）：

```text
【CrewMoor】dev → lead
团队 sample · 消息 reply-001 · 回复 request-001

实现已提交；head、验证日志、真实验收和剩余限制见交接材料。

── 角色约束 ──
（接收角色的完整约束，空约束时省略本段）
```

Antigravity CLI 终端触发行仍为一次性票据 `CM-<32位十六进制>`（不提前暴露正文），
仅在 `PreInvocation` Hook 核对通过后把上述可读正文注入模型上下文。

收到消息后由 Agent 处理业务，主动通过同一 binding 回复，例如：

```json
{
  "id": "reply-001",
  "from": "dev",
  "to": "lead",
  "reply_to": "request-001",
  "content": "实现已提交；head、验证日志、真实验收和剩余限制见交接材料。"
}
```

回复使用新 `id`，`reply_to` 保持原请求 ID。CLI 检查标识符格式及其不等于自己的
`id`，不维护消息历史或自动核实关联；正确关联由 Agent/本技能负责。

接收时的 `── 角色约束 ──` 段落（对应内部信封 `recipient_constraints`）由
CrewMoor 本次从运行 `TEAM_DIR/team.json` 按接收角色读取约束原文（未配置或全空白时省略）；
系统通知（`SessionEnd`、halt、OpenCode `permission.*`/`form.*`）不重复附带角色约束。
正文和约束只有一次原生提交，不再另发约束 B。发送文件仍只填写业务 Message，
不自行填写该字段。纠正配置使用 `crewmoor team constraint TEAM_DIR ROLE TEXT_FILE`
原子保存；修改初始化 TOML 不影响运行团队。旧 binding 缺来源时使用
`crewmoor message source BINDING TEAM_DIR` 一次补齐，不重启或 rebind。
角色约束不提高模型指令优先级，也不替代 Hook；受理、实际收件与遵守分别报告。

`已受理`（`accepted`）、`已排队`（`ticket-queued`）、`Hook 已注入`（`hook-injected`）
只代表原生传输结果，不等于对方已阅读、执行或完成；`结果未确认` 时切勿自动重发，
保存原请求与收据并报告一次，可随时使用只读查询核对同一绑定下的投递回执与精确关联回复（零写入、零建锁、不触发 `agent prompt` 或 Hook，不替代主动交接，也不用于轮询）：

```bash
"$CREWMOOR" message query --compact -- "$BINDING" "$MESSAGE_ID"
```

- 默认/`--json` 输出结构化 JSON，严格分开展示 `delivery`（`channel_accepted` / `rejected_before_submit` / `unconfirmed` / `ticket_revoked` / `no_record` / `multiple_directions`）与 `reply`（仅匹配同一绑定下 `reply_to == MESSAGE_ID` 且方向相反的已受理回复），`business_completion` 恒为 `unknown`；若原投递为 `unconfirmed` 且后续收到匹配回复、同方向重试或安全对账撤票，历史未确认事实均完整保留、不抹掉原回执；查询以 `-` 开头的合法 `MESSAGE_ID` 时使用 `--` 分隔选项与位置参数。回执写入为尽力记录（只读目录写失败不反转已完成的发送或已完成的原子撤票结果，缺记录时显示 `no_record`，而 `reconcile` 会在输出中诚实标注 `receipt_recorded: false`）。
- 普通业务消息只走 `crewmoor message send`，
不绕过它使用 `herdr agent prompt`、`hc send` 或终端输入。它们可以是 CrewMoor 内部传输实现，
不是另一条团队业务通道。

## 3. 主动交接与证据

系统通知（`SessionEnd`、停派 `session-rejected`、OpenCode `permission.*`/`form.*`）统一渲染为
`【CrewMoor 系统通知】from → to · <事件类型>`，突出停派角色/原因/绑定保留或介入建议，并在末尾附一行紧凑
`事实：{...}` 原生结构化 JSON（不重复角色约束，不重复转义正文）。通知类型仅来自可信结构化事件，
普通业务正文即使含类似文本或 JSON 也不会触发系统处理或冒充系统事件。

dispatcher 是唯一派工者。worker 等待有效任务后执行，只按已授权范围推进；长任务
主动报告发现、限制和下一步，不把等待变成反复读取对方文件或状态。

完成或需要修正时，交接至少包含：需求、base/head 完整 SHA、目的、主要文件、
验证日志（设有 CRAP 门禁的项目，开发交接须包含本次改动范围的 CRAP 校验命令与达标结果，未验或未过 CRAP 不得送审）、真实验收与剩余限制。区分传输受理、本人实际收件、自动测试、独立审计、
真实原生验收和 CI；不得相互代替。没有可推进事项时结束本轮，等待主动消息。

- **平台无关无轮询活性元数据与异常升级出口（#155，零轮询、零看门狗耦合、零状态猜测）**：
  - **解除对单一客户端定时器的硬耦合**：不再依赖 Antigravity 专属 `schedule(TimerCondition="any")` + `manage_task(kill)` 看门狗（避免滞留定时器反噬 `Stop.fully_idle` 或 `team compact`，且换用 Codex / Claude / OpenCode / Orca / Alma 作为调度时同样可用）。
  - **派单附带可选活性提示**：派单时按需传入 `--reply-by-secs <秒>`（或 `--reply-by <UTC毫秒>`）与 `--sla-hint "<说明>"`，仅客观记录在消息与回执中，不启动任何后台守护进程或自动轮询。
  - **统一只读快照核查**：任何外部平台（Herdr / Orca / Alma）或调度可通过严格零写入的 `crewmoor team status TEAM_DIR --compact` / `--json` 客观查看每个角色的 `liveness`（距最近派发已过时长 `elapsed_ms`、对应 `reply_to` 状态 `awaiting_reply`/`replied`/`unconfirmed`/`revoked`、是否超过 `reply_by` 的纯时钟事实 `reply_by_overdue`、最后原生事件、Antigravity 待领票据与待审升级数 `pending_escalations`）；`reply_by_overdue == true` 仅代表时钟已过期望时间，绝不推断 Agent 为 `idle`、`stuck` 或业务完成。
  - **平台无关异常升级出口（Operator Escalation Sink）**：`session-rejected` 停派、`unconfirmed` 投递、OpenCode 阻塞类 `permission.*`/`form.*`、Orca `agent_prompt_blocked` 及人工交付卡点均按 `dedup_key` 去重追加到 `TEAM_DIR/escalations.jsonl`（若在 Schema v2 `team.toml` 声明了 `[escalation_sink]` 单次外部命令，如 `examples/alma-escalation-sink.py` 对接 `alma send text --file -` / `alma thread notify`，则在首次触发时有界超时单次外发、失败隔离不反噬主流程）。使用零写入 `crewmoor escalation list TEAM_DIR --pending --compact` 查看待审项，人工处理后执行 `crewmoor escalation ack TEAM_DIR ESCALATION_ID --compact` 追加确认，亦可在 `crewmoor trace TEAM_DIR` 查看全链路升级事件。
  - **显式 CMRA 门控安全重投**：原投递返回 `unconfirmed` 时仍**严禁自动重发**。先用 `crewmoor message query` 与 `crewmoor team status` 核对；仅当通道能力矩阵诚实声明 `intake_idempotency = receiver_dedup`（Antigravity `agy-tickets/` + `PreInvocation` 原子幂等账本，或现代 Orca 已记录真实 `requestId` + `incarnationId`；普通 PTY Codex/Claude、OpenCode v2 及 Orca `old-host` 严格保持 `at_most_once`）且无冲突、未在接收端账本已接纳时，方可由人工/调度显式执行一次 `crewmoor message resend --compact "$BINDING" "$MESSAGE_FILE"`（每次执行前经 CMRA v4 `0x61` 裁决）。
- **幻觉/伪造红线**：一旦观测到任何角色出现模型幻觉或伪造迹象（例如回复末尾异常空行续写、伪造 `CM-...` 票据、虚构交接正文或未实测的回执），**立即停派并按原请求消息 ID 执行只读 `crewmoor message query` 核账**；自动或手动上下文压缩绝不替代事实核验。

### 上下文情况报告与调度受控换班（#73）

工作角色（`dev`/`audit`/`release` 等）在正常业务交接时复用既有完成报告，**在正文末尾附一段简短、有来源的本会话上下文情况**，不为换班额外生成长历史摘要或重读全量历史：

- **严格区分口径**：明确标注来源文件/接口，分开写明「单次请求用量」「累计 token」「当前上下文占用」「容量上限／占用比例」，严禁混用。`crewmoor team status --json` / `--compact` 提供零写入、零目录枚举、有界尾读（1 MiB）的只读 `context` 字段（`scope: "single_step_native_request_fields_only"`）及 `latest_native_event.fully_idle` 三态（`true`/`false`/`null`，`--compact` 展示 `event=Stop(native-hook,fully_idle=...)`）：仅对 Antigravity 按确定性单路径 `<appDataDir>/brain/<native_session>/.system_generated/logs/transcript.jsonl`（拒绝目录段与目标文件的符号链接及 FIFO 等非普通文件，安全降级为 `unknown` 不置 `incomplete`）尾读最新完整 `PLANNER_RESPONSE`（`--compact` 标为 `ctx=step(...)`）与最新 `SYSTEM/CHECKPOINT`（若最新完整 `PLANNER_RESPONSE` 缺 token 字段则报 `unknown`，若 `CHECKPOINT` 晚于最新 `PLANNER_RESPONSE` 则输出 `compacted_awaiting_request` / `ctx=compacted(<status>,awaiting_request)`，绝不回退沿用压缩前或更早的旧 token 读数）；Codex/Claude/OpenCode 因不在反馈日志落 `transcript_path` 且严禁 `read_dir` 目录枚举，统一诚实报 `unknown`（`ctx=unknown`）；缺失、不可读或超出有界尾读窗口同样报 `unknown`，仅代表单步原生请求字段，不声称当前占用比例或通用安全线。
- **缺项必须写 `未知`**：没有正式可读入口、字段缺失或语义不可确认时直接写 `未知`（`unknown`），严禁模型估算数字、抓终端画面或扫描全量历史凑数。
- **各客户端实际安装版本核查口径**（基线核查：`codex-cli 0.179.0`、`2.1.351 (Claude Code)`、`agy 1.6.0`、`opencode v2.6.1`）：
  - **Codex (`codex-cli 0.179.0`)**：从本会话原生记录 `~/.codex/sessions/<YYYY>/<MM>/<DD>/rollout-*-<session_id>.jsonl` 读取 `event_msg(token_count).payload.info.model_context_window`（容量上限；注意首行 `session_meta.context_window` 仅含 `window_id` 而无容量数值，不作上限口径）、`last_token_usage`（最近单次请求用量）与 `total_token_usage`（累计 token，非当前占用）；未产生 `token_count` 或 `model_context_window` 缺失时写 `未知`。原生 Hook 不含 token 字段。
  - **Claude Code (`2.1.351`)**：从本会话记录 `~/.claude/projects/<project>/<session_id>.jsonl`（严禁读 `memory/`）读取 `assistant.message.usage`（最近单次请求用量：`input_tokens` + `cache_creation_input_tokens` + `cache_read_input_tokens` + `output_tokens`）与 `cost-state.modelUsage`（按模型累计 token）；原生会话日志与标准 Hook 未提供模型容量上限与占用比例，须明确写 `容量上限/占用比例：未知`。
  - **Antigravity CLI (`agy 1.6.0`)**：从本会话日志 `<appDataDir>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl` 读取最新 `PLANNER_RESPONSE` 的 `input_tokens` / `cache_read_tokens` / `output_tokens`（单步请求用量）；`agy usage` 为账号配额、`agy conversations list` 为磁盘体积、`agy models` 无上下文窗口列，故 `容量上限/占用比例` 须明确写 `未知`。
  - **OpenCode v2 (`opencode v2.6.1`)**：`opencode stats` 仅为项目/历史汇总统计而非当前会话上下文；仅当从本次自有的私有本地 API（`/api/session/<id>`）直接观测到明确语义的用量与上限字段时才引用，否则写 `未知`（严禁枚举或读取用户既有 session）。

**调度换班边界与最短受控调用链**：

1. `dispatcher` 仅在收到 worker 明确业务交接、准备分配下一项工作时决定继续原会话或换班。`Stop` 事件本身绝不触发换班；不硬编码 80k/120k 等自动阈值；换班前须确认无在跑工具、待处理审批或结果未明的发送，信息不足时暂不换班并报告缺项。上下文为 `未知` 不阻止调度在已确认任务边界显式换班，但不得宣称达到某阈值。
2. 受控换班仅限已配置的 **worker 角色**（显式拒绝 `dispatcher`；调度自身换班另行边界处理，不增加第二层调度）：
   ```bash
   crewmoor team rotate TEAM_DIR WORKER_ROLE [--compact|--json]
   # 经只读 team status 确认新会话原生 SessionStart / session.create 已登记后：
   crewmoor team bind TEAM_DIR WORKER_ROLE
   ```
3. `team rotate` 会复用既有 `stop` 闭环停止旧 worker（结束旧 Codex `session_store`、撤销旧 Antigravity 待领票据、关闭自有容器句柄），将旧代次运行文件（`context.json`、`launch/`、owner 绑定文件及若存在的 `binding.json`、`binding.json.receipts.jsonl`、`tool-policy*`）归档至 `roles/<worker>/rotations/<seq>/`，保留 `<feedback_registry>/instances/<old_instance>/` 历史日志不变，并按 `team.json` 原样配置（含显式 `--model`/`--effort`/cwd/guard/`initial_prompt`/`message_constraint`）启动干净新会话（绝不 `resume`/`fork` 或回灌全量历史）。
4. 换班绑定后，调度只发送短交接（含当前任务目标、必要路径与下一步）；同条消息 `── 角色约束 ──` 继续由 `team.json` 注入；已完成的构建、审计与测试不因换班重跑。若停止或新启动失败/结果不明，立即停止操作、保留原现场或新 `launch/record.json` 证据并报告已完成步骤与受影响角色，绝不盲目重试。活跃会话内意外 `/clear` 仍按第 5 节触发 `session-rejected` 停派，绝不自动收养。

## 4. Hook 通知与避免循环

Agent 状态仅以实际版本原生 hooks 提供的事实为准。未提供时报告 unknown，
不从终端内容、进程存活或容器检测猜 Agent 状态。业务完成依靠 Agent/skill 主动
回报，Stop、SessionEnd、模型轮次结束或进程退出均不等于业务完成。

已安装的用户级 callback 收集已注册实例的原生事实。`team bind` 为 worker 写入
`binding-ref.json`，仅其 `SessionEnd` 和 `session-rejected` halt 通过固定协议转交
dispatcher；所有 `Stop` 事件仅记本地 journal，不再打断调度。无需手动伪造 Hook 或
重复发送已自动转发的通知。业务汇报统一走 `crewmoor message send`。

dispatcher 没有 worker `binding-ref.json`，自己的事件保留在本地，不向不存在的
上游 Agent 转发。`team bind` 不再写入专用于自动交付的
`dispatcher-binding-ref.json`；遗留文件不会被 callback 使用，也不自动清理。
用户在 dispatcher 本人的 pane 中接收业务进展和异常说明。

Stop Hook 不查询 GitHub、不选择或交付下一项需求；通过这条 Hook 路径自动接续
的能力暂停，承接方案待 [#51](https://github.com/musutrade/crewmoor/issues/51)
讨论确定。本步不提供 watcher、后台服务或替代触发机制。业务 Agent 仍可显式使用
`issue assign/current/done/next`。worker 转发共享有限时间预算（默认 8s，可通过
`CREWMOOR_FORWARD_BUDGET_MS` 调整），超时时写入 `native-hook-unconfirmed` 并返回中性响应。

Stop/SessionEnd 是通知，没有业务动作时不回复。确需派下一项或确认一次收件时，
每条通知至多回复一次，不建立通用 ACK 循环。worker 仍须主动发送业务交接。

## 5. Session 变化

OpenCode v2 始终经 CrewMoor 内部原生 API 投递到绑定主 session A；UI 浏览 B 仍发
A，是明确采用的规则，不记 session-rejected/halt、不换 binding。Herdr 官方集成
的 agent_session 是根/归属 subtree 报告，home 可能保留旧值，不能称严格当前页面
或精确子 session 证明。core 不伪造 Herdr 标记；OSC 多 tab 汇总关联不明则 unknown。
真实 endpoint/server/instance/session 归属缺失或不符、session 不存在仍拒发；提交
不明不重发。原生 SSE 的 execution/retry/permission/form 名称及数据保持原样记入本地 journal，
仅需介入的 `permission.*` / `form.*` 转发给调度，断连缺口不重放，不伪造 Stop/SessionStart。详见 [OpenCode 契约](../../docs/opencode.md)。
OpenCode 使用调用者原生 OPENCODE_DB（含 unset）保留既有认证；私有 API/lease
不等于独占 DB。只操作本次 session.create 返回的新 session/owned cwd，不枚举或
读取用户既有 session/history/memory，不导入/复制凭据，不删除原生 DB 或改 provider。
以下 Hook 会话变化约定继续用于 Codex、Claude 和 Antigravity。

实例标记、Agent 类型和不可变原生 session 关联事件；cwd 只辅助首次未知 session
的主 SessionStart，后续切换目录不等于换会话。无实例标记、不存在的实例或错误
Agent 类型不进入日志；已关联且 Agent 匹配的拒收输入可留下固定类别的
`hook-rejected` 事实，不因此建立会话、转发或 halt。

重启、重新登录或 `/clear` 等操作使原生 session 改变时，`feedback show` 中的
`session-rejected` 保留新旧 session，原关联和 binding 不被替换。涉及该角色的
普通 bind/send 均拒绝。worker 的 halt 通知只对未变化的 dispatcher 使用受限
通知路径；dispatcher 自身变化时不承诺上游通知，用户直接查看其事实。

dispatcher 停止向受影响角色派工，向用户一次说明角色、新旧 session 和拒收事实。
不自动恢复、rebind、重启或收养新会话，等待用户决定。不要给已 halt 的 worker
再发送确认消息。已明确授权的独立验收资源按其测试计划清理，不影响真实团队。

```text
crewmoor feedback show REGISTRY INSTANCE --summary
crewmoor team status TEAM_DIR --compact
crewmoor message query --compact -- BINDING MESSAGE_ID
crewmoor team stop TEAM_DIR
```

只结束当前任务明确拥有、返回身份仍匹配的资源；保留现有容器服务和用户资源。
`feedback show` / `team status` / `message query` 是零写入只读诊断入口，不是轮询调度机制。

### 只读排障诊断对照与进程变更人工恢复（#26 / #62）

排障坚持**零自动重试、零自动恢复、零静默修改既有 record 或 binding**：

| 场景 | 只读诊断命令 | 关键事实与边界 | 人工决策步骤 |
| --- | --- | --- | --- |
| Agent 长时间无响应、Hooks 无状态输出或 `team compact` 被拒 | `crewmoor team status TEAM_DIR --compact`、`crewmoor escalation list TEAM_DIR --pending --compact`、`crewmoor feedback show REGISTRY INSTANCE --summary` | 查看 `liveness`（已过时长、`reply_to` 状态、`reply_by_overdue` 纯时钟事实、待审升级数）、最后原生事件及 `Stop.fully_idle` 三态（`true`/`false`/`null`）、Antigravity 待领票据与零枚举只读有界尾读 `context`；保持 `agent_state: unknown`，严禁抓终端画面或按时钟/进程存活猜状态 | 区分未启动、待审批、运行中、升级队列未确认或静默异常；观测到幻觉/伪造迹象时立即停派并用 `crewmoor message query` 按原请求 ID 核账（压缩绝不替代核验）；仅在用户/调度确认后人工介入 |
| `message send` 返回 `unconfirmed` | `crewmoor message query --compact -- BINDING MESSAGE_ID`、`crewmoor escalation list TEAM_DIR --pending --compact` | 核对同一绑定下的投递回执（`channel_accepted`/`unconfirmed`/`ticket_revoked`/`rejected_before_submit`/`no_record`）、反向关联回复及自动追加的待审升级；`business_completion` 恒为 `unknown` | **严禁自动重发**；`at_most_once` 通道保持人工核实；`receiver_dedup` 通道确认无冲突且未在接收端账本接纳时可显式执行一次 CMRA 门控的 `crewmoor message resend`；Antigravity 孤儿 `.pending` 票据满足窗口与空闲条件时可显式执行 `crewmoor message reconcile` 原子撤票 |
| `team bind` 失败或 session 不匹配 | `crewmoor team status TEAM_DIR --json`、`crewmoor feedback show REGISTRY INSTANCE --summary` | 区分尚未注册原生 session、`binding` `partial`/`conflict`、原生 `session-rejected` 停派（`halt.status=halted`）与显式 `feedback report` 拒收 | 未注册时等待原生事件后再手动 `bind`；发生 `session-rejected` 立即停派并报告，不自动 `rebind` 或收养 |
| core 终端状态与 record 不一致 / `process changed; refusing operation`（#62）/ 已完成日志行损坏（#61） | `crewmoor team status TEAM_DIR --json`、`crewmoor feedback show REGISTRY INSTANCE --summary`、只读核对 `record.json`/`binding.json` 与进程身份 | `#62` 核查报错中的角色/组件与 `expected(pid, start_ticks, dev:ino, exe)` vs `actual(...)`（含旧绑定缺 `dev:ino` 遇包替换 `(deleted)`，或进程/二进制确已变更）；`#61` 核对 `corrupt_line` | 保留原 `binding.json` 与日志，**严禁静默 `rebind` 或自动重发**；日志损坏显式执行 `crewmoor feedback repair REGISTRY INSTANCE`；进程/终端变更由用户或调度在确认边界选择 worker 受控换班（`crewmoor team rotate` + `team bind`）或 `crewmoor team stop` 后换新团队目录重启 |

> 注意：`crewmoor inspect` **不是零写入只读命令**——它会加锁并改写 `launch/record.json`（成功写入 `Observed`，失败可能写入 `UnknownOutcome` 并清除 `process_verified`，从而改动原证据并阻断后续 `team rotate`）。仅在明确授权的状态更新步骤使用，切勿在零写入只读取证阶段执行。

## 6. 本批记录与本地技能同步

使用任务 brief 中给定的绝对日期，业务记录、消息和证据写入本批目录。
不读写用户/调度 memory（包括 `~/.codex/memories/`、
`~/.claude/projects/*/memory/`），不修改 `~/.codex/.env` 或其链接目标，
保留用户认证、工具和代理设置。独立开发/审计 worktree 与 Cargo target 按任务分配。

- 批次状态统一放 `~/.local/state/crewmoor/batches/<batch>/`；brief、团队配置、决策、消息、证据及 dev/audit/release worktree 都在该批次目录下。`teams/`、`feedback/`、`target/` 保持原位。
- 仓库 `docs/` 只保留工具文档；历史 issue 验收证据移至对应批次的 `evidence/`，引用通过索引说明存放位置，不把证据重新写回仓库。
- 移动含已登记 worktree 的批次时使用 `git worktree move`，不直接 `mv`；结束后核对 worktree 登记和干净状态，不 prune/reset/clean/remove 或删除分支。

本文件是受版本审查的技能源码。发布它不会自动修改本机已安装技能。需要同步时，
先记录准确目标路径、旧哈希、已审查 source revision/新哈希和备份/恢复路径；
在该 revision 已审查并获准使用后，逐文件备份、比较、复制和核验，不创建新的
链接关系，不静默覆盖同期改动，不引入安装框架或修改其他 Agent 配置。
