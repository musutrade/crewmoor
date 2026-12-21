# Team start, bind and stop

Issue #15 adds three thin entries that join Issue #2 launch, Issue #4 feedback
registration and Issue #9 message binding. They add no waiting loop, ready gate,
queue, retry, recovery or role replacement.

```text
crewmoor team start  /absolute/team.toml /absolute/state
crewmoor team status /absolute/state/teams/TEAM [--compact|--json]
crewmoor team bind   /absolute/state/teams/TEAM WORKER_ROLE
crewmoor team rotate /absolute/state/teams/TEAM WORKER_ROLE [--compact|--json]
crewmoor team stop   /absolute/state/teams/TEAM
```

## Read-only team status snapshot (`team status`, Issue #125)

```text
crewmoor team status /absolute/state/teams/TEAM
crewmoor team status /absolute/state/teams/TEAM --json
crewmoor team status /absolute/state/teams/TEAM --compact
```

`team status` provides a strictly zero-write, lock-free, screen-free snapshot
across both `tui` and `core` teams using local records only:

- **Zero writes & no container probing**: validates `TEAM_DIR`, `team.json`
  schema (`validate_schema` only, without running external `checker` commands),
  and team directory ownership (`TEAM_DIR` name equals `team.json` `team` and
  `roles/` exists). Never calls `engine::inspect`, never creates
  `operation.lock` or `agy-tickets/`, never sends terminal input, and never
  reads terminal screens. Succeeds on read-only directories with zero file
  changes.
- **Role order & recorded facts**: outputs roles in `team.ordered()` order
  (dispatcher first, then workers). Default output is structured JSON (identical
  to `--json`); `--compact` prints one concise line per role. Duplicate,
  conflicting (`--compact --json`), or unknown options are rejected.
- **Launch, feedback summary & read-only native context**: reports launch `phase`, `handle`, `accepted`,
  and `process_verified` labeled as `facts_scope: "recorded_at_launch"`, with
  `agent_state: "unknown"` always. Reuses `feedback show --summary` streaming
  logic for `native_session`, session-matched `latest_native_event` (including
  OpenCode `native-api`/`native-sse`, and tri-state `fully_idle: true|false|null`
  on native `Stop` events—rendered in `--compact` as
  `event=Stop(native-hook,fully_idle=true|false|unknown)` to diagnose `team compact`
  readiness), and strict separation of `halt.status`
  (`session-rejected.flag` or `native-hook` `session-rejected`) from explicit
  `feedback report` rejections and `hook-rejected`. Also attaches a zero-write,
  bounded tail-read (1 MiB) `context` field (`scope: "single_step_native_request_fields_only"`)
  strictly scoped to the registered `native_session` with zero directory
  enumeration, zero symlink following, no screen scraping, and no occupancy-ratio
  estimation:
  - **Antigravity**: reads the deterministic single path
    `<appDataDir>/brain/<native_session>/.system_generated/logs/transcript.jsonl`
    (`ANTIGRAVITY_APP_DATA_DIR`, falling back to `$HOME/.gemini/antigravity-cli`),
    rejecting symlinks on path segments (`brain`, `<native_session>`,
    `.system_generated`, `logs`) and symlinks/non-regular files (such as FIFOs)
    on `transcript.jsonl` (degrading safely to `unknown` without setting
    `incomplete`). Reports the latest completed `PLANNER_RESPONSE`
    (`input_tokens`, `cache_read_tokens`, `output_tokens`, `step_index`; compact
    `ctx=step(idx=...,in=...,cache_read=...,out=...)` or `ctx=step(in=...,out=...)`
    when `step_index` is absent) and latest `SYSTEM/CHECKPOINT` (`status`,
    `created_at`). If the latest completed `PLANNER_RESPONSE` lacks required
    token fields, reports `unknown` without falling back to older records; if
    the latest `CHECKPOINT` is newer than the latest `PLANNER_RESPONSE`, omits
    pre-compaction token counts and reports `status: "compacted_awaiting_request"`
    (compact `ctx=compacted(<status>,awaiting_request)`).
  - **Codex, Claude, OpenCode**: because CrewMoor does not persist
    `transcript_path` in feedback journals and performs zero directory
    enumeration (`read_dir`) across session directories, `team status` honestly
    reports `context.status: "unknown"` (compact `ctx=unknown`).
  - Missing/unreadable/symlink/FIFO logs or records outside the bounded tail
    window always report `context.status: "unknown"` (compact `ctx=unknown`)
    without failing the command or claiming an occupancy ratio or universal
    safety threshold.
  Sensitive fields (`events`, raw `native` payloads, report bodies, `agent_args`,
  `initial_prompt`, transcript message content, ticket bodies, and
  credentials) are omitted.
- **Binding integrity**: `dispatcher` reports `not_applicable`; each worker
  verifies both `roles/<role>/binding.json` and
  `<feedback_registry>/instances/<instance>/binding-ref.json` plus both peers'
  recorded identities, distinguishing `unbound`, `partial` (one-sided residue),
  `consistent` (recorded files agree; does not prove live channel
  deliverability), `conflict`, and `unreadable`.
- **Controlled components & checker trust boundary**:
  - Antigravity roles reuse read-only `has_pending_tickets` to report whether
    unclaimed `.pending` files currently exist (without checking expiry,
    counting tasks, creating directories, sweeping, or revoking).
  - Codex / OpenCode roles with `session_store` resolve `tool_policy` against
    each role's `cwd` via `Policy::resolve` and verify `checker`, `store`, and
    `scope` agree with `launch/record.json`. Matching paths in `team.json` and
    `record.json` prove configuration consistency only—not binary trust.
    `team status` **never executes** `checker` unless an independent operator
    anchor (`TOOL_RULE_HOOK_EXECUTABLE`) is set to an absolute executable whose
    opened file descriptor `(st_dev, st_ino)` identity (verified via `fstat` on
    both open descriptors, then executed through `/proc/self/fd/<fd>` without
    TOCTOU) matches the configured checker;
    otherwise it reports `session_store.status: "unknown"` without spawning any
    subprocess. When independently trusted, it runs read-only
    `codex-session-show` / `session-show` to distinguish `unbound`, `bound`
    (with `revision`), `ended` (with `revision`), and `query_failed` without
    claiming rule files are synchronized.
- **Failure & exit-code semantics**: corrupt `TEAM_DIR`, invalid `team.json`, or
  ambiguous team ownership fail before emitting output. Single-role read,
  ownership, corrupt-journal, ticket, binding-unreadable, or trusted-store query
  failures preserve all other roles' facts, record `stage` + `error` on the
  affected role, set top-level `incomplete: true`, and exit non-zero. Normal
  lifecycle facts such as unlaunched roles (partial start), unregistered
  sessions, unbound workers, or an unterminated trailing journal line return
  exit code `0`; exit `0` means only that the read-only query completed and is
  never a dispatch permission.

## Generate factual fields from the existing environment

```text
crewmoor team generate /absolute/template.toml
crewmoor team generate /absolute/template.toml --output /absolute/new-team.toml
```

Choose task inputs in [the TUI template](../examples/team-generate-tui.toml) or
[the core template](../examples/team-generate-core.toml) first. `team`, `task`,
`runtime`, `feedback_registry`, `evidence`, `dispatcher`, role names, existing
absolute `cwd`, Agent kinds, `agent_args`, `initial_prompt` and any role `tab_id`
come from that file. The generator does not select a model, invent a startup
prompt, canonicalize business cwd choices or create a role. Existing complete
team configurations also work as templates; only factual version/path fields
are replaced.

Omit `runtime_binary` to look up `herdr` (TUI) or `hc` (core) on the current PATH;
omit a role's `agent_executable` to look up its explicit Agent kind (`claude`,
`codex`, `opencode`, or `agy`). An explicit `runtime_binary` is canonicalized and
its `--version` supplies `runtime_version`; supplied stale runtime/server version
strings are replaced. For Agent roles, `agent_executable` must resolve to an
existing executable absolute path (no PATH fallback for an explicit hint) and is
**preserved as its stable entry path without canonicalizing symlinks**, so
symlink-based Agent upgrades keep working without regenerating `team.toml`.
Generated team configs omit `agent_version` by default (optional legacy
`agent_version` fields remain readable as historical metadata only and never gate
startup). User authentication, tool and proxy configuration are preserved; only
inherited Agent/container routing markers are removed by the existing native-query
helper.

For TUI, `[host].socket` is a mandatory explicit selection of an existing server.
The generator calls `status server --json` on that endpoint and uses its actual
`version` and `socket` for `host.server_version` / `host.socket`, checking the
returned socket against the selected endpoint. The client version stays separate:
a client `herdr 0.9.5` with a server `0.9.4` generates those distinct values. No
server version is inferred from the client executable or terminal/process state.

For core, `app_target` must name an existing absolute profile. Create one
separately with `app-target generate` if needed; team generation never creates or
rewrites that file. It reuses the existing-socket `server.status` and
`doc.get {name: "herdr-app"}` discovery, checks `core.id` against the selected
profile, and uses existing App/layout validators for explicit placement and role
tabs. Profile bytes, explicit session, App machine/ID prefix and space/tab choices
are kept. The machine routing name need not equal `server.status.core.name`;
session is not a server status field. A stale core identity fails for explicit
profile regeneration. The present launch/bind contract uses the same version for
core client and server, so generation **rejects** a core mismatch rather than
claiming compatibility or adding another version field.
Generation also reuses the launch host guard: the selected core server and its
reported holders must have valid process identities and no developer routing
metadata. A refusal emits no configuration and does not alter the existing host.

Explicit `space_id` must already exist. The target's `tab_id` and role-level
overrides may name existing or new tabs; all use the same placement validator
as launch. `team start` checks the selected space before writing team state,
including teams with no role tab overrides. The connected App creates unknown
tabs through native adoption labels and removes empty new tabs after their
terminals end. Typing a different valid ID creates an extra tab. ID syntax and
exact configured machine-prefix checks remain, and CrewMoor never writes layout
documents.

Project placement (both target IDs omitted, no role `tab_id`) keeps one team in
one App Space: the dispatcher resolves its project from its own cwd, and every
later role reuses that project's Space with a new Tab of its own, while keeping
its own worktree cwd. `terminal.run` uses the team-scoped `name` (`<team>-<role>`
when it fits 32 bytes, otherwise `<role>-<team hash>`) and adds the label
`crewmoor-role=<role>`, so several teams on one core never hit `name_taken`.

Discovery and ordinary launch-option validation finish before any output.
Stdout mode contains valid reviewable TOML only; errors go to stderr.
`--output` uses `create_new`, refusing existing files and symlinks. No team state,
hidden target sidecar, Agent, service or layout is created. Discovery is a
point-in-time observation; `team start` still rechecks actual versions and
identities. Review the generated file, then pass it directly to `team start`.

## Team directory

`team start` creates `<state>/teams/<team>/` once and prints its absolute path.
An existing directory is refused, never overwritten. Restarting a team uses a
new state directory; the old one stays as evidence. Hand the returned path and
role locations to the team-owned dispatcher during startup handover. There is no
environment variable or discovery.

| Path | Writer | Content |
|---|---|---|
| `team.json` | `team start` | Running team configuration; current message constraints |
| `roles/<role>/context.json` | `team start` | The role's Issue #4 feedback context |
| `roles/<role>/launch/record.json` | Issue #2 launch | Launch record: handle, admission, process facts |
| `<team>.<role>.json` | Issue #2 launch | Owner binding of that role's launch record |
| `roles/<worker>/binding.json` | `team bind` | That worker's pair binding with the dispatcher |
| `roles/<worker>/rotations/<seq>/` | `team rotate` | Archived prior worker generation (`context.json`, `launch/`, owner binding file, optional `binding.json`, receipts, `tool-policy*`) |

## Human entry and one dispatcher

The user-facing Agent is the `dispatcher` role started and recorded by this
team. The launcher selects that role in returned `roles[]`, hands over its
`handle`, `feedback_instance` and `team_dir`, and ends its startup role. The user
opens that TUI pane or App/core terminal and enters requirements directly.
Human input is ordinary native input, without a second Agent, a self-addressed
Message or a new binding. Agent-to-Agent business traffic uses
`crewmoor message send` through the worker pair bindings.

The shortest existing chain is:

1. `team start CONFIG STATE`: register and launch the dispatcher first, then workers;
   read returned role/handle/instance identities. Admission or a located process
   is not hooks state, readiness or business completion; an unknown start outcome
   must not be blindly repeated.
2. Supply the team directory, CLI path and exact binding paths to the dispatcher.
   An `initial_prompt` may carry startup instructions through native argv,
   before later team messages. Keep workers waiting for assignments.
3. After both native associations exist (SessionStart for Codex, Claude and Antigravity, actual
   session.create for OpenCode), run
   `team bind TEAM_DIR WORKER_ROLE` once per worker. Report a missing session or
   binding once, without adding a polling loop or ready gate.
4. The user continues directly in the dispatcher pane. The dispatcher authors
   a flat request with a unique `id` and sends it through
   `TEAM_DIR/roles/WORKER_ROLE/binding.json`. The worker actively replies through
   that same binding with a new `id` and `reply_to` equal to the request ID.
   The transport validates identifiers, not a conversation history.
5. Bound worker Stop/SessionEnd events are forwarded notices, not business
   completion. They need no generic acknowledgement. The dispatcher's own events
   stay local; there is no upstream Agent. Hook automatic issue continuation is
   paused pending [#51](https://github.com/musutrade/crewmoor/issues/51); manual
   issue commands remain available.

Do not retain an outer coordination Agent, import an existing session or bypass
the fixed bindings with native `herdr agent prompt` / `hc send`; those are
transport implementation details. If either role's native session changes,
normal sends involving it refuse, `feedback show` exposes the rejection and the
original binding remains unchanged. Report the affected role to the user; do not
rebind, restart or adopt its replacement automatically. A worker halt notice can
reach an unchanged dispatcher; a changed dispatcher has no upstream forwarding
promise.

The versioned [crewmoor-team-flow source](../skills/crewmoor-team-flow/SKILL.md)
defines the protocol, reply correlation and Stop/halt handling. It is a reviewable
repository artifact, not an automatic global-instructions update. To synchronize
an authorized reviewed revision locally, record exact installed paths and hashes,
back up each existing file outside its skill directory, compare with the reviewed
source, copy that file into the existing skill directory, then verify identical
bytes. Preserve the backups for restoration; do not replace files changed since
the plan. This does not create a symlink or edit other skills, memory or settings.

## Configuration

Team and role names follow the same rule (1..24 lowercase letters, digits or `-`)
and are checked before anything is written, and again whenever `team.json` is
loaded, so a role name can never point outside its team directory.

`runtime` is declared once for the whole team; a role cannot set its own runtime
(`deny_unknown_fields` rejects it). One team uses one container. `team start`
accepts `runtime = "tui"` with an existing `host`; see
[examples/team-tui.toml](../examples/team-tui.toml). `runtime = "core"` uses an
existing `app_target`; see [examples/team-core.toml](../examples/team-core.toml)
and [App launch](app-launch.md). Both use the same team start/bind/message chain
and native Hook identities. Runtime creation differs: TUI uses workspace/Agent
creation; App/core uses its existing socket and `terminal.run` with per-role env.

```toml
team = "issue15-smoke"
task = "issue-15-smoke"
runtime = "tui"
runtime_binary = "/absolute/bin/herdr"
runtime_version = "herdr 0.9.5"
feedback_registry = "/absolute/state/crewmoor/feedback"
evidence = "native"
dispatcher = "lead"

[host]
socket = "/absolute/herdr/herdr.sock"
server_version = "0.9.5"

[[roles]]
role = "lead"
cwd = "/absolute/project"
agent = "claude"
agent_executable = "/absolute/bin/claude"

[[roles]]
role = "worker"
cwd = "/absolute/project"
agent = "codex"
agent_executable = "/absolute/bin/codex"
agent_args = ["--no-alt-screen"]
# Optional session-only folder trust for new worktree cwds (Antigravity/Codex only; default false).
# trust_cwd = true
# Optional per-session AGY_CLI_AUTO_COMPACT_OVERRIDE for Antigravity roles only
# (positive integer e.g. "120000", positive K/M shorthand e.g. "120K"/"0.5M", or "1%".."100%").
# auto_compact_override = "120K"
initial_prompt = "You are the worker. Wait for a team message before acting."
# Optional receiving-role constraint in each envelope; <=16384 UTF-8 bytes.
# Newlines are allowed; omit or use blank text to disable. Persisted, so no secrets.
# message_constraint = "Use the verification scope agreed for the current task."
```

`feedback_registry` must be the registry that the user-level Hook callback was
installed with, because the global callback only reads that registry.

## Start: one team workspace with one labeled tab per role

The team runs in the user's existing Herdr server (`host`). This is the same
server used by the #9 and #6 real acceptance and by the env probe. `team start`
launches the dispatcher first, then each worker. For each role it:

1. registers a feedback context without a session id;
2. calls Issue #2 launch with `host` and `feedback_instance` set;
3. the dispatcher runs `workspace create --cwd CWD --label WORKSPACE_LABEL --no-focus --env CREWMOOR_FEEDBACK_INSTANCE=INSTANCE`,
   records the returned workspace/tab/root pane/terminal ids, and labels them with
   `tab rename TAB ROLE_LABEL` and `pane rename PANE ROLE_LABEL`;
4. every later role runs `tab create --workspace TEAM_WORKSPACE --cwd ROLE_CWD --label ROLE_LABEL --no-focus --env ...`
   in that same workspace (its own cwd/worktree and env), then `pane rename PANE ROLE_LABEL`;
5. each role then runs the official `agent start NAME --kind KIND --pane PANE --timeout 5000 -- ARGS [INITIAL_PROMPT]`.

`WORKSPACE_LABEL` is the optional team `workspace_label` (default: the team
name, never the internal owner UUID). `ROLE_LABEL` is the optional
`[[roles]].label` (default `<role> · <agent>`, e.g. `dev · codex`); labels are
1..64 characters without control characters, edge spaces or a leading `-`.
`NAME` is team-scoped so that two teams with the same role names never collide
in one server: `<team>-<role>` when that fits Herdr's `[a-z][a-z0-9_-]{0,31}`,
otherwise `<role>-<7 hex digits of the team name hash>`.

Optional `[host].workspace_id` places every role tab, including the
dispatcher's, in an existing user workspace instead. `team start` only reads it
with `workspace get` first; CrewMoor never renames, owns or closes that
workspace (`workspace_owned=false`).

```toml
workspace_label = "FQ 455"      # optional; defaults to the team name
[host]
socket = "/absolute/herdr/herdr.sock"
server_version = "0.9.5"
# workspace_id = "w3"           # optional existing workspace; never closed
[[roles]]
role = "lead"
label = "调度 dispatcher"       # optional; defaults to "lead · claude"
```

Herdr 0.9.5 `tab rename` and `pane rename` return `{"type":"ok"}`, which the
CLI prints as empty stdout; the runner accepts that empty success like
`pane run`.

In host mode, CrewMoor does not boot, own or stop the server. It checks
`status server` for the configured `server_version` and `socket`, and records the
socket path and inode as the instance identity. `server_owned=false` and
`binding_scope=workspace`. The private-server launch path (no `host`) is
unchanged.

A failed role stops `team start` with that role named. Already-started roles stay
recorded; use `team stop` on the same directory.

### Optional role tool policies

For independent execution-before-command role rules, see
[`tool_policy`](tool-policy.md) and its generation template. It is opt-in per
new role and uses native pre-tool entry points; message constraints do not provide
that mechanical control. Hook configuration is not proof of native loading,
actual refusal or Agent receipt.

### Recipient constraints with `message_constraint`

Every role, including the dispatcher, can configure `message_constraint`
independently of `initial_prompt`. Generation preserves the user text and start
saves it in the running `TEAM_DIR/team.json`. Bind records that file's explicit
source in `config.team_config`; it no longer snapshots a worker's constraint.

Each bound message reads the running configuration once, selects the receiving
role's current text and includes it as `recipient_constraints` in the same
Envelope as the unchanged business Message. There is one native submission;
no independent reminder B or compatibility mode remains. Absent, empty and
all-whitespace constraints produce an empty String. Nonblank text is retained
verbatim with its 16384 UTF-8 byte limit. It never enters startup argv.

To correct a running role's text without restart or rebind, save a UTF-8 text
file and call `crewmoor team constraint TEAM_DIR ROLE TEXT_FILE`. This parses
and validates before staging and atomically replacing `team.json` in the same
directory, preserving unrelated configuration. Editing the TOML template does
not update a running team. Concurrent sends see a complete old/new file; the
next read after the save uses the new value. Already sent messages are unchanged.

Old bindings missing the source use the one-time
`crewmoor message source BINDING TEAM_DIR` migration, retaining native identities
and routes. Legacy snapshot text is preserved as data but never used for sending.
See [message constraints](messages.md#recipient-constraints-in-the-same-submission)
for source errors, serialized limits, feedback preservation and single-message
receipts. Native acceptance is not proof of Agent receipt or compliance, and
constraints do not replace mechanical Hook rules.

### Optional initialization with `initial_prompt`

Each role may provide one `initial_prompt`. Omit it
to keep the existing launch without startup text. `team generate` preserves the
caller-supplied text; it never invents authorization, business tasks or tool
commands. The same existing field carries initialization instructions: there is
no second initialization field or delivery path.

CrewMoor currently requires nonblank text of at most 4096 **UTF-8 bytes**, no
control characters (including newline/tab), and no leading `-`. These are
CrewMoor input restrictions, not Agent-native limits. Chinese, quotes, backslashes
and spaces are preserved literally as one argument; rejected input is never
truncated or rewritten. Ordinary `agent_args` keep their separate whitelist and
cannot supply another prompt or a print-mode command.

Only use text supplied by the user or an explicitly authorized configuration.
The role snapshot in `team.json`, launch `record.json` and native startup argv
retain it. Keep passwords, API keys, tokens and other secrets out of the body;
an authorization-scope description is not a secret credential. CrewMoor does not
install/configure a guard or expand permissions on the user's behalf.

The single submission opportunity is the native launch of this newly created
role, **before `team bind`**. Codex establishes its native session when the first
prompt arrives; it cannot require a pre-existing binding for this text. Claude
uses the native interactive `claude "query"` entry, without `-p`/`--print`.
OpenCode creates and fixes main session A first, then passes `--prompt` to the
actual interactive child attached to A. Its outer TUI launch selector carries
no copy of the prompt. Browsing session B afterward never changes the binding.
For Antigravity in `team start`, `CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS`
(default `10000` ms; `0` restores argv `--prompt-interactive`) defers
`initial_prompt` out of startup argv (`defer_initial_prompt: true` in
`record.json`) so `agy` can finish cold login and experiment refresh before
creating its first conversation; after all roles launch (with
`CREWMOOR_ANTIGRAVITY_START_STAGGER_MS`, default `2000` ms between consecutive
Antigravity roles), CrewMoor waits each role's remaining settle window, checks
the launched terminal/pane identity, submits `initial_prompt` once via native
`terminal.send` (core) or `agent prompt` (TUI), and records
`"initial_prompt_delivery": "deferred-accepted"` without auto-retry.

| Agent / runtime | Shortest startup path and returned identity |
|---|---|
| Codex / TUI | `workspace create` (dispatcher) or `tab create --workspace` (later roles) → returned pane/terminal/workspace → `agent start NAME --kind codex --pane PANE --timeout 5000 -- [ARGS] PROMPT` → native SessionStart association |
| Claude / TUI | `workspace create` (dispatcher) or `tab create --workspace` (later roles) → returned pane/terminal/workspace → `agent start NAME --kind claude --pane PANE --timeout 5000 -- [ARGS] PROMPT` → native SessionStart association |
| OpenCode / TUI | team workspace/tab with private PATH → `agent start NAME --kind opencode --pane PANE --timeout 5000 -- --standalone [ARGS]` → existing Rust launcher → private stdio API lease → `session.create` returns A → interactive `opencode --server URL --session A --prompt PROMPT` |
| Codex / core | existing App/core target → `terminal.run` with env and literal argv → `codex --no-daemon [ARGS] PROMPT` → returned address/generation and native SessionStart association |
| Claude / core | existing App/core target → `terminal.run` with env and literal argv → `claude [ARGS] PROMPT` → returned address/generation and native SessionStart association |
| OpenCode / core | `terminal.run` returns address/generation for existing Rust launcher → private stdio API lease → `session.create` returns A → interactive `opencode --server URL --session A --prompt PROMPT` |

These describe the implemented native paths, not real Agent/guard acceptance.
Check actual installed versions and retain per-run evidence in the task's batch.
For each of the six combinations record the CrewMoor SHA, Agent/container/guard
versions, exact resource/session identity, startup admission, native submission
event, authored receipt of the same body, guard invocation, expected allow/reject
result and configuration effect separately. Codex/Claude's expected
`UserPromptSubmit` must be observed, not inferred from argv support or a reply.
OpenCode uses its own native submission/check path; do not synthesize that Hook
name. Mark absent evidence as unknown or unverified, and a proven missing native
integration as unsupported. A prompt cannot guarantee lasting tool enforcement.

After launch, `team start` never supplements the prompt with another send.
Generation, binding, native SessionStart/Stop and later business messages do not
replay it. Repeating `team start` with the same team directory is refused; an
explicitly created new team is a new initialization. Repeated binding refuses
overwrite and does not resubmit text. This is one launch path, not an exactly-once
transport guarantee.

On failure, retain the named role, stage, launch record and native error. A
pre-submit failure is distinct from a native rejection or a post-submit unknown
outcome; admission, process location and round completion do not establish Agent
receipt, guard execution or configuration effect. If processing is uncertain,
report unknown and inspect only the owned native facts/recipient evidence. Do
not relaunch, resend the body or rebind automatically. If a required guard is
bypassed by native startup, record the specific gap and seek agreement on a
minimal supplement before changing the delivery path. Later business traffic
continues through the fixed `crewmoor message send` binding.

## Bind: one pair per worker, after the native session association

`team bind TEAM_DIR WORKER` binds one worker with the dispatcher and writes
`roles/<worker>/binding.json` once. If either role has no session registered by
its own SessionStart Hook, bind fails immediately. There is no wait or retry;
run bind again later by hand. The dispatcher's own events are not forwarded.
Several workers get separate pair bindings; there is no registry.

Bind also checks that the bound pane, terminal, workspace and Agent process are
exactly the ones recorded by this team directory's launch records.

## Identity rules

- **Agent identity comes from the Agent.** The Hook-registered session (or an
  explicit registration session) is authoritative.
- **Location uses process identity.** TUI uses `pane process-info` to find the
  single foreground process of the Agent kind, then checks PID, start time,
  the launched executable image `(st_dev, st_ino)` and cwd (see
  [disk upgrades](#disk-upgrades-of-running-agents-and-services-78)). Core checks terminal generation, argv, PID and cwd. A new
  TUI binding must supply each peer's `agent_executable` and always locates the
  process; only bindings saved before #15 may lack a process identity.
- **Herdr `agent_session` is an extra check.** When present it must equal the
  registered session. When absent (idle Codex), the bound process identity is
  required instead. Bindings saved before #15 still load; they keep their earlier
  `agent_session` check.
- Marker injection uses the Herdr env capability that was measured. If a future
  container without env support causes trouble, go back to Agent-native means
  (Claude `--settings`, Codex `-c`) rather than per-container adapters. Neither is
  implemented here.

OpenCode v2 uses [its fixed main-session API](opencode.md): an API-created session
and private endpoint are pinned to the role; browsing another UI page leaves that
binding unchanged. Its Herdr root/subtree report is not a strict page getter.
Model/profile/variant are native session options, and startup text uses --prompt,
not an unsupported root --model. The following session-change Hook rules retain
their existing meaning for Codex/Claude and Antigravity. Antigravity also
[compares the live conversation in `PreInvocation`](messages.md#antigravity-cli)
before the fixed binding can release a message. Install the updated Antigravity
Hook before starting team roles. Antigravity uses its own native tool-permission
settings. A role can also select an independent checker through
[`tool_policy`](tool-policy.md#antigravity-cli-workspace-hook).

### Disk upgrades of running Agents and services (#78)

A running process is identified by PID, `/proc/<pid>/stat` start time and the
kernel identity `(st_dev, st_ino)` of its loaded image, read with `stat` through
`/proc/<pid>/exe`. The `readlink` text of that link is kept only as a diagnostic
snapshot. An on-disk upgrade therefore never blocks a live team:

| Upgrade form | Example | `/proc/<pid>/exe` text | Identity |
|---|---|---|---|
| Rename running file to `.old`, install a new inode | Antigravity `agy` self-upgrade | `agy.<ns>.old`, later `(deleted)` | unchanged |
| Delete and reinstall at the same path | OpenCode package replace, #62 | `<path> (deleted)` | unchanged |
| Switch a version symlink and remove the old target | Claude `versions/<ver>`, Codex `current -> releases/<ver>` | old target, later `(deleted)` | unchanged |
| Replace a service/launcher binary in place | `herdr`, `hc`, `crewmoor` (OpenCode launcher) | old path or `(deleted)` | unchanged |

The launch record captures `agent_image` (canonical path, device and inode of the
configured executable, or the OpenCode alias target) and for OpenCode also
`native_image` (the native `opencode` executable) before starting the container
process. Inspect, `team bind` and message checks compare the located process with
that image or with the recorded process; they never re-resolve the disk path. Core
binding compares the terminal argv literally with the recorded launch argv. A
binding therefore succeeds even when the disk was upgraded between `team start` and
`team bind`; `message send`, Stop Hook forwarding, `inspect` and `team stop` keep
working.

Refusals stay strict: a new PID or start time, the same PID after `execve` into a
file with different `(st_dev, st_ino)`, a changed cwd, or a changed native session
(`/clear`, another conversation) are still rejected. Errors name the object
(`bound(<role>) Agent`, `host-server`, `host-holder`, `core-server`,
`opencode-launcher`, `opencode-server`, `opencode-tui`) and print
`expected(pid, start_ticks, dev:ino, exe)` next to `actual(...)`. Records and
bindings saved before #78 have no image; they keep the exact path comparison and are
never silently relaxed or rebound.

#### Manual verification and recovery for `process changed; refusing operation` (#62)

When an operation refuses with `process changed; refusing operation`—whether a
pre-#78 legacy binding without `(st_dev, st_ino)` hit an in-place package
replacement (`(deleted)` `/proc/<pid>/exe`) or a bound process/executable
actually changed—do **not** silently edit `binding.json`, rebind over it, or
auto-resend the refused message:

1. **Preserve evidence**: keep the original `roles/<role>/binding.json`,
   `binding.json.receipts.jsonl`, launch record, and feedback instance logs
   untouched.
2. **Inspect read-only (strictly zero-write)**: check the error's named subject
   (`bound(<role>) Agent`, `opencode-server`, `opencode-tui`, `core-server`,
   etc.) and `expected(pid, start_ticks, dev:ino, exe)` vs `actual(...)`, then
   verify recorded instance, session, and process facts using strictly
   zero-write commands—`crewmoor team status TEAM_DIR --json`, `crewmoor
   feedback show REGISTRY INSTANCE --summary`, `crewmoor message query`, and
   read-only inspection of the saved `record.json`/`binding.json` and live
   `/proc/<pid>/...` identity (for OpenCode, also verify the private endpoint's
   server/TUI/session identity). Do **not** run `crewmoor inspect` during the
   read-only preservation step: `crewmoor inspect` acquires `operation.lock` and
   mutates `launch/record.json` (writing `Observed` on success, or
   `UnknownOutcome` with `process_verified = false` on failure, which alters the
   original evidence and blocks subsequent `team rotate`); run `crewmoor
   inspect` only as an explicitly authorized state-updating step.
3. **Explicit operator/dispatcher decision**: once the exact cause and task
   boundary are confirmed, choose one controlled action:
   - For a **worker** role at a clean handoff boundary: run `crewmoor team
     rotate TEAM_DIR WORKER_ROLE` (which archives the old generation and
     launches a fresh session with the current binary/image) followed by
     `crewmoor team bind TEAM_DIR WORKER_ROLE`;
   - For the **dispatcher** or a whole-team reset: run `crewmoor team stop
     TEAM_DIR` and start a new team in a fresh team directory.

`team start` re-checks the runtime version (`runtime_binary --version == runtime_version`)
and every role's static launch config (including `is_executable(agent_executable)`)
before creating `<state>/teams/<team>` or any container resource. When the runtime
binary upgraded after `team generate`, or an explicit historical `agent_executable`
path no longer exists, startup stops atomically before any write (without falling
back to `PATH`). Agent version numbers no longer block startup: before registering
and launching roles, `team start` performs one deduplicated, bounded read-only
`--version` observation per distinct resolved Agent binary and records that
pre-launch CLI observation in the run's `context.json` (`Registration.agent_version`)
and `launch/record.json` (`observed_agent_cli_version`), recording `None` if probing
fails, times out, or returns invalid text, without overwriting `team.json` or
blocking launch. Actual executable resolution and kernel image `(st_dev, st_ino)`
capture happen at launch time (`agent_image`, plus `native_image` for OpenCode).
Synthetic tests in `tests/team_generate.rs` and `tests/upgrade_team.rs` cover
symlink retention, symlink upgrades between generate and start, broken explicit
path refusal, and non-blocking version observation; they are synthetic regressions,
separate from real Agent startup, native Hook delivery, or authored business receipt.

## Session change halts the team

A different session for a registered role is an exception. CrewMoor does not
correct it, adopt the new session or replace the role. When a Hook event or
explicit report arrives with a different session, the journal appends one record:

```json
{"source":"session-rejected","event":"SessionStart","native_session_id":"NEW",
 "native":{"source":"clear","from":"native-hook","associated_session":"OLD"}}
```

The check reads the journal without taking the journal lock, so a Hook append is
never refused because of it. It uses only completed (newline-terminated) records;
an unfinished last line is left for the next read, while a corrupt completed
record or a read error is an error. Once the Agent's own Hook has produced such a record for a role, `message bind`,
`team bind` and every `message send` (and so `report-to` forwarding) involving
that role are refused with "team halted". The refusal is read-only: the saved
binding and the associated session are kept, and the new session is never
adopted. This holds even when the container has no session field and the Agent
process is unchanged (Codex `/clear` keeps its process). A rejected explicit
report alone does not halt messaging; it is the reporter's input, not a Hook fact.

`feedback show` returns it as `latest_session_rejection`; `agent_state` stays
`unknown` and the record is not a business report. Exit is recorded by the
Agent's own `SessionEnd`. Recovery is the user's decision: `team stop`, then start
again with a new team directory. Context compaction keeps the session id and is
normal operation.

The Hook callback reports rejections only if the installed callback binary is a
#15 build. An older installed callback still refuses the event but writes no
record.

## Stop

`team stop TEAM_DIR` calls the existing Issue #2 stop once for each launched role.
Roles already ended are skipped. In host mode stop closes only the role's own pane
(Herdr reclaims its single-pane tab). It closes the team workspace only when
CrewMoor created it (`workspace_owned`) and `workspace get` shows exactly one
pane and one tab just before the last role's pane closes, i.e. after the last
team role and with no user-created tab or pane left. An external
`[host].workspace_id` or a workspace with user tabs is never closed. Records from
before this field always created their own workspace and keep that rule. It never
calls `session stop`. A role
whose stop fails is reported; the others are still attempted, and evidence is
retained.

## Container capabilities

Container differences are still `match Runtime` branches in existing modules.
New #15 code calls those per-container functions and adds no new scattered
branch. A third container should first provide the capabilities below; a shared
interface can be extracted then.

The following table preserves the historical #15 capability snapshot, including
its server 0.9.4 / core 0.1.15 versions and then-unverified core path. It does not
declare current installed versions or acceptance. Current teams pin their actual
runtime/host versions (TUI CLI/server 0.9.5 in the 2026-11-03 #40 batch); use the
current runtime chains and examples above.

| Capability | Herdr TUI 0.9.5 (server 0.9.4) | herdr-core 0.1.15 |
|---|---|---|
| Create and start with env | `workspace create --env K=V`, then `agent start --pane` | App RPC `terminal.run` with `env` object. The `hc run` CLI has no env flag, so core markers need an App/core target. **Not real-accepted.** |
| Return a locating handle | `pane_id`, `terminal_id`, `workspace_id` from `workspace create` | `address` from `run`, plus `created_ms` from `get` |
| Process identity | `pane process-info` foreground PID → `/proc` start time, exe, cwd | `terminal.get` PID → `/proc` start time, exe, cwd |
| Send text | `agent prompt PANE TEXT` | `terminal.send` |
| End only own resources | `pane close`; `workspace close` when it is empty; host never stopped | `terminal.kill` / `terminal.rm`; owned private server only |
| Instance identity | Host: `status server` socket + version, socket inode. Private: own server PID + socket inode | `server.status` `core.id` + version, socket inode |

**Launch command difference.** TUI `agent start --kind` runs the canonical
executable name in the pane's interactive shell, so user aliases apply. On this
machine Codex runs as `codex --no-daemon -a on-request --sandbox danger-full-access`;
the permission and sandbox flags come from the user's shell, not from CrewMoor.
Core runs the configured executable directly, and CrewMoor adds `--no-daemon`.
The launch record keeps the actual process executable.

## Evidence

`tests/team.rs` covers markers on both runtimes, directory refusal, dispatcher-first
start, bind before and after SessionStart, process mismatch, rejection records,
host-mode stop without `session stop`, the unchanged private path, per-role
runtime refusal and the initial-prompt rules. `tests/message.rs` covers saved
bindings without the new fields and the optional `agent_session`. These are
synthetic. The real TUI runs (real-002 at `f2d339a`, plus the earlier real-001) are recorded in [Issue #15 real acceptance](issue-evidence-index.md#issue-15).

## Real smoke program

`tools/smoke` is a separate Rust crate, outside the root package, CI and
`verify`. It runs only when `CREWMOOR_SMOKE_APPROVED` equals the SHA-256 of the
approved `plan.json`. It refuses a crewmoor binary whose hash differs from the
plan. It runs the real acceptance sequence once: team start, an early bind before the
worker has a session (the worker starts without an initial prompt, so this bind
must be refused), the worker's first prompt, a bounded wait for its SessionStart
record, bind, one report-to and one dispatcher reply
(authored and sent by the Agents), compaction, `/clear` followed by one prompt and
one lead→worker send whose refusal must be the Hook halt, `feedback show`, and
`team stop`. Each external call's argv, exit code and output go to a fresh evidence
directory with `SHA256SUMS`. Nothing is retried. Team stop is always attempted
once if a team directory was created. Waits read only Hook journals and files
written by the Agents. They never read terminal output or container state.
The driver derives the team directory `<state>/teams/<team>` from the approved
config before start, decoding the team name with the same `toml` parser as the
real launch; a config without one decodable single-component name is refused
before start. It refuses to run if that directory already exists. When it
created the directory, the driver keeps the path even if `team start` fails part
way, so the single stop still runs. It never scans other teams.

## Role context compaction (`team compact`)

Trigger native `/compact` on an idle owned role without manually switching panes:

```text
crewmoor team compact /absolute/TEAM_DIR ROLE
```

**Supported Agents & containers:** supports `antigravity`, `claude`, and `codex`
across both **Herdr TUI** (`herdr agent prompt <pane> /compact`) and **Herdr App /
`herdr-core`** (`terminal.send` with `text: "/compact", force: false, wait: false`,
plus `if: "idle"` whenever `terminal.get` explicitly reports `reported: true` and
`status.state == "idle"`; terminals reporting `done` or no native status keep the
unconditional `force: false` send). `opencode` is explicitly refused (no
interactive terminal `/compact` protocol is verified for it).

**Pre-submit safety & native-facts-only idle check:** before submitting any input,
`team compact` validates `team.json`, role existence, launch `Record::guard()`
(store ownership file, server process, and launch-recorded socket inode),
consistency across `team.json`, launch `record.json`, role `context.json` and
feedback registry registration, registered native session and unchanged Hook state
(`session-rejected` / halted roles are refused both before and after container
observation). Idle status is decided strictly from native facts—never from
terminal screen text or screen detection:
- Latest native Hook event for the bound session must be `Stop` (unknown state,
  non-`Stop` events, or `SessionEnd` are refused).
- For `claude`, a native `Stop` reporting `background_tasks_count > 0` is refused
  (having only `session_crons` does not prove running work and is not refused).
- For `antigravity`, the latest `Stop` must explicitly report `fullyIdle: true`;
  unclaimed `.pending` tickets for that instance are checked first (unreadable or
  corrupt pending files fail closed), followed by `agy-invocation.json` (any
  `PreInvocation` newer than that `Stop` or belonging to a different conversation
  is refused). Note: `crewmoor team status` exposes `latest_native_event.fully_idle`
  directly (`true`/`false`/`null`); a lingering Antigravity `schedule(TimerCondition="any")`
  watchdog is not auto-cancelled by terminal-injected user/`CM-` messages and keeps
  `fully_idle: false` until cancelled explicitly via `manage_task(kill)`. For
  proactive per-session auto-compaction without relaxing the `fully_idle: true`
  gate, configure role-level `auto_compact_override` on Antigravity roles.
- **Hallucination / forgery red line**: if any role shows signs of hallucination or
  forged protocol output (such as fabricated `CM-...` tickets or fake handoff
  text), halt dispatch immediately and verify the ledger with
  `crewmoor message query` using the original request ID; context compaction never
  substitutes for verification.
- If the container reports authoritative native status (`reported: true` on Core,
  or `screen_detection_skipped: true` on TUI) as `working` or `blocked`, compact
  is refused before submission.

**Honest submission & no automatic resend:** on success `team compact` rechecks
launch ownership/socket guard, container/process identity, and unchanged native
session (including after the final container observation) and returns JSON with
`transport: "accepted"` and `note: "native submission accepted; does not prove
compaction completed"`. A post-submit transport error, `--if idle` mismatch, or
identity/session recheck failure returns
`message submission unconfirmed: ...; do not automatically resend`.

**Verification scope:**
- **Synthetic tests** (`tests/team.rs` and `tests/support/team_core_checks.rs`)
  cover TUI and App/core idle acceptance (`claude`, `codex`, `antigravity`),
  CLI entry, unknown/working/halted/pending-ticket/missing-role/`opencode`
  refusals with zero terminal input, launch ownership & socket-inode guard,
  team/record/context consistency, Claude `background_tasks` vs `session_crons`,
  `agy` foreign-conversation `PreInvocation`, Core `--if idle` conditional send
  and state-mismatch refusal, mid-query session halt during both first and final
  `terminal.get`, and unconfirmed single-attempt behavior.
- **Controlled live verification** (isolated private `hc 0.1.23` core server +
  fresh temporary workspace with `agy 1.5.32`, cleaned up immediately afterward)
  confirmed: a single `terminal.send` of `"/compact"` executes immediately with
  one Enter (no slash-autocomplete block), `PreInvocation` receives
  `lastUserInput: "/compact"` (ordinary text, not misclassified as a ticket),
  `Stop` fires with `fullyIdle: true`, `conversationId` stays identical before
  and after compaction with zero `session-rejected`, and the existing fixed
  `binding.json` continues delivering messages via `hook-injected`. Live `claude`
  and `codex` terminal UI behavior and Herdr TUI live acceptance remain separate
  authorized verification items.

## Controlled worker session rotation (`team rotate`, Issue #73)

Replace one owned **worker** role's native session at an explicit dispatcher
handoff boundary without compressing full history or disturbing sibling roles:

```text
crewmoor team rotate /absolute/TEAM_DIR WORKER_ROLE [--compact|--json]
crewmoor team bind   /absolute/TEAM_DIR WORKER_ROLE
```

### Shortest controlled native call chain

1. **Pre-stop validation (fail closed before mutation)**: validates `TEAM_DIR`,
   `team.json`, and worker-only scope (explicitly rejects `dispatcher`, unknown
   roles, and unlaunched roles). Verifies the dispatcher is active and passes
   `Record::guard()`, verifies both dispatcher and worker launch records agree
   with `team.json`, role `context.json`, feedback registry, and container
   endpoint/socket inode, rejects workers already in uncertain phases
   (`UnknownOutcome`, `PartialStop`, `StopIntent`), validates static worker
   launch/tool-policy configuration, and verifies `runtime_binary --version ==
   team.runtime_version` on the native CLI path.
2. **Controlled stop of the previous worker**: reuses `stop_role` (ending any
   old Codex `session_store` binding, revoking unclaimed Antigravity pending
   tickets for the old instance, and closing only the worker's owned TUI pane or
   Core terminal). If stopping fails, cleanup fails, or the record does not
   reach a stopped phase, `team rotate` aborts immediately, retains
   `roles/<worker>/` untouched, names the completed step and affected role, and
   never retries or double-launches.
3. **Generation archival**: moves the previous generation's active files into
   1-based `roles/<worker>/rotations/<seq>/` (`context.json`, `launch/`,
   optional `binding.json`, `binding.json.receipts.jsonl`,
   `binding.json.receipts.lock`, `tool-policy.json`,
   `tool-policy-claude-settings.json`, and the role's owner binding file—
   `roles/<worker>/<team>.json` for `Runtime::Core` or
   `<TEAM_DIR>/<team>.<worker>.json` for `Runtime::Tui`, preserved from a
   pre-stop snapshot when `Record::release()` removed the live file). The old
   `<feedback_registry>/instances/<old_instance>/` directory remains intact as
   historical evidence; because the new generation receives a fresh `instance`
   and `binding.json`, late Hook events or receipts from the old session never
   forward to the dispatcher or attach to new-generation tasks.
4. **Clean replacement launch**: registers a fresh `feedback_instance` in
   `roles/<worker>/context.json` and launches a clean native session via
   `start_role_in_dir` inside the dispatcher's `Shared` TUI workspace or Core
   App project/space, reusing the worker's full `team.json` configuration
   (`agent_executable`, `agent_args` including explicit `--model` and
   `--effort`/`model_reasoning_effort`, `cwd`, `trust_cwd`,
   `tool_policy`/`session_store`, `initial_prompt`, `opencode`, `label`,
   `tab_id`, and `message_constraint`), non-blocking `--version` observation,
   and Antigravity's `CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS` deferred prompt
   delivery. Never uses `resume`/`fork` or replays full history. If launch fails
   or has an unknown outcome, the new `launch/record.json` evidence is retained
   and blind retries are refused.
5. **Re-bind through existing `team bind`**: once the new worker registers its
   native `SessionStart` (or OpenCode `session.create`), run `crewmoor team bind
   TEAM_DIR WORKER_ROLE` to write the new `roles/<worker>/binding.json` (with
   `team_config` pointing to `team.json` so single-envelope
   `recipient_constraints` stays active), write `<new_instance>/binding-ref.json`,
   and bind any Codex `session_store` session. Subsequent `team status`, `team
   allow-rule`, `team compact`, `team rename-tabs`, `team constraint`, `team
   stop`, and `batch-disband.py` operate cleanly on the active generation across
   one or more rotations.

### Native client context-usage readability (installed baseline)

Verified read-only on installed versions (`crewmoor 0.1.0`, `hc 0.1.23`,
`codex-cli 0.179.0`, `2.1.351 (Claude Code)`, `agy 1.6.0`, `opencode v2.6.1`)
without screen scraping or model estimation:

| Client (installed version) | Formal native source | Readable fields & exact semantics | Not readable / must report `unknown` |
| --- | --- | --- | --- |
| Codex (`codex-cli 0.179.0`) | `~/.codex/sessions/<YYYY>/<MM>/<DD>/rollout-*-<session_id>.jsonl` | `event_msg(token_count).payload.info.model_context_window` (capacity limit; `session_meta.context_window` carries only `window_id`, no capacity number); `last_token_usage` (last single-request tokens); `total_token_usage` (cumulative session tokens, distinct from current occupancy); `turn_context` (`model`, `effort`, `cwd`) | Native Hooks carry no token counts; before a `token_count` event or when `model_context_window` is absent, report `unknown` |
| Claude Code (`2.1.351`) | `~/.claude/projects/<project>/<session_id>.jsonl` (excluding `memory/`) | `assistant.message.usage` (last single-request `input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens`, `output_tokens`); `cost-state.modelUsage` (cumulative per-model tokens & cost) | Model context-window capacity limit and occupancy percentage are absent from session JSONL and standard Hooks (`unknown`) |
| Antigravity CLI (`agy 1.6.0`) | `<appDataDir>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl` | Latest `PLANNER_RESPONSE`: `input_tokens`, `cache_read_tokens`, `output_tokens`, `model`, `step_index` (per-step single-request usage) | Context-window capacity limit and occupancy percentage (`unknown`); `agy usage` is account quota, `agy conversations list` is disk size, `agy models` omits window size |
| OpenCode v2 (`opencode v2.6.1`) | Owned private loopback API (`/api/session/<id>`) / `opencode session export` | `opencode stats` is project/lifetime aggregate only (not current session occupancy) | Per-session current context occupancy & capacity fields are unverified on a live v2.6.1 session (`unknown` unless directly observed with confirmed semantics; never enumerate user sessions) |

### Verification scope & boundaries

- **Dispatcher rotation** is explicitly out of scope for `team rotate`;
  unexpected `/clear` inside an active session still triggers `session-rejected`
  halt and is never auto-adopted.
- **Synthetic regression tests** (`tests/support/team_rotate_checks.rs`,
  `tests/examples_and_cli.rs`) cover TUI and Core owner-file archival, single
  and multi-rotation lifecycles, full config/model/effort/guard/constraint
  preservation, post-rotation `team bind`/`message send`/`status`/`allow-rule`/
  `compact`/`rename-tabs`/`stop` and `batch-disband.py`, Antigravity ticket
  revocation + deferred initial prompt, dispatcher/unlaunched/socket-drift
  refusals, unexpected `/clear` halt, late old-instance event/receipt
  isolation, and stop/launch failure evidence retention without blind retry.
- **Real client checks and live rotation acceptance** are recorded separately in
  the task batch's `evidence/` archive, outside repository `docs/`.
