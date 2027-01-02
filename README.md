# CrewMoor

A lightweight CLI for coordinating AI agents across runtimes: assign requirements, pass messages, record feedback, and track delivery.

Supports **Herdr TUI**, **Herdr App** (via herdr-core), and **Orca** (`orca-ide v1.4.329+`).

[中文说明](docs/README.zh.md)

[Antigravity CLI](docs/runtime-launch.md#antigravity-cli) supports the native terminal UI and fixed-conversation team messaging in both runtimes.

```mermaid
flowchart TD
    You["You\nrequirements / decisions"]
    D["Team-owned dispatcher agent"]
    W["Developer / Reviewer / Publisher"]
    You -->|"type in dispatcher pane"| D
    D -->|"message send"| W
    W -->|"message send / Hook notice"| D
    D -->|"progress / decisions"| You
```

## Runtime support

| Runtime | Status |
|---|---|
| Herdr TUI | Supported |
| Herdr App (herdr-core) | Supported |
| Orca (`orca-ide v1.4.329+`) | Supported |

A team runs in one runtime instance. Different teams may use different runtimes.

The user works directly in the dispatcher pane created by `team start`. That
dispatcher assigns work and reports results through the fixed worker bindings;
there is one dispatch layer. The launcher hands over the returned team directory
and dispatcher location, then leaves ongoing coordination to that dispatcher.
Existing sessions are not imported into this workflow.

## Subcommands

| Command | Responsibility |
|---|---|
| `crewmoor team` | Generate factual config, start/stop a team, bind workers, inspect read-only `status`, `rotate`, `compact`, `constraint`, `allow-rule`, `rename-tabs` |
| `crewmoor message` | Bind pairs, `send` (file or `-` stdin, optional `--verify-handoff`), explicit CMRA-gated `resend`, read-only `query` receipts, `reconcile` orphan Antigravity tickets, objective `verify-handoff`, attach `source` |
| `crewmoor receive` | Zero-daemon single-shot remote intake over stdin/stdout for `file://` and `ssh://` cross-host / heterogeneous endpoints (see [docs/remote-endpoints.md](docs/remote-endpoints.md)) |
| `crewmoor escalation` | Platform-agnostic operator escalation queue (`list`/`query`/`ack`/`raise`) and one-shot external command sink |
| `crewmoor trace` | Zero-write, lock-free, FIFO-safe causal timeline across all roles, `receipts.jsonl`, `events.jsonl`, and `rotations/` (`--compact`, `--json`, `--sanitize`) |
| `crewmoor project` | Validate versioned `.crewmoor/project.json` repository workflow contracts (`validate PATH [--json]`) |
| `crewmoor batch` | Atomic `prepare` (isolated per-worktree git excludes + automatic rollback), zero-write `check`, and guarded `disband` |
| `crewmoor trust-check` | Cross-component SHA-256, fd-inode, and protocol trust handshake across `crewmoor`, `tool-rule-hook`, and `crewmoor-rattle-authority` |
| `crewmoor feedback` | Register instances, ingest `hook` events, inspect `show` / `show --summary`, `repair` journals, write local `report`, manage `hooks` |
| `crewmoor issue` | Assign a GitHub Issue, check completion, fetch next |
| `crewmoor app-target` | Generate an `app-target.toml` from a running herdr-core |
| `crewmoor tool-policy` | Verify trusted role `tool-rule-hook` context |

## Quick start

> **Prerequisites**: `gh` (authenticated) for manual GitHub issue commands, plus one of:
> - **Herdr TUI**: `herdr` running
> - **Herdr App**: `hc` (herdr-core) running and connected to Herdr App; an `app-target.toml` pointing at the live socket
> - **Orca**: `orca-ide` (`v1.4.329+`) running (local or paired via `--environment`) with a registered worktree selector

### 1. Install

```bash
cargo install --path . --bin crewmoor
```

### 2. Register the Hook callback

```bash
crewmoor feedback hooks plan claude install REGISTRY BINARY PLAN_DIR
crewmoor feedback hooks apply PLAN_DIR
```

Repeat for each Agent kind used (`claude`, `codex` or `antigravity`), preserving existing
handlers and completing any native Hook review. Only registered task instances
are collected; worker `SessionEnd` and session-rejection halt forwarding starts after `team bind` (`Stop` stays in the local journal).
See [Hook installation](docs/agent-feedback.md) and the versioned
[crewmoor-team-flow skill](skills/crewmoor-team-flow/SKILL.md).

### 3. Start a team

**Herdr TUI** (`runtime = "tui"`, team config includes `host`):

```bash
crewmoor team generate /absolute/team-template.toml --output /absolute/team.toml
crewmoor team start /absolute/team.toml /absolute/state
# Use the returned team_dir; bind one worker or all unbound workers at once.
crewmoor team bind /absolute/state/teams/sample-team worker
crewmoor team bind /absolute/state/teams/sample-team --all
# Add an exact targeted allow-list entry for a guarded role (optional scoped audit/expiry/rotate convergence):
TOOL_RULE_HOOK_EXECUTABLE=/absolute/bin/tool-rule-hook crewmoor team allow-rule /absolute/state/teams/sample-team worker --reason "targeted check" --for-message req-001 --until-rotate -- cargo test --locked --test team
# Validate repository contract, manage atomic batches, and verify cross-component trust anchors:
crewmoor project validate /absolute/repo/.crewmoor/project.json --json
crewmoor batch prepare /absolute/batch-spec.json --json
crewmoor batch check /absolute/batch-dir --json
crewmoor batch disband /absolute/batch-dir --json
crewmoor trust-check --compact
# Zero-write read-only team status snapshot:
crewmoor team status /absolute/state/teams/sample-team --compact
# Rotate one worker to a fresh session (preserving history) or compact an idle role:
crewmoor team rotate /absolute/state/teams/sample-team worker --compact
crewmoor team compact /absolute/state/teams/sample-team worker
```

**Herdr App / herdr-core** (`runtime = "core"`, team config includes `app_target`):

```bash
crewmoor team generate /absolute/core-template.toml --output /absolute/team-core.toml
crewmoor team start /absolute/team-core.toml /absolute/state
crewmoor team bind /absolute/state/teams/sample-core-team worker
```

**Orca** (`runtime = "orca"`, `orca-ide v1.4.329+`, no local Unix socket):

```bash
crewmoor team generate /absolute/orca-template.toml --runtime orca --orca-worktree path:/absolute/worktree --output /absolute/team-orca.toml
crewmoor team start /absolute/team-orca.toml /absolute/state
crewmoor team bind /absolute/state/teams/sample-orca-team --all
```

See [`examples/team-core.toml`](examples/team-core.toml) for a core-mode team config template.

Generation reads current executable/version/server facts and preserves task and
role choices from your template. Start with the [TUI](examples/team-generate-tui.toml)
or [core](examples/team-generate-core.toml) generation template. TUI requires an
explicit existing server socket; core requires an existing app-target profile.
Stdout is TOML when `--output` is omitted; a named output must be new. Generation
starts no Agent or service. Core client/server version mismatches are rejected by
the present launch contract; TUI client/server versions remain separate.

Read `roles[]` in the start result: select the role named by the configuration's
`dispatcher`, and open its returned `handle` (TUI pane or core terminal). Enter
requirements and decisions there in ordinary language; the human needs no
separate role or self-binding. The launcher supplies `team_dir`, CLI path and
worker binding paths to that dispatcher. Bind each worker after both native
associations exist (SessionStart for Codex, Claude and Antigravity, API-created main session for
[OpenCode v2](docs/opencode.md)). OpenCode messages target that fixed session even
while its UI browses another one. If a session or binding
is missing, report it once; do not poll, re-launch or adopt another session.
`accepted` is launch admission, not Agent readiness or task completion.
See the [complete handover chain](docs/team-launch.md).

### 4. Assign and track a requirement

```bash
# Assign Issue #42 to the dispatcher instance
crewmoor issue assign ~/.local/state/crewmoor/feedback musutrade/crewmoor 42 <instance>

# Read current assignment
crewmoor issue current ~/.local/state/crewmoor/feedback <instance>

# Check whether the issue is closed
crewmoor issue done ~/.local/state/crewmoor/feedback <instance>

# Fetch the next open issue (default label: ready)
crewmoor issue next musutrade/crewmoor
crewmoor issue next musutrade/crewmoor --label sprint
```

### 5. Send, query, and reconcile messages

```bash
# Preferred: pipe flat JSON over stdin using the fixed binding written by team bind.
printf '%s\n' '{"id":"request-001","from":"lead","to":"worker","reply_to":null,"content":"Implement the assigned requirement and report the result."}' |
  crewmoor message send --compact /absolute/state/teams/sample-team/roles/worker/binding.json -
# Or pass a JSON file:
crewmoor message send /absolute/state/teams/sample-team/roles/worker/binding.json /absolute/request.json
# Zero-write receipt query, safe Antigravity orphan ticket reconciliation, objective handoff verification, and team trace:
crewmoor message query --compact -- /absolute/state/teams/sample-team/roles/worker/binding.json request-001
crewmoor message reconcile --compact -- /absolute/state/teams/sample-team/roles/worker/binding.json request-001
crewmoor message verify-handoff --compact /absolute/handoff-message.json
crewmoor trace /absolute/state/teams/sample-team --compact --sanitize
```

The dispatcher authors a flat request such as
`{"id":"request-001","from":"lead","to":"worker","reply_to":null,"content":"Implement the assigned requirement and report the result."}`.
The worker actively replies through the same binding with a new `id`, reversed
roles and `reply_to: "request-001"`. `reply_to` refers to the original message
ID, not a role name. `transport: accepted` means submission only; the authored
reply establishes actual receipt and business progress. Direct `herdr agent
prompt` or `hc send` is the transport implementation, not another business
channel for team members. See [message semantics](docs/messages.md).

### 6. View feedback records

```bash
crewmoor feedback show ~/.local/state/crewmoor/feedback <instance> --summary
crewmoor feedback repair ~/.local/state/crewmoor/feedback <instance>
```

When the team's work is finished, close only its recorded resources:

```bash
crewmoor team stop /absolute/state/teams/sample-team
```

## Herdr App / herdr-core

For `runtime = "core"` teams, CrewMoor connects to an already-running herdr-core instance through an **app-target file**.

### Generate app-target.toml

```bash
# Print to stdout (review before saving)
crewmoor app-target generate

# Write directly to a file (refuses to overwrite an existing one)
crewmoor app-target generate --output app-target.toml

# Point at a non-default socket
crewmoor app-target generate --socket /run/user/1000/herdr-core/other.sock --output app-target.toml
```

The command reads `server.status` and `doc.get` from the live socket. It fills in `session`, `socket`, `core_id`, and `machine` automatically. Available spaces and tabs are listed as commented-out lines so you can uncomment the one you want; both fields are omitted by default (project placement mode).

Example output:

```toml
# Generated by crewmoor app-target generate (hc 0.1.16)
# Review space_id and tab_id before use; omit both for project placement.
session   = "default"
socket    = "/run/user/1000/herdr-core/default.sock"
core_id   = "4a8f843e64e0a7778943d8a31c25cc26"
machine   = "musutrade"

# Available spaces and tabs (uncomment to use):
# space: myproject
# space_id = "sp-abc"  # myproject
# tab_id   = "tb-def"  # main
```

Once you have the file, point your team config at it:

```toml
# team.toml
app_target = "/path/to/app-target.toml"
```

CrewMoor reads this file, verifies the running core identity, and routes all terminal sends through the existing socket. It never starts or stops the core process.

### One App tab per role

With project placement (no `space_id`/`tab_id` in `app-target.toml`), the whole team shares the dispatcher's project Space and each role automatically gets its own Tab, even when roles use different worktrees. With explicit IDs, every role's terminal gets the `herdr.space` / `herdr.tab` labels from `app-target.toml`, so all roles share one tab. To give a role its own tab, set `tab_id` on that role in `team.toml`. Roles without `tab_id` keep using the `app-target.toml` tab.

```toml
[[roles]]
role = "lead"
tab_id = "tb-lead-tab-id"    # overrides app-target.toml tab_id for this role
# ...

[[roles]]
role = "worker"
tab_id = "tb-worker-tab-id"
# ...
```

Rules:

- Only `runtime = "core"` teams accept a per-role `tab_id`.
- `app-target.toml` must set both `space_id` and `tab_id`; per-role tabs live in that space. Project placement (both omitted) does not support per-role tabs.
- The selected explicit space must already exist. Both a role's `tab_id` and the target file's `tab_id` may be existing or new. An exact configured `<machine>/` prefix is accepted and stripped; other prefixes and invalid IDs are rejected.

CrewMoor passes these IDs as native adoption labels. The connected App creates a new unnamed tab when needed; no tab precreation is required. A mistyped but valid tab ID creates an extra tab. After owned terminals end, the App removes empty new tabs. CrewMoor does not write the App layout or delete user tabs/spaces. With both target IDs omitted, project placement keeps its existing behavior.

## Session integrity

Roles may set optional `initial_prompt` with user-supplied or explicitly authorized initialization text. Codex and Claude receive a literal interactive positional prompt, Antigravity uses `--prompt-interactive`, and OpenCode uses `--prompt` on its API-created main session. The prompt is supplied once during native launch before binding. CrewMoor requires nonblank text of at most 4096 UTF-8 bytes, with neither control characters nor a leading `-`. Configuration snapshots and startup argv retain the body. Keep passwords, API keys and tokens out of it. [Initialization and failure handling](docs/team-launch.md#optional-initialization-with-initial_prompt).

CrewMoor records each Agent's native session at bind time. Codex, Claude and Antigravity use native Hooks. A changed session reported to the journal produces `session-rejected` and blocks normal sends while preserving the binding. Antigravity also checks the live `conversationId` before releasing each message. OpenCode pins its API-created main session and private endpoint, so its messages still go to the bound session when the UI browses elsewhere. Use `feedback show` to see native events and authored business reports. [Antigravity message delivery](docs/messages.md#antigravity-cli) · [OpenCode transport](docs/opencode.md).

## No daemon

There is no background process or state machine. Hook callbacks record native events
and forward bound worker notices; they do not query GitHub or dispatch requirements.

## Automatic continuation paused

The Stop Hook no longer checks issue completion, selects the next issue or delivers
it to the dispatcher. Automatic continuation through this Hook path is paused until
a replacement is agreed in [#51](https://github.com/musutrade/crewmoor/issues/51).
No replacement trigger or background mechanism is implemented.

Manual `issue assign/current/done/next` commands remain available to the business
Agent. Stop is a turn notice, not business completion.

## Quality gates

CRAP ≤ 10, no `unwrap()` in non-test code, zero Clippy exemptions.

```bash
cargo +stable run --locked --manifest-path tools/quality/Cargo.toml -- verify
```

See [docs/quality-gates.md](docs/quality-gates.md) for details.
