# User-level Agent feedback

Issue #4 provides a local Rust entry for Codex/Claude native Hooks and separately authored Agent/skill reports. It does not inspect terminals, transcripts, logs, process liveness or container status. `feedback show` always reports `agent_state: unknown`; it exposes the actual latest native event and latest business report separately. `Stop`, `SessionEnd`, tool failure and a model turn ending never manufacture business completion.

## Verified native capabilities

Checked on 2026-11-01: Codex `0.166.0`, Claude Code `2.1.316`, Herdr `0.9.5`, Orca `1.4.240`. These are observations, not an old-version compatibility matrix. Latest stable Rust/edition 2024 and the existing full quality gates apply.

Read the [official Codex Hooks guide](https://learn.chatgpt.com/docs/hooks) and [Claude Hooks reference](https://code.claude.com/docs/en/hooks) before configuring. Local Codex `app-server generate-json-schema --experimental` confirms native event metadata and user/session/project sources; this generation does not launch an Agent. Claude `--help` and its installed event enum were checked against the official reference. Online docs may lead installed releases.

| Agent | Events collected by this implementation | Meaning/limits |
|---|---|---|
| Claude | SessionStart, UserPromptSubmit, Stop, SessionEnd | Native session/prompt/response/termination facts, not ready/working/task done |
| Claude | StopFailure, Notification, PermissionRequest, PostToolUseFailure | Native error/notification/permission/tool-failure facts; no promise that all quota/network failures emit them |
| Codex | SessionStart, UserPromptSubmit, Stop, SessionEnd, Interrupt, PermissionRequest | Native facts only; no Claude-style StopFailure/Notification event is assumed |

Codex's local schema also lists pre/post-model, pre/post-tool, compaction and subagent events; they are not collected here. Claude has additional events, including TaskCompleted for its own task machinery. Neither native TaskCompleted nor SubagentStop is interpreted as CrewMoor business completion. Subagents do not enroll a new main instance. A repeated SessionStart for the same session may be recorded with its source; it does not create another instance or mean ready. A changed session is rejected rather than silently adopted.

All listed events have automated synthetic tests or a supported schema path. The first synthetic chain used Claude, then Codex was added. One separately authorized actual Claude path is recorded below; the remaining native signals and real Codex/skill paths are unverified. Installation itself grants no new model-call permission.

## Native user-level installation

CrewMoor installs user-level hooks in `$CODEX_HOME/hooks.json` (default `~/.codex/hooks.json`), `$CLAUDE_CONFIG_DIR/settings.json` (default `~/.claude/settings.json`), or the Antigravity CLI path below.

The installed Herdr scripts identify Claude integration v11/Codex v10 and explicitly tell users to add independent hooks alongside them. Their reporting is gated by Herdr identity/environment. Existing user files contain both Herdr and Orca entries. Orca 1.4.240's installed scripts are `~/.orca/agent-hooks/{claude,codex}-hook.sh`; they gate on Orca pane/endpoint metadata and exit without it. Their HTTP/spool transport is not copied. CrewMoor follows only the coexistence/owned-handler pattern and uses a Rust file record directly.

Build into a dedicated target and put the binary at a durable path before installing. Each plan prints only the exact CrewMoor handler changes and target path; it does not print other settings. Its private `before.json` is an exact backup, `after.json` is the proposed full file, and `plan.json` contains the reviewable owned changes. These files can contain private existing configuration and must not be published.

```text
crewmoor feedback hooks plan claude install /absolute/registry /absolute/durable/crewmoor /absolute/new-plan-dir
crewmoor feedback hooks apply /absolute/new-plan-dir
```

Use `codex` for the second native file. Installation appends one marked handler for each collected native event. Existing Herdr/Orca handlers, shared matchers, unrelated settings and permissions are preserved. Reinstall/update uses the same commands with a fresh private plan directory; identical installation does not duplicate or rewrite the native file. Uninstall plans use `uninstall` and remove only the reserved exact command prefix `: crewmoor-feedback-v1; exec ` together with the CrewMoor status label; they leave unrelated handlers and shared group metadata intact.

```text
crewmoor feedback hooks plan claude uninstall /absolute/registry /absolute/durable/crewmoor /absolute/new-remove-plan
crewmoor feedback hooks apply /absolute/new-remove-plan
crewmoor feedback hooks rollback /absolute/new-plan-dir
```

Apply refuses a changed native file or a modified proposal; rollback refuses later edits. Writes use a private temporary file, atomic rename and preserved permissions. This is a short config edit, not a config-management daemon; avoid concurrent external config edits during apply. No trust-state, `.env`, proxy, shell or service configuration is changed.

Codex's `features.hooks` is enabled on this machine. New/changed definitions require native `/hooks` review and trust before they run. CrewMoor does not write `[hooks.state]`, reuse an old trusted hash or pass `--dangerously-bypass-hook-trust`. If managed policy blocks user hooks, status stays unknown. Any native review/reload or user action must be completed explicitly; no existing service is restarted automatically.

### Antigravity CLI

Use `antigravity` as the Agent in the install commands and registration JSON.
The plan targets `$ANTIGRAVITY_CLI_CONFIG_DIR/hooks.json`, or
`~/.gemini/config/hooks.json` by default. Its named `crewmoor-feedback-v1` block
can coexist with Herdr's own entry. Use a fresh plan directory for each install
or uninstall, and the original applied plan for rollback.

For a TUI or App/core standalone launch, set `feedback_instance` to the ID
returned by `feedback register`. CrewMoor records `SessionStart` and `Stop`
from Antigravity's native `conversationId`. The new conversation's first
`SessionStart` associates the instance. A `Stop` may record `fullyIdle` and
`continuationActive`, and does not mark the task complete; all `Stop` events
stay in the local journal and are not forwarded unless the session changed.
Only an explicit `fullyIdle: false` indicates ongoing work for Antigravity TUI
working-state tracking (`continuationActive: true` only indicates the turn was
triggered by an earlier Stop Hook, so `fullyIdle: true` or missing `fullyIdle`
ends the prior working state). The Stop callback returns the native `stop`
decision, which lets the execution loop end.
[Google Hooks reference](https://antigravity.google/docs/hooks#antigravity-cli).

Team roles also use `PreInvocation` to verify root session identity (recording
`session-rejected` and forwarding worker halts on any root session change,
including when the first input is a ticket) and to claim the envelope for an
explicit `crewmoor message send` ticket. All three installed Antigravity Hook
entries (`SessionStart`, `Stop`, `PreInvocation`) specify a 10 s outer timeout
so halt notifications (8 s default shared forwarding deadline, 6 s claim wait
cap) have headroom to revoke unclaimed tickets, record unconfirmed notes and
return their native JSON response. Apply a fresh `antigravity install` plan if
an older CrewMoor block lacks `PreInvocation` or still uses shorter 2 s / 6 s
timeouts. Run that plan with the `feedback_registry` used by the team.
Controlled context compaction (`crewmoor team compact TEAM_DIR ROLE`) relies on
these native `Stop` (`fullyIdle: true`), `PreInvocation`, and unchanged-session
facts; on `agy 1.5.32`, `/compact` triggers `PreInvocation` with ordinary
`lastUserInput: "/compact"` and finishes with an idle `Stop` on the same
`conversationId` without changing the registered session or triggering
`session-rejected`.

## Task and instance ownership

Global Hook installation is not permission to collect every session. Register a task using an example JSON with real team/role/task, optional diagnostic `agent_version`, canonical cwd and evidence class:

```text
crewmoor feedback register /absolute/registry /absolute/registration.json
```

This creates one private UUID instance and returns its context. Set only the routing metadata `CREWMOOR_FEEDBACK_INSTANCE=<returned-instance>` when starting that task's Agent through its native environment capability. This key selects a previously registered task, not another Hook config. Agent/model startup still requires its own authorization. Issue #2 launch receipts and current containers are not modified by registration.

Without that marker, the global callback returns a neutral response without reading stdin or opening session records. An invalid/unregistered marker or wrong Agent kind is rejected before stdin is read and creates no journal record or session association. Direct ingest uses the same Agent/instance guard before parsing native input. Association uses the registered instance marker, Agent kind and immutable native session ID. If the context has no pre-known session, only its first main SessionStart, with canonical cwd equal to the registered launch cwd, can bind the native ID; no prompt/Stop or subagent SessionStart guesses it. Once a session is known, its events can arrive from a parent, child or other current directory, including a directory that no longer exists. Session comparison still happens under the journal lock, and another native session is never adopted. A pre-known session can also carry an explicit Agent/skill report even if no Hook arrived. This is local trusted task routing, not cryptographic attestation of the caller.

Checked on 2026-11-03 against Claude Code 2.1.316's installed input schema and the [official common input fields](https://code.claude.com/docs/en/hooks#common-input-fields): `cwd` is the current directory when the hook runs, while `session_id` identifies the session. The [official Codex Hooks guide](https://learn.chatgpt.com/docs/hooks) and [0.166.0 native Stop input schema](https://github.com/openai/codex/blob/rust-v0.166.0/codex-rs/hooks/schema/generated/stop.command.input.schema.json) likewise provide `session_id` and `cwd`. Neither cwd nor transcript path is used as a continuing session identity; transcripts are never opened.

The callback reads native JSON on stdin, keeps the event name, native session ID and event-specific metadata, and appends a short JSON record with receipt time. It drops prompt, last assistant message, transcript paths, tool inputs, background task contents and all other fields. Failed or unassociated feedback returns a neutral response. Failures may print a generic diagnostic; work is not replayed. A busy local record lock fails this one callback rather than starting a queue or recovery loop.

Error handling is event-specific: `PostToolUseFailure.error` is free-form tool output and is never recorded; only `error_present` is kept. For `StopFailure`, only the documented kinds `rate_limit`, `overloaded`, `authentication_failed`, `oauth_org_not_allowed`, `account_on_hold`, `billing_error`, `invalid_request`, `model_not_found`, `server_error`, `max_output_tokens`, `cloud_credential_error`, `unknown` are stored. Missing/unrecognized kinds become the fixed value `unknown`; error details and rendered error text are discarded. An `error` field on any other event is ignored.

### Session change record (Issue #15)

When an event or explicit report for a registered instance carries a different
session, the event is still refused and one `source: session-rejected` record is
appended with the new session id, the native `source` (for example `clear`),
which entry it came from and the associated session. `feedback show` exposes it as
`latest_session_rejection`; it is never a business report and never changes the
associated session. `latest_business_report` now selects only `*-report` records.

### Refused Hook input (Issue #39)

For a registered instance with matching Agent kind, refused input writes a separate `source: hook-rejected`
fact visible in `events` and `latest_hook_rejection`. It contains only an allowlisted
event name (or `unknown`), receipt time and a fixed `native.reason` category such as
`initial-cwd-mismatch`, `session-unbound`, `invalid-input`,
`invalid-session`, `invalid-metadata`, `subagent-enrollment`, `uncollected-event`,
`association-unavailable`, `input-unreadable` or `input-too-large`. Its session is
empty and its summary is null. Raw payloads, cwd/transcript paths, prompts and
free-form errors are not copied into this notice. It neither binds a session nor
changes the latest native event/business report, halts a team or forwards a Stop.
Foreign-session input still follows the separate session-rejected halt path.
Operational ingest failures, including a busy/unwritable journal, emit a generic
diagnostic; no successful record or forwarding is claimed when appending fails.

## Explicit business reports and viewing

Agents and skills report only facts they can substantiate; an explicit `complete` report is their assertion, not a conclusion inferred by CrewMoor. Summaries are supplied intentionally and must not contain credentials or full conversations.

```text
crewmoor feedback report /absolute/registry INSTANCE NATIVE_SESSION agent progress "Implementation complete; validation pending"
crewmoor feedback report /absolute/registry INSTANCE NATIVE_SESSION skill complete "Requested change validated and handed off"
crewmoor feedback show /absolute/registry INSTANCE
crewmoor feedback show /absolute/registry INSTANCE --summary
crewmoor feedback repair /absolute/registry INSTANCE
```

### Zero-write streaming summary (`feedback show --summary`, Issue #125)

`crewmoor feedback show REGISTRY INSTANCE` without flags keeps its full legacy
output (including the `events` array). Passing `--summary` switches to a
strictly zero-write, lock-free, single-pass streaming summary that works on
read-only directories, instances without `operation.lock`, and standalone
registered instances without a `TEAM_DIR`:

- Never calls `Lock::acquire` or creates/modifies any file.
- Streams completed (`\n`-terminated) lines in constant memory without building
  a full `Vec<Event>`, omitting `events`, raw `native` objects, business report
  `summary` bodies, startup args, ticket bodies, and credentials.
- Resolves `native_session` via read-only `feedback::registered_session`
  (covering Hook `SessionStart`, OpenCode `native-api`/`native-sse`, and
  explicit registrations) and reports `latest_native_event` (event name, source,
  timestamp, and tri-state `fully_idle: true|false|null` extracted strictly from
  native Hook `Stop` events) strictly for events matching that registered session.
- Separates halt evidence (`halt.status`: `halted` only when
  `session-rejected.flag` exists or a `native-hook` `session-rejected` record is
  present, matching `require_unchanged`; `unknown` when corrupt/unreadable data
  prevents ruling out a halt; `not_halted` otherwise) from non-halt
  `latest_report_session_rejection` and `latest_hook_rejection`.
- Reports an unterminated trailing line as `journal.unterminated_trailing_line: true`
  without treating it as corrupt; when a completed line is corrupt, outputs all
  available facts, `journal.corrupt_line`, `incomplete: true`, preserves any
  confirmed halt evidence (or marks `halt.status: "unknown"`), and exits
  non-zero. Exit code `0` means only that the read-only query completed, not
  dispatch permission, and `Stop` never proves business completion.
- Duplicate or unknown options (for example repeated `--summary`) are rejected.

### Partial-append boundary protection and explicit repair (Issue #61)

Under `operation.lock`, each journal append rolls back any partial bytes written
when the write fails (for example on `ENOSPC`) and surfaces both the write error
and any secondary rollback error. If a prior crash left an unterminated trailing
fragment in `events.jsonl`, the next normal append inspects the tail before
modifying the file: complete valid `Event` objects (such as a `session-rejected`
record missing only its trailing `\n`) are preserved verbatim with newline
boundaries restored via atomic replacement; an unrecoverable tail whose top-level
`source` is `"session-rejected"` or a truncated prefix of it is refused without
truncating when `session-rejected.flag` is absent; other confirmed non-rejection
partial tails are quarantined under `instances/<instance>/quarantine/partial-tail-*.raw`
(mode `0600`, file and parent directory synced) and truncated back to the last
complete newline boundary before writing the new event, preventing a new Hook
event from being spliced onto a half-written line.

Regular readers (`feedback show`, `require_unchanged`, `message send`, and
`latest_*` queries) share the same strict per-line `Event` validator (including
string `native.from` validation for `session-rejected` records) and never
silently skip completed malformed lines—`session-rejected` is a halt safety
boundary. When a corrupt line is encountered, CrewMoor fails closed before any
native message submission and reports the exact `events.jsonl` path, 1-based
line number, `session state unknown`, and the explicit repair command:

```text
crewmoor feedback repair /absolute/registry INSTANCE
```

`feedback repair` performs a read-only check first: if `events.jsonl` is absent
or already clean (regular file with all valid completed lines and no trailing
fragment), it returns `repaired: false` with zero writes and without creating
`operation.lock`; non-regular files (such as FIFOs) are explicitly refused. When
repair is needed, it acquires `operation.lock`, re-reads `events.jsonl`, writes
the original backup and raw quarantined fragments under
`instances/<instance>/quarantine/repair-<ms>-<id>/`, preserves all intact lines
byte-for-byte, and recovers verbatim complete `Event` JSON objects (including
back-to-back complete records missing a newline such as a complete
`session-rejected` followed by `Stop`, unterminated complete records missing
only `\n`, or complete trailing events spliced onto an incomplete prefix)
without fabricating missing fields. If an unrecoverable fragment has top-level
`source` equal to `"session-rejected"` or a truncated prefix of it (ignoring
nested objects and non-`source` body text such as `agent-report` summaries) and
neither `session-rejected.flag` nor any retained `native-hook`
`session-rejected` event exists, `repair` saves forensic evidence
(`repaired: false`) and refuses to replace `events.jsonl` so halt safety is
never silently cleared. Otherwise it atomically replaces `events.jsonl`
(syncing both the staged file and parent directory) and writes `report.json`
with `repaired: true` only after replacement succeeds. It never modifies
`context.json`, `native-session.json`, `session-rejected.flag`, or `binding.json`,
and never resends messages or rebinds sessions.

Allowed report types are `ready`, `progress`, `complete`, `blocked`; sources are `agent` or `skill`. Unknown/mismatched session, unsupported native event or missing evidence does not become successful business completion. Registration distinguishes operator-declared `synthetic` and `native` evidence; a declaration alone does not prove a real model ran. Audit/acceptance must identify the actual native invocation and authored report separately. No queue, continuous monitoring, workflow state machine, container-specific semantic state or automatic task retry is involved.

Issue #6's [first-step report forwarding entry](feedback-forward.md) explicitly
records one new authored report and transfers that exact fact to the bound
Business reports written via `feedback report` stay local; worker→dispatcher business
handoffs use `crewmoor message send`. A bound worker's native `SessionEnd` and
session-rejected halt events use the separate [Hook forwarding](hook-forward.md) path;
all `Stop` events, unbound roles and the dispatcher's own events stay local. Neither
path infers business completion from a native event.

All forwarded system notices use slim compact single-line JSON with `feedback_view`,
a short label in `message.content`, and no repeated `recipient_constraints`. Ordinary
JSON-looking content is never used to select this presentation.

## OpenCode v2 native API facts

OpenCode uses [the native session API and exact-session SSE](opencode.md), not
Codex/Claude user hooks. The actual session.create response establishes its
immutable main session; no SessionStart or Stop is synthesized. Raw native
execution/retry/permission/form data and actual event names are retained in the
same journal, with source native-api/native-sse and the existing versioned
feedback_view. Other sessions are not silently associated. A volatile stream gap
is unknown, without replay. Herdr's official root/subtree report and core's OSC
terminal aggregate retain their own scope; neither changes the API binding when
the user browses another page. Business reports and real authored receipt remain
separate from native admission or a turn ending.

## Recorded real Claude path

Tested source `15f73eae66ea71c5bba02cca178da5114ebbeeaf`, tree `279bdbb937da476719e5d2771347a4888b125216`, independently passed code/automatic audit (460 functions, max CRAP10, 25 quality +58 business tests). Its exact stable callback SHA256 is `bb277dde4366145175158b3439bfacb89de379289706df4464c3c31370b7e497`. It was atomically installed; native Hook definitions, Herdr/Orca entries and Codex trust configuration stayed unchanged.

On 2026-11-01 the user specifically authorized one direct Claude2.1.316 print-mode invocation for a bounded 2+2 task and authored feedback. It used global user Hooks, with only the routing metadata on the child. Team `issue4-test`, role `feedback-probe`, task `crewmoor-issue-4-001`, instance `dbd88917cf8c407cb4a833739dd9ec4b`, native session `7e736077-3092-414a-944f-bb119060931f` matched throughout.

- Actual native callbacks: `SessionStart` (startup), `UserPromptSubmit`, `Stop` (`stop_hook_active=false`), `SessionEnd` (other).
- Actual model-authored `agent-report` entries: ready (task loaded), progress (computed2+2=4), complete (answer and requested feedback submitted). These are distinct from Stop/session/process termination; the Rust driver did not fabricate them.
- One invocation, four model turns, exit0; client-estimated costUSD0.0509416, not a billing guarantee. No retry/trust/auth bypass. The child and driver exited; the dedicated empty cwd was removed after a no-file-user check. No containers/GUI/server objects were created or stopped. Plugin child exits were not individually fingerprinted.

The record view remains `agent_state: unknown`. The feedback journal/view does not contain raw prompt/transcript/assistant/tool/error bodies or credentials; full model stdout and raw stderr bodies were not retained. The prepared test prompt is intentionally retained under `~/.local/state/crewmoor/batches/crewmoor-issue-4-001/real-plan-002/prompt.txt` for review. Whitelisted records and explicit summaries remain under `~/.local/state/crewmoor/feedback/instances/dbd88917cf8c407cb4a833739dd9ec4b`. Plan, authorization, invocation results and checksums are retained under `~/.local/state/crewmoor/batches/crewmoor-issue-4-001/real-plan-002/`; the exact callback artifact is at `~/.local/state/crewmoor/batches/crewmoor-issue-4-001/artifacts/crewmoor-feedback-error-fix`, and its installation receipt is at `~/.local/state/crewmoor/batches/crewmoor-issue-4-001/user-callback-update-15f73ea.json`. Independent saved-evidence review was requested; it requires no new live invocation.

Claude failure/notification/permission/tool-failure events were not deliberately triggered. Codex native trust/events/model reports and real skill-authored reports remain unverified. No TUI/core/App live coverage is claimed by this direct user-level test, and no Issue #2 acceptance was reopened.
