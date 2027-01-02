# CrewMoor Persisted Schema Versioning & Forward-Evolution Policy

This document specifies the explicit `schema_version` field and compatibility guarantees for CrewMoor's core persisted JSON/TOML documents:

- **`Config`** (`src/config.rs`, single-role launch configuration)
- **`Team`** (`src/team/model.rs`, `team.json` / generated `team.toml`)
- **`Record`** (`src/record.rs`, `record.json` launch ownership state)
- **`message::Binding`** (`src/message/binding.rs`, `binding.json` fixed-pair message channel binding)

## 1. Current Version (`schema_version = 2`) & Strict v1 Read Compatibility

- **`CURRENT_SCHEMA_VERSION = 2`** (`crewmoor::config::CURRENT_SCHEMA_VERSION`, introduced in Issue #153 / Phase 1 of #146).
- All four persisted models declare:
  ```rust
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub schema_version: Option<u32>,
  ```
- **Nested host envelopes in Schema v2** (`src/host/spec.rs`):
  - `Config.host_spec: Option<HostConfig>` isolates Herdr TUI (`host`, `workspace_label`, `team_workspace`), Herdr Core (`app`, `app_target`, `team_project`), and Orca (`worktree`, optional `environment`) fields.
  - `Team.host_spec: Option<HostTeamConfig>` and `Role.host_placement: Option<RoleHostPlacement>` isolate Herdr TUI (`host`, `workspace_label`), Herdr Core (`app_target`, `tab_id`), and Orca (`worktree`, optional `environment`, and per-role `worktree` override) fields.
  - `Record.host_state: HostRecordState` isolates Herdr TUI (`socket_inode`, `terminal_id`, `workspace_id`, `tab_id`, `workspace_owned`), Herdr Core (`socket_inode`, `core_holders`, `app_terminal`, `project`), and Orca (`terminal_handle`, `environment`, `worktree`, `runtime_id`, `incarnation_id`, `worktree_id`, `pty_id`, `tab_id`, `execution_host_id`, `old_host`) fields.
  - `message::Binding.host_binding: HostBindingState`, `message::Config.host_spec: Option<HostMessageConfig>`, and `message::Member.host_member: HostMemberState` isolate Herdr TUI (`socket_device`, `socket_inode`, `terminal_id`, `workspace_id`, `process`), Herdr Core (`socket_device`, `socket_inode`, `core_id`, `core_version`, `core`), and Orca (`environment`, `runtime_id`, `terminal_handle`, `incarnation_id`, `worktree_id`, `pty_id`, `execution_host_id`) fields.
  - **Optional `socket` in Schema v2 (`Issue #154`)**: `message::Config.socket` is omitted when `runtime = "orca"` (Orca uses `terminalHandle` + `runtimeId` with no local Unix socket) while remaining strictly required for `runtime = "tui"` and `runtime = "core"`. Legacy v1 documents continue to reject `runtime = "orca"` fail-closed (`schema_version = 2` is required for Orca).
  - **Optional `escalation_sink` in Schema v2 (`Issue #155`)**: `Team.escalation_sink: Option<EscalationSinkConfig>` configures an optional one-shot external command escalation sink (`kind = "command"`, `argv`, bounded `timeout_ms` in `100..=30000`). Omitted on Schema v1 configs; all v1/v2 configs without `escalation_sink` remain 100% readable without migration.
  - **Additive optional `Message` / `ReceiptRecord` fields (`Issue #155`)**: optional `reply_by` / `sla_hint` liveness metadata and receipt idempotency metadata (`idempotency_key`, `payload_sha256`, `target_session`, `target_incarnation`, `orca_old_host`) use `#[serde(default, skip_serializing_if = "Option::is_none")]`, preserving 100% backward compatibility with existing `messages.jsonl` and `receipts.jsonl`.
  - **Additive optional remote endpoint & logical addressing fields (`Issue #156`)**: `message::Binding.remote: Option<RemotePeerBinding>` (Schema v2 only, rejected in v1) configures non-shared-filesystem `file://` or `ssh://` endpoints with `(host_id, role, session_ref)` logical addresses, static auth/HMAC anchor (`auth_secret` / `auth_secret_file`), and explicit `intake_idempotency`. Optional `from_host`, `to_host`, `from_session_ref`, `to_session_ref` on `Message` and `ReceiptRecord` (plus `remote_binding_id` on `ReceiptRecord`) remain optional and omitted for local single-host workflows. See [remote-endpoints.md](remote-endpoints.md).
- **Strict v1 → v2 read-adapter (`schema_version: None | Some(1)`)**:
  - Legacy `config.toml`/`config.json`, classic flat `team.toml`/`team.json`, `record.json`, and `binding.json` written with omitted `schema_version` or `schema_version = 1` are deserialized through strict `#[serde(deny_unknown_fields)]` v1 adapter structs and deterministically converted into the in-memory v2 model.
  - Unknown fields are rejected in both v1 and v2; v2-only nested fields are rejected without `schema_version = 2`, and legacy flat host fields are rejected under `schema_version = 2`.
- **Writing new files & read-only zero-mutation guarantee**:
  - Newly written `record.json` (`Record::prepare`), `binding.json` (`Binding::bind`), generated `team.toml` (`team generate`), and `team.json` (`team start`) always serialize in v2 format with `schema_version: 2`.
  - Read-only commands (`team status`, `trace`, `message query`) never mutate legacy v1 files on disk.
- **Fail-closed forward protection**:
  - Deserialization and `validate_schema_version(version, label)` reject `schema_version: 0` or any `schema_version > CURRENT_SCHEMA_VERSION` (`>= 3`) fail-closed instead of silently misinterpreting future fields or downgrading higher-version documents.

## 2. Evolution Rules

1. **Additive optional fields (stay on current version)**:
   - New optional fields MUST use `#[serde(default, skip_serializing_if = "Option::is_none")]` (or a safe boolean default) and preserve exact semantics when absent.
   - Existing files on the same major schema remain 100% readable without migration.
2. **Breaking semantic or structural changes (bump major version)**:
   - Changing required field meanings, removing fields, or changing state-machine invariants MUST increment `CURRENT_SCHEMA_VERSION`.
   - Newer CrewMoor binaries provide an explicit `#[serde(deny_unknown_fields)]` read-adapter from prior versions while older binaries fail closed on newer `schema_version` values.
   - Persisted state transitions never silently downgrade a higher `schema_version` on disk.
