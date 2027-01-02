# Platform-Agnostic Operator Escalation Sink, Liveness Metadata & Safe Resend (Issue #155)

This document specifies CrewMoor's Phase 3 platform-agnostic primitives (`#146` / `#155`):

1. **Operator Escalation Queue (`escalations.jsonl`) & One-Shot External Command Sink**
2. **Poll-Free Liveness Metadata (`reply_by` / `sla_hint`)**
3. **Verifiable Receiver-Side `(binding_id, message_id)` Idempotency Ledger & CMRA-Gated Explicit Resend**

All three strictly obey CrewMoor's invariants: zero background daemon, zero polling loops,
zero automatic retries/rebinds/recovery, and zero Agent state guessing (`agent_state: "unknown"`).

---

## 1. Operator Escalation Queue (`escalations.jsonl`)

Each team directory stores an append-only queue at `TEAM_DIR/escalations.jsonl` (mode `0600`,
protected on write by `TEAM_DIR/escalations.lock` with unterminated-tail quarantine repair).
Standalone bindings without `team_config` co-locate `escalations.jsonl` beside the binding file.

### Structured Escalation Kinds

| `kind` | Trigger |
| --- | --- |
| `session_rejected` | Worker native session changed (`session-rejected` stop-dispatch halt) |
| `unconfirmed_delivery` | `crewmoor message send` / `resend` returned `SUBMISSION_UNCONFIRMED` |
| `opencode_permission` | OpenCode v2 SSE blocking `permission.*` request (excludes `*.replied`/`*.cancelled`) |
| `opencode_form` | OpenCode v2 SSE blocking `form.*` request (excludes `*.replied`/`*.cancelled`) |
| `orca_prompt_blocked` | Orca `terminal send` refused with `agent_prompt_blocked` |
| `delivery_blocker` | Explicit operator/dispatcher manual blocker via `crewmoor escalation raise` |

### Deterministic Deduplication & Append-Only Ack

- Every escalation carries a deterministic `dedup_key` (for example `unconfirmed:<binding_id>:<message_id>` or `session_rejected:<role>:<instance>:<new_session>`).
- Raising an escalation whose `dedup_key` already has an **open (unacked)** entry is a no-op: no duplicate record is appended and any configured external sink is **not** re-fired.
- `crewmoor escalation ack` appends an `entry = "acked"` record (history is never rewritten). Once acked, a new incident with the same `dedup_key` may raise cleanly again.

### CLI Commands

```bash
# Strictly zero-write, lock-free read-only queries (`list` and `query` are aliases)
crewmoor escalation list TEAM_DIR --pending --compact
crewmoor escalation query TEAM_DIR --all --json

# Append-only explicit operator acknowledgment
crewmoor escalation ack TEAM_DIR ESCALATION_ID --actor operator --note "resolved" --compact

# Explicit manual delivery blocker escalation
crewmoor escalation raise TEAM_DIR --role dev --kind delivery_blocker --summary "manual approval needed" --compact
```

Escalations are automatically surfaced in:
- `crewmoor trace TEAM_DIR [--compact|--json] [--sanitize]` (`escalation_raised`, `escalation_acked`, `escalation_sink` events and `pending_escalations` count)
- `crewmoor team status TEAM_DIR [--compact|--json]` (`pending_escalations` on team & per-role `liveness`, plus `esc=<N>` in `--compact`)

---

## 2. Pluggable One-Shot External Command Sink (incl. Alma)

Declare an optional `[escalation_sink]` block in Schema v2 `team.toml` / `team.json`
(omitted in Schema v1 configs; v1 read compatibility is preserved unchanged):

```toml
schema_version = 2

[escalation_sink]
kind = "command"
argv = ["python3", "examples/alma-escalation-sink.py", "--platform", "telegram", "--chat", "YOUR_CHAT_ID"]
timeout_ms = 5000
```

Execution guarantees:
- **No shell interpolation**: executes `argv[0]` directly with `argv[1..]`.
- **Structured stdin**: writes one newline-terminated `EscalationRecord` JSON object to child `stdin`.
- **Bounded timeout & cleanup**: `timeout_ms` must be in `100..=30000` (default `5000`). On timeout, CrewMoor kills the child process group (`SIGKILL`) and reaps the child (`wait`).
- **No daemon, no retry, strict failure isolation**: spawn error, non-zero exit, or timeout is recorded as an append-only `entry = "sink_result"` audit line and **never** fails or reverses the primary CrewMoor action.

### Alma Integration Example (Notification Sink Only, Never a `HostAdapter`)

Alma is explicitly integrated as a one-shot Escalation Sink target via `examples/alma-escalation-sink.py`
(resolving `alma` from `$ALMA_BIN`, `$PATH`, or `~/.local/bin/alma` with zero hardcoded user paths),
verified against `alma --help`:

- **Channel chat delivery**: `alma send text [--platform weixin|telegram|discord|feishu|lark|dingtalk] [--chat <id>] --file -`
- **Thread notice delivery**: `alma thread notify <thread_id> [--no-context] <text>`

Custom scripts (e.g., Bark webhooks or local desktop notifiers) follow the exact same stdin JSON contract.

---

## 3. Poll-Free Liveness Metadata (`reply_by` / `sla_hint`)

- Optional `Message` and `ReceiptRecord` fields (100% backward-compatible when omitted):
  - `reply_by`: positive UTC epoch millisecond timestamp (`u64`)
  - `sla_hint`: single-line non-control hint (1..=128 chars)
- CLI options on `crewmoor message send`:
  ```bash
  printf '%s\n' '{"id":"req-1","from":"lead","to":"dev","content":"Implement feature"}' |
    crewmoor message send --compact --reply-by-secs 900 --sla-hint "15m-dev" "$BINDING" -
  ```
- `crewmoor team status TEAM_DIR --compact` / `--json` (strictly zero-write, lock-free read-only) objectively aggregates per role:
  - `liveness.dispatch_status` (`no_dispatch` | `awaiting_reply` | `replied` | `unconfirmed` | `revoked`)
  - `liveness.elapsed_ms` (elapsed wall-clock milliseconds since latest outbound dispatch)
  - `liveness.reply_received` / `latest_reply_id` / `latest_reply_ms` (matching opposite-direction accepted `reply_to`)
  - `liveness.reply_by` / `liveness.sla_hint` / `liveness.reply_by_overdue` (`now_ms > reply_by` while unreplied — an objective wall-clock fact only, never "idle" or "stuck")
  - `feedback.latest_native_event`, `antigravity_pending_tickets`, and `liveness.pending_escalations`

---

## 4. Verifiable Receiver-Side Idempotency Ledger & Explicit Safe Resend

### Honest `CapabilityMatrix.intake_idempotency`

| HostAdapter | Codex | Claude | OpenCode v2 | Antigravity |
| --- | --- | --- | --- | --- |
| `HerdrTui` | `at_most_once` | `at_most_once` | `at_most_once` | `receiver_dedup` |
| `HerdrCore` | `at_most_once` | `at_most_once` | `at_most_once` | `receiver_dedup` |
| `Orca` (modern) | `receiver_dedup` | `receiver_dedup` | `at_most_once` | `receiver_dedup` |
| `Orca` (`old-host`) | `at_most_once` | `at_most_once` | `at_most_once` | `at_most_once` |

- **Antigravity (`agy-tickets/` + `PreInvocation`)**: `PreInvocation` Hook atomically commits `(binding_id, message_id)` in `<feedback_registry>/instances/<recipient>/intake-ledger.jsonl` before injecting `injectSteps`, guaranteeing at-most-once acceptance across duplicate tickets.
- **OpenCode v2 (`src/opencode/`)**: CrewMoor records accepted 200 `PromptReceipt` entries in `intake-ledger.jsonl` and refuses duplicate sends of already-accepted `(binding_id, message_id)`, while keeping `intake_idempotency = at_most_once` because OpenCode's native `POST /api/session/<id>/prompt` does not carry a server-side idempotency key for in-flight HTTP timeouts.
- **Orca (`--retry-request`)**: Modern Orca hosts record Orca's issued `requestId` + `incarnationId` for `(binding_id, message_id)`. If no verifiable `requestId` was returned (e.g., hard timeout before reply), resend fails closed (`DenyMissingIdempotencyKey`) and never fabricates a UUID. Legacy `old-host` downgrades to `at_most_once`.

### Explicit Operator-Only Safe Resend (`crewmoor message resend`)

```bash
crewmoor message resend --compact "$BINDING" "$MESSAGE_FILE"
```

- **NEVER auto-invoked anywhere.**
- Calls formally verified **CMRA v4 opcode `0x61`** (`decide_resend_admission_by_caps`) before any transport write.
- Deterministically refuses `at_most_once` channels, non-unconfirmed / already-accepted / already-replied messages, missing idempotency keys, payload/binding/session/incarnation conflicts, and already-accepted `(binding_id, message_id)` ledger entries.
