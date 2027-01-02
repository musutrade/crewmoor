# One message round trip in one existing Herdr instance

Issue #9 adds a message entry for one fixed dispatcher/worker pair; Issue #11 adds
the existing herdr-core socket path. Issue #155 adds optional poll-free liveness
metadata (`reply_by` / `sla_hint`), verifiable receiver-side `(binding_id, message_id)`
idempotency ledgers (`intake-ledger.jsonl`), explicit CMRA-gated `crewmoor message resend`,
and platform-agnostic operator escalations — see [escalations.md](escalations.md).
Issue #156 adds non-shared-filesystem `file://` and `ssh://` `EndpointUri` descriptors,
`(host_id, role, session_ref)` logical addressing, and the zero-daemon `crewmoor receive`
entrypoint for cross-host and heterogeneous handoffs — see [remote-endpoints.md](remote-endpoints.md). Both roles use the same local runtime socket in single-host mode.
Codex, Claude, Antigravity CLI and explicit OpenCode v2 identities are accepted,
using the existing AgentKind and Issue #4 feedback contexts. This entry does not
launch, register with Herdr, rename, move or close an Agent, pane or server.
OpenCode uses a [fixed native-session API transport](opencode.md), in both
runtimes: binding A while browsing B still delivers to A. It does not fall back
to the UI page or replace the binding. The following historical container prompt
and Hook descriptions apply to the Codex/Claude path unless stated otherwise.

For TUI, the shortest official chain is `herdr agent get PANE` to locate the existing
Agent, then `herdr agent prompt PANE TEXT`. The recipient authors a reply and
calls the same `crewmoor message send` entry in the other direction. Herdr
returns `.result.agent` with `pane_id`, `terminal_id`, `workspace_id`, Agent kind
and `agent_session` (`kind: id`, `value: NATIVE_SESSION`). A successful prompt
returns `type: agent_prompted`. These are location and transport facts.

Checked against the [official stable LLM index](https://herdr.dev/llms.txt),
[v0.9.5 Agent automation](https://raw.githubusercontent.com/herdrdev/herdr/v0.9.5/docs/next/website/src/content/docs/agent-automation.mdx),
installed `herdr --skill`, `herdr agent prompt --help`, `herdr api schema --json`
and actual `agent get`/`agent prompt` returns. That historical Issue #9 check used
CLI 0.9.5 and server 0.9.4, retaining that server. It is not a statement of the
current host version: team configuration must pin the actual installed host
(CLI/server 0.9.5 in the 2026-11-03 #40 batch). The schema describes the CLI build;
observed server responses establish supported identity and prompt fields.

## Team-owned pairs

For a team, use [team start and team bind](team-launch.md): the user works
directly in the returned dispatcher pane, and each worker has one fixed pair
binding. Reuse that binding for requests and replies; do not bind it again.
Do not register or adopt an unrelated existing session to supply an outer
dispatcher. The native prompt/send operations below describe the implementation,
not an additional business channel for team members.

The lower-level `message bind` API remains available for already owned, recorded
pairs with [feedback contexts](agent-feedback.md). It does not create or adopt
Agents. For that API, use actual returned identities and verified task ownership:

Put this configuration in a private local JSON file, with actual absolute paths,
feedback instance UUIDs and exact returned pane handles:

```json
{
  "runtime_binary": "/absolute/path/to/herdr",
  "socket": "/absolute/path/to/herdr.sock",
  "feedback_registry": "/absolute/feedback-registry",
  "team_config": "/absolute/state/teams/sample/team.json",
  "dispatcher": {"instance": "DISPATCHER_FEEDBACK_UUID", "handle": "w1:p1"},
  "worker": {"instance": "WORKER_FEEDBACK_UUID", "handle": "w1:p2"}
}
```

```text
crewmoor message bind /absolute/config.json /absolute/new-binding.json
```

Binding loads the existing contexts, requires one team and distinct roles and
panes, and checks each actual Agent kind and native session. It captures the
canonical socket path/device/inode and the returned pane/terminal/workspace
identity, following Issue #2's explicit container/handle rule. The private binding
is created once and never overwrites an existing file. This is a fixed pair,
without dynamic role discovery or a registration framework.

### Identity after Issue #15

Bind now reads the session registered by the Agent's own SessionStart Hook
(`native-session.json`), or the explicit registration session; an unregistered
role fails immediately. For TUI each peer must supply `agent_executable`; bind
locates the pane's single Agent-kind foreground process via `pane process-info`
and stores its kernel identity, re-checked before and after every send. Once a
role's Hook has recorded a rejected (changed) session, bind and send for that
role are refused and the binding is kept unchanged. Herdr's
`agent_session` is an additional check: when present it must equal the
registered session; when absent, the bound process identity is required. Saved
bindings without `native_session`/`process` remain readable. Core has no
container session field and keeps its existing terminal/process checks.
For OpenCode, the native API-created main session and private endpoint/process
identity are additionally pinned. Herdr's reported root/subtree is retained as a
source fact, not a current-page condition. A send returns the native prompt
`id/sessionID/delivery` separately from a core terminal turn; native admission
still requires an authored CrewMoor response to establish actual receipt.

## Send and actively reply

The sender/skill creates a short JSON message. IDs are caller-chosen nonempty
identifiers of up to 256 bytes; `reply_to` names the original request. Content
must be nonblank and at most 16384 UTF-8 bytes.

```json
{
  "id": "issue-9-request-001",
  "from": "dispatcher",
  "to": "worker",
  "reply_to": null,
  "content": "Read this request and actively reply through the same message entry."
}
```

Run **one** of the output modes per message (do not run both sequentially,
or the message will be submitted twice):

```text
crewmoor message send /absolute/binding.json -
crewmoor message send /absolute/binding.json /absolute/request.json
```

Use `--compact` instead of the default JSON output when a concise single-line
human receipt is preferred (`crewmoor message send --compact /absolute/binding.json -`,
or `/absolute/request.json` when sending from an authored file).

**Default `stdin` input across all roles (Issue #57).** Passing `-` as the
`MESSAGE` argument reads the exact same flat `Message` JSON directly from
`stdin` into memory — creating no message input file and no temporary file for
stdin reading or TUI CLI output capture, with no `TMPDIR` dependency — and
reuses the same `Message` schema/limits, `message::send` identity checks,
`<binding>.receipts.jsonl` receipt logging, and outcome semantics as file mode.
All team roles (`dispatcher`, `dev`, `audit`, `release`) prefer `stdin` by
default so ordinary dispatches and handoffs finish in a single command call
without an extra file-write round-trip (and read-only `audit` roles write zero
message files); use a file path when authoring long multi-line payloads or
retaining explicit draft files. (The Antigravity CLI transport still writes its
documented `<token>.pending` ticket inside `<feedback_registry>/agy-tickets/`;
that transport ticket is separate from caller-created message input files.) Raw
`stdin` input is capped at 256 KiB (sufficient for a JSON-escaped
16,384-UTF-8-byte `content` plus metadata; the business content limit remains
1..16,384 UTF-8 bytes of `content`, not 16 KiB of raw JSON). Any other
`MESSAGE` value (including `./-`) continues to be read as a file path.

Recommended pipe form (no intermediate message file or heredoc temp file;
replace role names, IDs, `reply_to` and binding path with the actual task
values):

```sh
printf '%s\n' '{"id":"reply-001","from":"dev","to":"dispatcher","reply_to":"request-001","content":"Implementation and targeted checks passed"}' |
  crewmoor message send --compact /absolute/binding.json -
```

- **Permission boundary:** not creating a message file does not automatically
  bypass tool/command approvals. Whether a restricted sender may invoke
  `crewmoor`, read the existing `binding.json`/context files, and connect to the
  team socket remains governed by its actual sandbox and approval rules; `stdin`
  only removes the need to write a feedback JSON file.
- **Outcome boundary:** `transport: accepted` / `已受理` (`ticket-queued` /
  `hook-injected`) still records native transport admission only, separate from
  dispatcher receipt and business completion. Pre-submit refusals, native
  rejections, and `message submission unconfirmed` (`结果未确认 · ...（切勿自动重发）`)
  preserve their exact semantics and never auto-resend.

**Unified readable delivery (Issue #106).** The sender still supplies the same
flat JSON file (`id`, `from`, `to`, `reply_to`, `content`), and CrewMoor still
builds the internal structured `Envelope` (`team`, `recipient_constraints`,
`feedback_view`, `message`) returned in `Receipt` (Rust API and default/`--json`
CLI output). What gets delivered to **all four Agents** (Codex, Claude,
OpenCode v2 and Antigravity CLI) across **both containers** (Herdr TUI and
Herdr App/core) is now one unified, body-first readable text payload instead of
escaped compact JSON:

**Before (legacy compact JSON):**
```text
{"team":"crewmoor","recipient_constraints":"（307字符调度员约束…）","message":{"id":"105-a1","from":"audit","to":"dispatcher","reply_to":"105-review","content":"发现两个高优先级问题。\n1. 切换主会话后仍然可以派工。\n2. Hook 写回失败仍然报告成功。"}}
```

**After (unified body-first display):**
```text
【CrewMoor】audit → dispatcher
团队 crewmoor · 消息 105-a1 · 回复 105-review

发现两个高优先级问题。
1. 切换主会话后仍然可以派工。
2. Hook 写回失败仍然报告成功。

── 角色约束 ──
（此处保留接收角色的完整约束）
```

- **Header:** uses the real team name, real role names and full message ID;
  omits `· 回复 <reply_to>` when `reply_to` is absent or null.
- **Body first:** keeps the exact original text verbatim (Chinese, raw newlines,
  quotes, backslashes, Markdown, fenced code blocks and JSON-looking examples)
  without summarizing, truncating or guessing message type from content.
- **Constraints after body:** non-empty `recipient_constraints` appear verbatim
  under `── 角色约束 ──` after the body without elevating instruction priority;
  absent/blank constraints omit that block completely.
- **Single copy:** each delivery carries one copy of the body (no duplicate
  compact JSON alongside readable text).
- **Trusted system notices (`【CrewMoor 系统通知】`):** only native system
  forwarding (`SessionEnd`, `session-rejected` halt, and OpenCode
  `permission.*`/`form.*`) constructs `FeedbackView` and renders the
  `【CrewMoor 系统通知】` layout (leading with source role, native event,
  recommended action and one compact `事实：{...}` JSON line without repeating
  `recipient_constraints`). Ordinary business content can never emit
  `【CrewMoor 系统通知】` or trigger system handling.

**Concise sender receipts & JSON compatibility.**
- Default `crewmoor message send BINDING (MESSAGE|-)` (and explicit `--json`)
  preserves the complete `Receipt` JSON on stdout so existing scripts and
  callers stay compatible.
- `crewmoor message send --compact BINDING (MESSAGE|-)` prints a single concise
  human-readable line containing both roles, the full message ID, and the exact
  transport outcome:
  - `已受理` (`accepted`) — native admission only; does not prove reading,
    execution or completion.
  - `已排队` (`ticket-queued`) — receiver busy; ticket remains pending, not
    proof of execution or completion.
  - `Hook 已注入` (`hook-injected`) — native Hook injected the message; does
    not prove reading, execution or completion.
  - `已拒绝 · <reason>` — pre-submit or Hook refusal (including corrupt
    `events.jsonl` diagnostics pointing to exact file path, line number, and
    `crewmoor feedback repair REGISTRY INSTANCE`), or explicit pre-write
    native confirmation-dialog refusal (`agent_blocked` / `blocked`) in
    `--compact` mode (stderr, non-zero exit). Default/`--json` and the Rust
    error contract continue to preserve the legacy error prefix and
    never-auto-resend guidance.
  - `结果未确认 · <reason>（切勿自动重发）` — post-submit outcome unknown,
    timeout, lost reply or post-submit verification failure (stderr, non-zero
    exit; explicitly warns never to auto-resend).

## Query delivery receipts and correlated replies (`message query`, Issue #74)

```text
crewmoor message query [--compact|--json] [--] /absolute/binding.json MESSAGE_ID
```

Use `--` before positional arguments when querying valid `-`-prefixed message
IDs (for example `crewmoor message query --compact -- /absolute/binding.json -req-74`
or `crewmoor message query -- /absolute/binding.json --json`).

Each ordinary `crewmoor message send` CLI call (file or `stdin` `-`) — and any
Rust library caller using `message::send_with_receipts` (the pathless
`message::send` API has no binding path and does not automatically write a
receipt log) — best-effort records only minimal structured metadata
(`recorded_ms`, `team`, `dispatcher_instance`, `worker_instance`, `id`, `from`,
`to`, `reply_to`, `delivery`, static `transport` or static sanitized
`failure_kind`) in a sibling `<binding>.receipts.jsonl` log under a sibling
advisory lock (`<binding>.receipts.lock`, mode `0600`) with partial-write
rollback. Message `content` and raw stderr are never written to the receipt
log. If the binding directory is read-only (for example a restricted `#57`
audit sender) or the log cannot be written, receipt logging never fails or
reverses an already-settled send; missing records simply report `no_record`.

`crewmoor message query` is strictly **read-only and side-effect-free**: it
verifies regular files before reading (never blocking on FIFOs), creates no
lock or temporary files, requires no `TMPDIR`, and never invokes `agent prompt`,
`hc send` or Hooks. It validates every completed line against strict static
`transport` and `failure_kind` allowlists (rejecting tampered or mismatched
lines with exact path, 1-based line number, and zero raw value echo) while
retaining only matching records in memory. It scopes every record to the
binding's exact `team`, `dispatcher_instance`, and `worker_instance`, and keeps
**delivery facts** and **reply facts** strictly separate:

- **Delivery fact (`delivery.status`):**
  - `channel_accepted` — native channel accepted (`accepted`, `ticket-queued`,
    or `hook-injected`; never implies reading, execution, or completion).
  - `rejected_before_submit` — proven pre-submit refusal (including `NotStarted`,
    pre-spawn `SpawnError`, pre-write `agent_blocked`/`blocked`, Core
    `status_mismatch` and Core pre-write connect/zero-byte I/O failures;
    distinct from missing records and never merged into a vague "not delivered").
  - `unconfirmed` — any post-submit failure whose outcome is unknown (timeout,
    disconnect, post-submit identity change, Core `unavailable` or other
    non-pre-write RPC errors, Antigravity post-submit recheck withdrawal or
    Hook `.refused` after trigger submission including ambiguous trigger replies;
    never auto-resend).
  - `ticket_revoked` — an unclaimed orphan Antigravity `.pending` ticket was
    safely reconciled and atomically revoked after `draft_wait` elapsed and
    native idle/no-active-`PreInvocation` verification (`failure_kind: orphan_ticket_revoked`;
    task not released, while preserving any historical `unconfirmed` receipt via
    `had_unconfirmed: true`).
  - `no_record` — no receipt log or no matching record for this ID (e.g.
    pre-#74 history or unrecorded read-only send; never inferred as success or
    failure).
  - `multiple_directions` — same ID reused across multiple distinct bound
    directions (or multiple unbound directions with no bound pair); when a
    single bound-pair direction coexists with unbound-role attempts, that unique
    bound direction sets the top-level summary while all directions are listed
    separately in `directions` without splicing direction and outcome.
  - Historical unconfirmed attempts on the same direction are always retained
    in `delivery.receipts` and surfaced via `delivery.had_unconfirmed: true`
    (and an explicit line in `--compact`) even after a later manual retry.
- **Correlated reply fact (`reply.status`):** `found`, `not_found`, or
  `ambiguous` (only when `multiple_directions` applies and at least one
  correlated reply exists; otherwise `not_found`). Only
  `channel_accepted` replies under the **same binding** whose `reply_to` equals
  the queried `MESSAGE_ID` and whose direction is strictly opposite
  (`from == orig.to`, `to == orig.from`) match; unrelated messages, wrong
  directions, unbound-role attempts, rejected reply attempts, and identical IDs
  from other teams or bindings are never mixed in. When an original delivery was
  `unconfirmed` and a matching reply arrives later, **both** facts are preserved
  (`delivery.status` remains `unconfirmed` alongside `reply.status: found`).
- **Business completion (`business_completion`):** always `unknown` (never
  inferred from delivery or replies). Corrupt completed receipt lines fail with
  the exact file path, 1-based line number, and sanitized error classification
  rather than being silently skipped; an unterminated trailing write fragment
  is excluded and flagged (`unterminated_trailing_line: true`). Non-goals: no
  auto-resend, durable task queue, cross-host protocol, or UI.

**Native UI differences & multiline safety across Agents/containers.**
- **Codex / Claude (Herdr TUI `herdr 0.9.5` & App/core `hc 0.1.23`):** CrewMoor
  passes the single rendered multiline string in one container call — one
  literal `argv` element (`herdr agent prompt`) or one JSON `terminal.send`
  payload (`hc`) — checked against Linux `MAX_ARG_STRLEN` on TUI before
  submission. Whether the container wraps the write in bracketed paste depends
  on the target terminal's live paste mode (not an unconditional atomic paste
  guarantee). Before terminal submission, CrewMoor rejects embedded NUL
  (`\u0000`) and raw bracketed-paste end sequences (`\u001b[201~`) before
  invoking the container (`nothing submitted`) because terminal transport
  cannot preserve them verbatim; ordinary newlines, Markdown, fenced code
  blocks and literal backslashes pass through unchanged.
- **OpenCode v2 (`POST /api/session/<id>/prompt`):** sends the rendered text
  directly via the bound main session's JSON HTTP API with zero terminal/PTY
  involvement.
- **Antigravity CLI (`agy 1.5.32`):** the terminal still receives only the
  single-line opaque one-shot ticket `CM-<32 hex>` so business content is never
  exposed before session verification. Per
  [Google Antigravity `PreInvocation`](https://antigravity.google/docs/hooks/#preinvocation),
  the raw terminal trigger line (`lastUserInput`) remains visible in the
  terminal (CrewMoor does not promise to hide it); once verified, `injectSteps`
  delivers the unified readable message to the model context without terminal
  paste involvement.

**Compatibility, anti-spoofing & migration for legacy compact-JSON wire consumers.**
External scripts inspecting sent payloads should read `Receipt.envelope` from
default/`--json` `crewmoor message send` stdout (unchanged schema). Automated
system-notice consumers must check the **first line** of the whole delivery
(`【CrewMoor 系统通知】` vs `【CrewMoor】`) before parsing the single trailing
compact `事实：{...}` JSON line — never merely match substrings or a `事实：`
line inside an ordinary business body — and can always verify authoritative
records via `crewmoor feedback show`. Agent prompts use the rendered text
directly without JSON unwrapping.

To answer, the recipient creates its own message with `from: worker`,
`to: dispatcher`, a new `id`, `reply_to: issue-9-request-001` and its authored
content, then invokes the same send command with that reply file. The Agent or
skill knows the shared binding/binary paths from the task instructions.
CrewMoor never generates the business answer. Callers may also use the public
Rust `message::send` function.

Before prompting, the entry checks the same socket instance and both fixed
identities. It uses literal argv, with inherited Agent/container routing markers
removed and only the bound Herdr socket selected; authentication, tool settings
and proxy configuration stay with the user. It calls `agent prompt` once,
without a lifecycle wait or automatic resend. A receipt's `transport: accepted`
means the native prompt was accepted; it does not prove receipt or completion.
The returned identity is checked again. An error or changed post-submit identity
is unconfirmed and may already have delivered input. Inspect the original
session before any deliberate retry. There is no deduplication guarantee.

This is local trusted role attribution, like the existing explicit feedback
entry; it does not authenticate which human/process authored a message. The
binding and JSON files are trusted local inputs. Herdr does not offer an
expected-session condition on prompt submission: checks narrow the identity
change window but are not atomic with delivery. No queue, recovery protocol,
cross-container routing, state forwarding (#6) or requirement intake (#8) is
introduced. Neither terminal output nor Herdr detection state is interpreted
as hooks state. Business progress and hooks retain their existing feedback
entry and semantics.

## Antigravity CLI

The binding pins the conversation registered by Antigravity's `SessionStart`
Hook. `crewmoor message send` never types the envelope: it writes a one-shot
ticket file and sends only the line `CM-<32 hex>` to the native `agy` pane or
terminal. Before the model call, the
[Antigravity `PreInvocation` Hook](https://antigravity.google/docs/hooks#preinvocation)
claims the ticket and returns the envelope as a native injected user message.

**Ticket files.** Tickets live in `<feedback_registry>/agy-tickets/` (mode
`0700`), the registry both the sender and the Hook already receive explicitly,
so a sender in a command sandbox with a private `/tmp` still shares them with
the host `agy`. Each send creates `<token>.pending` (mode `0600`) with
`sender_instance`, `recipient_instance`, `expected_conversation_id`,
`message_id`, `envelope`, `created_ms` and `expires_ms` (24 hours, aligned with
ticket retention), plus a short-lived `<token>.sock`
the Hook connects to only to wake the sender. When the registry path is too
long for a Unix socket address, the socket is reached through the open
directory descriptor under `/proc/self/fd`.

**Claim.** Every root `PreInvocation` (including when the first input of a
resumed conversation is a ticket batch) checks the actual `conversationId`
against the bound session. A root session change keeps the original binding,
records `session-rejected`, immediately blocks bidirectional normal sends, and
for a bound worker forwards one halt notification to an unchanged dispatcher
within the shared forwarding deadline (dispatcher rejections stay local).
Subagent events never halt the root session and never claim root tickets.

For a ticket batch, the Hook checks the role's instance marker, the actual
`conversationId` against `expected_conversation_id`, the expiry, and that the
role's Hook never reported a changed session (`session-rejected`). Only then
does it atomically rename `<token>.pending` to `<token>.claimed`; a ticket is
released at most once. Antigravity may coalesce queued inputs into one
`last_user_input` such as `CM-a\nCM-b`: when every non-empty line is a ticket,
the input is a ticket batch. Live tickets are claimed in order and written
together as `injectSteps:[{userMessage:env1},{userMessage:env2}]`. Only after
the response is written and flushed to stdout does the Hook rename each
`<token>.claimed` to `<token>.injected` and record the turn start. If writing or
flushing stdout fails (for example `/dev/full`), the Hook renames claimed tickets
to `<token>.failed` (leaving `<token>.claimed` if interrupted mid-write), wakes
the sender without recording a turn start, and exits non-zero; the sender
reports `message submission unconfirmed` and never resends automatically.

A different instance or conversation, or a rejected session, refuses live
tickets in the batch (`<token>.refused`), remembers that terminated batch for
non-subagent root calls, and returns `terminationBehavior: "terminate"` without
recording a turn start. A batch whose tickets are all expired, revoked, refused
or unknown terminates once and records that batch so subsequent non-user wakeups
(such as background task completion `<SYSTEM_MESSAGE>` turns or follow-up
`invocationNum > 0` model calls while `lastUserInput` still holds the stale
ticket — including on an already-halted session) pass through `{}` without
injecting any body and without re-terminating in a loop. Ordinary prompts and
newly injected tickets clear that record. A ticket batch never falls through to
the model on its initial turn.

**Outcome.** Trigger failures are classified by phase. If submission fails
before any trigger bytes are written or before the TUI CLI child is spawned
(including `NotStarted` budget exhaustion, pre-send `terminal.get`/verification/guard
failures, Core socket connect or 0-byte write errors, and TUI `SpawnError`) or
the container returns an explicit proven pre-write refusal (`herdr-core` valid
JSON-RPC `"error"` with `data.kind` in `blocked` / `agent_blocked` /
`status_mismatch` and no `result`, or TUI pre-write native refusal
`agent_blocked`/`blocked`), the sender atomically revokes `<token>.pending` and
reports `task not released` (`NotStarted` is returned unchanged). If submission
becomes ambiguous after request bytes were written or after the TUI CLI child
was spawned (including `herdr-core` non-pre-write RPC errors such as
`unavailable`, `terminal.send` partial write error, read timeout/`WouldBlock`/`os error 11`,
EOF, malformed JSON, invalid RPC envelope including `error: null` or both
`result` and `error`, or missing `turn`; TUI `agent prompt` timeout, stdout
read/decode failure, non-pre-write-refusal errors such as `unknown`,
non-`agent_prompted` replies, or post-`agent_prompted` verification failure),
the sender **never** revokes `<token>.pending`: it still waits up to
`claim_window` (`0s` when a `Bounded` forward budget is already spent),
converges to `hook-injected` if the Hook confirms `.injected` in time, or keeps
`<token>.pending` claimable until `expires_ms` (or `team stop` revocation) so
a late delivery after `draft_wait` can still be claimed by `PreInvocation`, and
reports `message submission unconfirmed: ...; do not automatically resend`
(`--compact`: `结果未确认 · ...（切勿自动重发）`).

**Core `terminal.send` timeout alignment & explicit read-timeout errors (Issue #135).**
On `runtime = "core"`, `hc 0.1.23` `terminal.send` may hold delivery for up to
`draft_wait` (default 60 s in `~/.config/herdr-core/config.toml`; any finite
duration supported by `hc` is honored without truncating long valid configs)
plus ~3 s of quiet and `SendResult.started` observation, and cancels a queued
send if the client disconnects early. Ordinary CLI sends (`Native`) therefore
give `core` `terminal.send` a read budget of `max(60 s, configured draft_wait) + 15 s`
(at least 75 s by default; overridable in milliseconds via
`CREWMOOR_CORE_SEND_TIMEOUT_MS`), while fast `server.status`/`terminal.get`
calls keep 10 s and Hook forwards (`Bounded`) keep their 8 s default shared
budget unchanged. `herdr-core/config.toml` is read safely as a regular file up
to 4 MiB; if an existing config file is non-regular, unreadable, exceeds that
safety limit, or contains invalid TOML / invalid `draft_wait`, senders
(`message send`, including Antigravity without leaving orphan `.pending`
tickets, and `team::prompt` deferred `initial_prompt`) fail closed before
submission unless `CREWMOOR_CORE_SEND_TIMEOUT_MS` is explicitly set, while
`reconcile` always fails closed and requires a readable, valid
`herdr-core/config.toml` to confirm the `draft_wait` window. If a `herdr-core` RPC read still hits `WouldBlock`
or `TimedOut` (Linux `SO_RCVTIMEO` `EAGAIN` / `os error 11`), or its wall
deadline expires across `EINTR` retries, CrewMoor maps it to an explicit
`TimedOut` error (`core RPC <method> timed out after <N>s waiting for response`,
classified as `failure_kind: timeout` in `.receipts.jsonl`) while preserving
`PostWriteError` / `message submission unconfirmed` semantics so `.pending`
tickets are never prematurely revoked.

**Safe orphan `.pending` ticket reconciliation (`message reconcile`, Issue #135).**

```text
crewmoor message reconcile [--compact|--json] [--] /absolute/binding.json MESSAGE_ID
```

When an unconfirmed `message send` leaves an unclaimed orphan `.pending`
Antigravity ticket (for example after `herdr-core` cancelled delivery), you can
reconcile and revoke that single ticket without `team rotate` or `team stop`.
Every check before the single atomic `remove_file(<token>.pending)` is
read-only: `reconcile` requires a unique matching `.pending` ticket for
`MESSAGE_ID` whose recorded `(sender_instance, recipient_instance)` pair proves
it belongs to this exact `BINDING` (rejecting tickets owned by other bindings
sharing the same dispatcher/registry as well as legacy tickets lacking
`sender_instance` provenance), verifies that the `draft_wait` window has
elapsed (`max(60 s, configured draft_wait) + 5 s`, at least 65 s on Core; 15 s
on TUI), confirms unchanged socket, core instance, terminal/process identity
and native session, verifies the bound receiver is native-reported `idle` or
`done` (not `working`, `blocked`, or unknown) with no in-flight `PreInvocation`
(`agy-invocation.json` newer than latest idle `Stop` or foreign conversation),
and then atomically unlinks `.pending` before recording `revoked_ms`. If a Hook
claims the ticket first, `reconcile` detects the concurrent settlement and
reports an error without claiming revocation (`at-most-once` preserved). After
atomic revocation, it records a `ticket_revoked` (`orphan_ticket_revoked`)
audit fact in `<binding>.receipts.jsonl` (preserving historical `unconfirmed`
receipts and honestly reporting `receipt_recorded` if the binding directory is
read-only).

After a confirmed trigger submission, the sender waits for the Hook
settlement (up to 10 s for `message send`; up to 6 s for a Hook forward from
`SessionStart`, `Stop`, `SessionEnd` or `PreInvocation`, capped by the remaining
8 s default shared forwarding deadline so recheck, revocation, unconfirmed notes
and the native JSON response finish inside the 10 s outer Hook timeout). If the
ticket is not yet settled when the wait ends, the sender rechecks the receiver's
socket, unchanged session, container identity and process, and asks whether a
native report shows the receiver `working`; only that may keep an unclaimed
ticket, and it is never a delivery result. Recheck or query failures never fall
back to a stale `working` flag: the sender revokes any unclaimed ticket (or
reports an exact concurrent claim/unconfirmed state) and never resends.

App/core uses `terminal.get` `reported: true` with `status.state` (native OSC
7501). In the TUI, Herdr's `agent_status` counts only when the same `agent get`
reports `screen_detection_skipped: true`; Herdr's Antigravity integration
reports no state, so otherwise it is screen detection and is ignored. CrewMoor
then uses the receiver's own Hooks: every non-halted `PreInvocation` that lets a
turn run (an ordinary prompt or a flushed injection) atomically writes
`instances/<instance>/agy-invocation.json` (`conversation_id`, `received_ms`).
The receiver is `working` when that invocation belongs to the bound conversation
and is newer than the latest completed `Stop` its Hook recorded for it. Only an
explicit `fullyIdle: false` keeps the previous turn `working`; `fullyIdle: true`
(including continuation turns with `executionNum = 1, fullyIdle = true,
continuationActive = true`) or a `Stop` missing `fullyIdle` ends the prior
working state so unclaimed tickets are revoked unless other native working
evidence exists. A terminated invocation runs no turn and writes nothing.
Missing facts mean unknown, which revokes.

| Result | Meaning |
| --- | --- |
| `transport: hook-injected` | The matching Hook claimed the ticket, wrote and flushed `injectSteps`, and confirmed `.injected`. |
| `transport: ticket-queued` | A native report showed the receiver `working` and `<token>.pending` still exists and has not expired. Under Antigravity CLI 1.5.32 `queuedMessages` settings ([CLI settings reference](https://antigravity.google/docs/cli/reference/#configuration-keys-settingsjson)), `"queue"` (default) holds the follow-up line until the current turn ends, whereas `"send-immediately"` may insert it at an in-turn step boundary (which can claim the ticket mid-turn — returning `hook-injected` if within the wait window, or claiming after `ticket-queued` at the next step boundary, while later `invocationNum > 0` callbacks pass through once settled). The ticket stays claimable until `expires_ms`, then can never be released. |
| error `... task not released` | No native report showed the receiver `working` and nothing claimed the ticket in the window, the ticket was revoked or expired before queuing, the receiver identity/session changed, or submission failed before any trigger bytes were written / before the TUI CLI spawned / returned an explicit refusal (valid `herdr-core` JSON-RPC `"error"` with no `result`, or TUI `agent_blocked`/`blocked`). The sender atomically removed `<token>.pending` (or confirmed it was already gone), so a later Hook can only terminate. |
| error `... different instance or conversation` | The Hook refused the ticket (`.refused`); the binding is retained. |
| error `message submission unconfirmed: ...` | Trigger submission became ambiguous after request bytes were written or the TUI CLI spawned (e.g. `herdr-core` `terminal.send` read timeout / `WouldBlock` / EOF / malformed JSON / invalid RPC envelope such as `error: null` or both `result` and `error` / missing `turn`, or TUI `agent prompt` timeout / stdout decode failure / `unknown` failure / non-`agent_prompted` reply / post-`agent_prompted` verification failure) and the Hook did not settle within the wait window — `<token>.pending` stays claimable until `expires_ms` (or `team stop`) so a late terminal delivery can still be claimed by `PreInvocation`; or the Hook claimed the ticket (`.claimed`/`.failed`) without confirmed write+flush; or pending ticket verification/revocation failed due to I/O or parse errors. Do not automatically resend (`--compact` renders `结果未确认 · ...（切勿自动重发）`). |

If the Hook confirms injection during revocation, the injection wins and the
result is `hook-injected`; if it claimed the ticket without confirmed write+flush,
the result is `message submission unconfirmed`. A Hook forward (`SessionEnd` or
`session-rejected` halt) accepts `ticket-queued` like any other delivery.
`team stop` withdraws the role's unclaimed tickets through
`antigravity::revoke_instance`, which distinguishes other instances' tickets,
concurrently claimed/revoked tickets (`NotFound`), and actual I/O/parse/delete
failures; when revocation is incomplete `team stop` reports the failure while
still stopping the role's owned container resource and remaining roles. Settled
ticket files are removed opportunistically after one day. Actual processing and
task completion still come from an authored reply or report. Role context
compaction (`crewmoor team compact TEAM_DIR ROLE`, see
[team launch](team-launch.md#role-context-compaction-team-compact)) refuses to
run while any unclaimed `.pending` ticket exists for that instance, leaves the
fixed `binding.json` and `conversationId` intact, and never treats `accepted` as
proof that compaction finished. For App/core the CLI requires a native OSC 7501
`idle`, `working`, or `done` report and uses `terminal.send` with `force: false`.
For `idle` or `working` it also passes the exact native `if` condition. The core
refuses a permission dialog it reports as `blocked`. CrewMoor never resends
automatically.

## Recipient constraints in the same submission

Configure `message_constraint` on any team role independently of `initial_prompt`:

```toml
[[roles]]
role = "builder"
# Other required role fields as usual.
message_constraint = """Use the task's agreed verification scope.
Report the checks you actually ran."""
```

`team generate` preserves the user text; `team start` saves it in the running
`TEAM_DIR/team.json`, without passing it to startup argv. That running JSON file
is the only effective source for messages. Editing the original TOML template
does not update an existing team.

The caller still supplies only the original business Message:
`id`, `from`, `to`, `reply_to`, `content`. The public Rust entry, CLI and existing
transports build one Envelope, reading the current configuration once before
native submission and selecting the **bound receiving role**:

```json
{
  "team": "sample",
  "recipient_constraints": "User-configured builder text",
  "message": {"id":"task-1","from":"lead","to":"builder","reply_to":null,"content":"Business original"}
}
```

Both lead → builder and builder → lead use the receiver's own text. There are no
hardcoded role names or new routes. Nonblank text is kept verbatim, including
Chinese, newlines, quotes, backslashes and JSON-looking strings. Missing, empty
or all-whitespace values produce an empty `recipient_constraints` string:
`Envelope` omits the field in serialized JSON (`skip_serializing_if = "String::is_empty"`),
and the rendered delivery omits the `── 角色约束 ──` block completely. No default
rules are generated. The caller cannot set this field in `Message`. Strict
`Receipt.envelope` JSON consumers must accept optional `recipient_constraints`
and `feedback_view` alongside `team` and `message`; do not reinterpret ordinary
content as JSON or system notices.

The business Message stays unchanged and is submitted **once**, together with
its constraints. The independent B generation, second send, mode switches and
partial-success receipt have been removed. The receipt contains the single
`envelope`, `transport` and applicable native receipt. `accepted` is native
admission, not proof of reading, execution or compliance. Failed/unconfirmed
submissions keep the existing semantics and are never automatically retried.
This field is ordinary prompt data, not a system message or a Hook rule.

Startup `initial_prompt` remains a once-only startup input (native launch argument, or deferred single submission for Antigravity `team start`). It is never
replayed by bind, update or send. First and later messages use the same rules.
Native system forwarding (`SessionEnd`, halt, OpenCode `permission.*`/`form.*`)
attaches structured `feedback_view` to the internal `Envelope` (`Receipt.envelope`),
renders the `【CrewMoor 系统通知】` text with one trailing compact `事实：{...}`
JSON line, and omits `recipient_constraints`.

### Existing binding source

New `team bind` bindings record `config.team_config` as the explicit absolute
`TEAM_DIR/team.json`. Direct `message bind` callers supply that field in their
configuration. A pre-#71 binding remains readable, but cannot send until its
source is explicitly supplied:

```text
crewmoor message source /absolute/existing-binding.json /absolute/TEAM_DIR
```

This one-time operation validates the source against the fixed pair and atomically
adds only the source to the existing binding, preserving its sessions, native
identities, routing and any legacy `worker_constraint` text. That old snapshot is
retained as data only and never determines a new envelope. No Agent restart or
native rebind is needed. A missing source produces instructions for this command;
missing/unreadable/malformed configuration, mismatched team or absent/ambiguous
bound roles fail before submission, with no fallback to an empty constraint or
snapshot and no background recovery.

### Save corrected text safely

Place the authorized text in a UTF-8 file (an empty file clears the constraint),
then use the minimal update command:

```text
crewmoor team constraint /absolute/TEAM_DIR builder /absolute/new-text.txt
```

The equivalent library call is `team::update_constraint(team_dir, role, text)`.
It parses the running document against the team schema, checks the role and
constraint length, changes only that role's field, stages a private file in the
same directory and atomically renames it over `team.json`, reusing the existing
atomic replacement helper. Unrelated fields are retained. Do not truncate-write
the live document. This changes only message text, with no changes to sessions,
launch arguments, routing or Hook rules. Coordinate multiple writers: concurrent
saves are last-writer-wins and do not merge edits.

A concurrent send sees a complete old or new configuration; a send starting its
read after a successful save sees the new value. Previously sent messages and
active work are not modified, and no corrective message is sent automatically.
There is no watcher, cache or rebind.

Content and each nonblank constraint retain their separate 16384 UTF-8 byte
limits. The final rendered TUI argument is also checked against Linux's
`MAX_ARG_STRLEN` (`PAGE_SIZE * 32`, including NUL): ordinary bodies and
constraints are no longer JSON-escaped, while combined rendered text (and
escaped `事实：{...}` JSON on system notices) is still validated before TUI
submission. Oversize text fails before native submission, with no truncation,
splitting or discarded constraints. Core uses its existing socket JSON
transport and OpenCode its fixed session API; neither passes this text as a
CLI argument. Team configuration and receipts retain the text, so keep secrets
out of it.

`tests/message.rs` covers both directions, custom roles, serialization, per-send
reads, source migration/errors, atomic saves, length boundaries and single-send
outcomes. `tests/team.rs` covers new source binding and startup isolation;
`tests/core_message.rs` and `tests/opencode_flow.rs` cover their existing protocol
paths. These are synthetic tests; real native admission, actual Agent receipt,
constraint compliance and Hook enforcement remain separate evidence.

## Evidence

**Synthetic verification scope:** `tests/message.rs`, `tests/core_message.rs`,
`tests/agy_ticket.rs`, `tests/feedback_hook_forward.rs`, `tests/opencode_flow.rs`
and `tests/team.rs` exercise the unified body-first rendering, system notice
formatting and anti-spoofing, `--compact` and default/`--json` sender receipts,
file and `stdin` (`-`) message input modes (including UTF-8 byte limits, identity
checks, and zero-file/no-`TMPDIR` operation), per-binding receipt persistence
and read-only `message query` correlation/isolation/corruption/FIFO checks,
Chinese/multiline/quotes/backslashes/code blocks/JSON-looking bodies, empty vs
long constraints, `reply_to` display, fixed identity binding, single submission
per send, and all four Agents across TUI and App/core synthetic fixtures.

**Real UI verification scope:** live terminal rendering, bracketed-paste
display inside real Codex/Claude/OpenCode/Antigravity UIs, actual native Hook
injection appearance, and operator readability are separate live acceptance
checks not proven by synthetic transport tests. The separately authorized
actual existing TUI session exchange and its exact identities/results are
recorded in [Issue #9 real acceptance](issue-evidence-index.md#issue-9).

## Existing herdr-core / App connection

App is a client of core. Issue #11 adds core message implementation, not App UI
automation. Use the same `message bind` and `message send` entries with an
explicit core configuration. Omitted `runtime` continues to mean `tui`, so
existing TUI configurations and saved bindings remain readable.

```json
{
  "runtime": "core",
  "core_id": "ACTUAL_CORE_ID",
  "core_version": "0.1.15",
  "runtime_binary": "/absolute/path/to/hc",
  "socket": "/absolute/existing/core.sock",
  "feedback_registry": "/absolute/feedback-registry",
  "dispatcher": {
    "instance": "DISPATCHER_FEEDBACK_UUID", "handle": "t1",
    "agent_executable": "/absolute/path/to/claude"
  },
  "worker": {
    "instance": "WORKER_FEEDBACK_UUID", "handle": "t2",
    "agent_executable": "/absolute/path/to/claude"
  }
}
```

The shortest native equivalent is `hc get ADDRESS`, `hc send ADDRESS TEXT`,
then `hc get ADDRESS` again. The implementation directly reuses the existing
`app::exchange` helper on the **core** socket, never an App window/control socket.
It uses native `server.status`, `terminal.get` and `terminal.send`. No runtime
CLI is executed in this branch: an unavailable socket fails without CLI
`connect_or_start`, service creation or fallback. `runtime_binary` is retained
as configuration provenance, while `server.status.version` establishes the
running core's actual version.

The installed `hc 0.1.15 --skill`, command help and `hc schema` were checked
after reading the [App's official Agent instructions](https://raw.githubusercontent.com/herdrdev/herdr-app/master/defaults/AGENTS.md),
[core entry](https://herdr.dev/core/) and
[core command reference](https://github.com/herdrdev/herdr-core/blob/master/docs/commands.md).
Version-specific source
[`4a3591aa` client.rs:230](https://github.com/herdrdev/herdr-core/blob/4a3591aa835c197f57a5d1b8e8951a75e2a79faa/crates/herdr-core/src/client.rs#L230)
and
[server.rs:129](https://github.com/herdrdev/herdr-core/blob/4a3591aa835c197f57a5d1b8e8951a75e2a79faa/crates/herdr-core/src/server.rs#L129)
confirm one newline JSON-RPC 2.0 request/reply per socket connection, with the
request id echoed. Connections start in plain mode; only `hello` with
`framed: true` upgrades to frames. An independent read-only probe confirmed
this helper against the actual default core's `server.status` and
`terminal.get`. Reusing a helper named `app` does not select an App socket.

Bind requires the configured core id/version, canonical socket device/inode,
two exact local native addresses and explicit feedback contexts. It records
each terminal's `created_ms`, launch `argv`, canonical cwd and the kernel
PID/start-time/executable-image `(st_dev, st_ino)` identity using Issue #2's
process helpers. A team binding compares the terminal argv literally with the
recorded launch argv and the process with the image recorded at launch, so a
[disk upgrade](team-launch.md#disk-upgrades-of-running-agents-and-services-78)
after start never blocks binding or sending; configurations without launch facts
keep the original check that the supplied Agent executable and context's cwd match
the actual process and terminal launch. Cross-machine addresses and aliases are rejected. Before each send,
both fixed roles, core id/version and socket are checked again; successful
submission is followed by another check. No ownership of existing resources is
granted by bind, and the message entry never stops them.

Core has **no native Agent session field**. `Terminal.identity` describes the
terminal program/version, not an Agent session. The feedback context's explicit
native session association for Codex/Claude is operator-supplied; core only verifies terminal
and kernel process facts. It cannot independently prove whether the Agent
switched conversations inside that process. A new Claude test can use its
native `--session-id` and actual Issue #4 SessionStart to establish that
association without inventing fields, hooks or semantic state.

For ordinary Codex/Claude terminal messages, `terminal.send` receives the
rendered message text as `text`, with `force: false` and `wait: false`. `if` and
`caller` are omitted: no lifecycle gate is added and native blocked-dialog
protection is retained. Unlike the CLI, this direct call does not derive a caller
from `HC_TERMINAL_ID` or a parent; there is no send/turn wait to associate.
`SendResult.turn` is preserved as `native_turn` in the receipt. For Antigravity
CLI, see [Antigravity CLI](#antigravity-cli): `terminal.send` carries only the
one-shot `CM-` ticket (passing `if: "idle"` or `if: "working"` when native OSC
7501 reports those states, and omitting `if` for `done`), validates the returned
turn without exposing `native_turn` in `Receipt`, and reports delivery as
`hook-injected` or `ticket-queued`. The optional `status`, `started` and `wait`
fields are not used to infer receipt, readiness or business completion. After any
post-submit error (including malformed response, timeout, EOF or identity
change), delivery remains unconfirmed and no resend occurs. Core errors retain
their native kind and message for diagnosis.

`tests/core_message.rs` uses a real local socket with a synthetic Rust JSON-RPC
server, plus actual owned fixture processes for the kernel identity checks.
It covers both directions, exact framing/parameters, rejected identities and
executable/session associations, unavailable endpoints, native rejection,
uncertain delivery and the public CLI. These are not real Agent exchanges.
The separately coordinated real core exchange is recorded in
[Issue #11 acceptance](issue-evidence-index.md#issue-11); current App version is
unknown and GUI observation is a separate untested path.

## Typed handoff claims, objective verification, and `crewmoor trace` (Issue #144)

`Message` accepts an optional backward-compatible `handoff` object while
preserving ordinary plain-text `Message` payloads (`handoff` omitted) and
keeping system notices strictly isolated (`feedback_view` notices never carry or
render business handoff claims):

- `kind`: `dev_handoff` | `audit_verdict` | `release_receipt`
- `repo`, `base_sha`, `head_sha`: target local git repository and commit range
- `evidence_files`: `[{ path, sha256 }]`
- `gate_checks`: `[{ name, command, scope, exit_code, log_path?, log_sha256? }]`
- `verdict`: `pass` | `fail` | `blocked`

Run deterministic local/git fact verification without any LLM judge or
auto-rejection:

```text
crewmoor message verify-handoff [--compact|--json] [--fail-on-mismatch] (MESSAGE|-)
crewmoor message send [--compact|--json] [--verify-handoff] BINDING (MESSAGE|-)
```

Verification checks commit existence and ancestry (`base_sha` ancestor of
`head_sha`), opens every declared evidence file and gate log with
`O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` (rejecting symlinks and FIFOs
without blocking) and compares SHA-256 digests, and checks CRAP/diff gate
commands and scopes against `base_sha..head_sha` (catching `--base HEAD` and
shrunk commit ranges). Results honestly report `verified`, `mismatch`, or
`unverified` with `business_completion: "unknown"`; ordinary `message send`
attaches objective verification facts to `Receipt` without auto-rejecting, while
`--verify-handoff` opts into pre-submit refusal on non-`verified` claims.

To inspect a whole team's causal history across roles and `team rotate`
generations without writing any files or acquiring locks:

```text
crewmoor trace TEAM_DIR [--compact|--json] [--sanitize]
```

`crewmoor trace` stitches `roles/<role>/binding.json.receipts.jsonl`, archived
`roles/<role>/rotations/<seq>/` generations, and
`<feedback_registry>/instances/<instance>/events.jsonl` in monotonic causal
order (`message_id -> reply_to -> native_hook -> ticket_revoked -> rotation`),
skipping symlinks/FIFOs safely with warnings and strictly preserving
`business_completion: "unknown"` and `agent_state: "unknown"`.
