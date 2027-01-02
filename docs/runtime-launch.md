# Minimal Agent startup and owned cleanup

Issue #2 selects Herdr TUI or core, cwd, team/role and Codex or Claude. It records request admission separately from actual process evidence, returns the native target, and ends only resources it created. All Agent semantic status is `unknown`: hooks belong to another Issue. Container ready/idle/working values, terminal output and process existence never become Agent status or business completion.

OpenCode v2 extends these container paths with a foreground native stdio lease
and [fixed-session API transport](opencode.md), tested against OpenCode 2.2.5,
Herdr 0.9.5 and hc 0.1.17. Its recorded OSC/Herdr reports keep their native scope;
they are not process-derived Agent state. The Issue #2 version table below is the
historical baseline, not a claim that core remains installed at 0.1.15.

## HostAdapter boundary, CapabilityMatrix & Schema v2 (Issues #153, #154)

All Herdr TUI, Herdr Core, and Orca execution differences are consolidated behind the static
zero-overhead `HostAdapter` enum (`src/host/mod.rs`, `src/host/herdr_tui.rs`,
`src/host/herdr_core.rs`, `src/host/orca.rs`) without introducing a dynamic plugin framework. Each
`(HostAdapter, AgentKind)` pair exposes an explicit `CapabilityMatrix`
(`src/decisions/capability_matrix.rs`, formally verified in `CMRA` v4 /
`rattle-authority/capability_matrix`, opcodes `0x60..=0x65`) declaring:

- `session_integrity`: `pre_invocation_atomic` (Antigravity ticket + PreInvocation Hook) vs `pre_submit_check`
- `idle_gate`: `native_if_idle` (Herdr Core `--if idle`) vs `hook_only` (Herdr TUI and Orca) vs `none` (Herdr OpenCode)
- `tool_policy_host`: `fail_closed`
- `context_meter`: `native_step_tokens` (Antigravity transcript) vs `unknown`
- `intake_idempotency`: `at_most_once` (plain PTY Herdr TUI/Core × Codex/Claude, OpenCode v2 HTTP prompt API without server idempotency keys, and legacy Orca `provider: old-host`) vs `receiver_dedup` (Antigravity `agy-tickets/` + `PreInvocation` atomic `(binding_id, message_id)` ledger, and modern Orca `v1.4.329+` × Codex/Claude/Antigravity with `terminal.prompt-delivery.v1` and `--retry-request`)
- `endpoint_identity`: `unix_socket_inode` (Herdr TUI/Core) vs `runtime_handle` (Orca `terminalHandle` + `incarnationId`)
- `has_delivery_hold_window`, `supports_native_working_report`, and `supports_interactive_compact`

Read-only `crewmoor team status --json` exposes each role's resolved `capabilities` matrix
without mutating any files. Persisted `Config`, `Team`, `Record`, and `message::Binding`
documents use `schema_version = 2` with nested host envelopes (`host_spec`, `host_placement`,
`host_state`, `host_binding`, `host_member`) and strict `#[serde(deny_unknown_fields)]` v1
read-adapters; see [schema-evolution.md](schema-evolution.md).

## Orca Runtime (`runtime = "orca"`, `orca-ide v1.4.329+`, Issue #154 / #23)

`HostAdapter::Orca` (`src/host/orca.rs`) integrates CrewMoor with a live Orca runtime via the
official `orca-ide` CLI (`v1.4.329+`) with **no local Unix socket**:

| Primitive | Official `orca-ide` CLI chain |
|---|---|
| Discovery / connect | `orca-ide status [--environment <sel>] --json` (verifies `result.runtime.reachable == true`, `state == "ready"`, captures `runtimeId` and `terminal.prompt-delivery.v1`) |
| `spawn` | `orca-ide terminal create --worktree <sel> [--environment <sel>] --title <label> --command <isolated_cmd> --json` (records `handle`, `incarnationId`, `worktreeId`, `ptyId`, `tabId`, `executionHostId`) |
| `inspect` / `guard` | `orca-ide terminal show --terminal <handle> [--environment <sel>] --json` (verifies handle, `runtimeId`, `incarnationId`, `worktreeId`, `ptyId`, and live writable state) |
| `deliver` / `/compact` | `orca-ide terminal send --terminal <handle> [--environment <sel>] --text <payload> --enter --wait-submit 2 --json` (separates `input_accepted` vs `turn_started`; refuses `agent_prompt_blocked` pre-submit without auto-answering; handles `provider: old-host` cleanly; supports Orca-issued `--retry-request <uuid>`) |
| `terminate` | `orca-ide terminal close --terminal <handle> [--environment <sel>] --json` (closes ONLY the single owned terminal handle, never `--all` or user workspaces) |

Key Orca guarantees (`AGENTS.md` §1–§3):

- **Honest Hook-only idle gating**: `idle_gate` is strictly `hook_only` for every Agent on Orca. `orca-ide terminal wait --for tui-idle` observes terminal prompt readiness, NOT native Agent state, and is never treated as `native_if_idle`.
- **Honest `old-host` downgrade**: modern Orca hosts advertising `terminal.prompt-delivery.v1` declare `intake_idempotency = receiver_dedup`; legacy hosts lacking it or reporting `provider == "old-host"` automatically downgrade to `at_most_once` and fall back cleanly when `--wait-submit` is refused pre-write.
- **Strict subprocess isolation**: launch commands wrap the Agent with `cd <cwd> && exec /usr/bin/env -u ...` stripping leaked `HERDR_*`, `HC_*`, `ORCA_ENVIRONMENT`, `ORCA_PAIRING_CODE`, `CREWMOOR_*`, and `TOOL_RULE_HOOK_*` variables while preserving user auth, `PATH`, proxies, and Orca's own pane hook variables (`ORCA_PANE_KEY`, `ORCA_AGENT_HOOK_*`) without modifying global configs or `~/.codex/.env`.
- **Hook coexistence**: CrewMoor's marked hook installer (`crewmoor feedback hooks`) coexists peacefully alongside Orca's managed hooks in `~/.codex/hooks.json`, `~/.gemini/config/hooks.json`, and `~/.claude/settings.json` without clobbering Orca entries.

## Official interfaces first

The [official TUI LLM index](https://herdr.dev/llms.txt) currently pins stable 0.9.5. Installed help/skill/schema and versioned [automation documentation](https://github.com/herdrdev/herdr/blob/v0.9.5/docs/next/website/src/content/docs/agent-automation.mdx) were checked before this simplification. The historical Issue #2 inspection used `hc 0.1.15`; #59 checked installed `hc 0.1.17`, including its own `--skill` and schema. The table below retains the historical paths/versions. Online defaults may be newer than installed software.

| Runtime | Minimal native chain |
|---|---|
| TUI 0.9.5 | private server → workspace create (label: team) → returned tab/root pane → tab/pane rename (role label) → agent start TEAM-ROLE → one process-info → pane close → empty owned workspace close |
| core 0.1.15 | private named Unix-socket core → run → returned terminal → get → kill/rm |
| App on core 0.1.15 | confirmed target + project cwd → recorded project IDs (or explicit existing IDs) → run with keep/adoption labels → get → owned kill/rm; host retained |

TUI calls `agent start NAME --kind codex|claude --pane RETURNED_PANE --timeout 5000 -- AGENT_ARGS`. Its existing shell-busy handling and internal readiness wait are reused. CrewMoor does not add a busy loop, ready gate or status adapter. This installed CLI has a two-second busy-retry window; that is not an end-to-end two-second deadline. A slow/unavailable shell may still produce an unknown launch. `NAME` is team-scoped (`<team>-<role>`, or `<role>-<team hash>` beyond Herdr's 32-byte `[a-z][a-z0-9_-]{0,31}`), so two teams with the same role names never collide in one server. The created workspace is labeled with the team (or `workspace_label`), never the owner UUID; its tab and pane carry the role label.

The official start request runs the kind's executable name plus passed arguments ([server implementation](https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/agents.rs#L185)); it has no executable-path override. Configuration specifies an absolute executable `agent_executable` checked with `is_executable` at preflight (no Agent version equality gate; optional `agent_version` is historical metadata only) and resolves/captures its kernel executable image `(st_dev, st_ino)` and cwd at launch. Single-instance `crewmoor launch` also performs one bounded best-effort pre-launch CLI `--version` observation recorded in `record.json` (`observed_agent_cli_version`, `None` on failure/timeout) without modifying any caller-owned `Registration`. An unexpected executable is not adopted.

On this machine the existing Codex alias already supplies `--no-daemon`. The TUI example passes only `--no-alt-screen`; it does not repeat the alias flag. Tool rule selection adds no startup flags and keeps this native chain. A plain installation without that alias can explicitly configure `--no-daemon` when needed by its verified native launch mode. Core invokes the configured canonical executable directly and retains its existing `--no-daemon` once, including guarded launches. Claude never receives Codex flags. Ordinary `agent_args` retain their Agent-specific whitelist. Optional `initial_prompt` uses Codex/Claude's interactive positional prompt or OpenCode's fixed-session interactive `--prompt`, once on native startup before binding. Its CrewMoor input limits and persistence/secret warning are documented in [team initialization](team-launch.md#optional-initialization-with-initial_prompt). No authorization text or authentication command is generated. TUI rejects control bytes as its official API does. The container performs argument quoting; CrewMoor no longer builds shell command strings.

## Build and use

Linux, latest Rust stable, edition 2024; no MSRV fallback:

```sh
CARGO_TARGET_DIR="$PWD/target" cargo +stable build --locked --bins
CARGO_TARGET_DIR="$PWD/target" cargo +stable run --locked --manifest-path tools/quality/Cargo.toml -- verify
```

Every invocation uses its own absolute target directory, inherited by all Cargo/LLVM children. Root `Cargo.toml` is a business crate, not N/A. Fmt, zero-suppression policy, Clippy `-D warnings`, actual tests/LLVM coverage and per-function CRAP ≤10 all remain required. No shared target is cleaned.

Choose an example from `examples/` and pin the installed versions. The 2026-11-05 #59 inspection found TUI 0.9.5, hc 0.1.17, Codex 0.166.0, Claude 2.1.318 and OpenCode 2.2.5. Codex/Claude accept `--model`; only Codex accepts `-m`, `--no-alt-screen`, `--no-daemon`, `-a`/`--ask-for-approval` (`on-request`, `never`) and `-s`/`--sandbox` (`read-only`, `workspace-write`, `danger-full-access`). OpenCode uses [native session model options](opencode.md#configuration), not a root `--model` flag. These installed CLI facts do not establish an arbitrary running server's version; check the selected endpoint separately.

```text
crewmoor launch /absolute/config.toml /tmp/fresh-state
crewmoor inspect /tmp/fresh-state
crewmoor stop /tmp/fresh-state
```

State must be new, absolute and ≤45 bytes for Unix socket paths. Private mode binds each team to one randomly named instance. Optional [App binding](app-launch.md) selects a confirmed existing target (inline or `app_target` file) and owns only its terminal. With both space/tab IDs omitted, core-id + canonical cwd identifies the persisted project placement; no manual Space setup or ID lookup is needed. Explicit existing IDs remain supported. Keep one store per installation. The receipt records team/role, project ownership/IDs, container/native handle, admission and verified process facts; configured role is not invented native evidence.

A startup intent is saved before the single native startup call. Native/version calls have a ten-second bound plus at most one second to reap their own timed-out CLI. Native error/timeout is unknown admission and never triggers another CrewMoor startup call. TUI performs one process-info observation even after the CLI reports a startup error; core uses its returned address and a full get. Neither command exit 0 nor `accepted=true` proves an Agent process. `process_verified` is only resource evidence. No terminal content, unrelated foreground argv or native semantic status is stored.

## Antigravity CLI

Use `agent = "antigravity"` (alias `"agy"`) with `crewmoor launch`. The
[TUI example](../examples/tui-antigravity.toml) uses `herdr agent start --kind agy`
on the returned pane. For core, set `runtime = "core"` and pin the `hc` path and
version. Core starts the configured `agy` executable in the returned terminal.
To place it in Herdr App, also set `app_target` as shown in the
[App launch guide](app-launch.md). Use the launch state directory with
`crewmoor inspect` and `crewmoor stop`.

`agent_version` is optional diagnostic metadata (omitted by default) and is not
compared against `agy --version` during launch. CrewMoor accepts
`--model`, `--effort`, `--mode`, `--add-dir`, `--sandbox`, `--settings`, and
`--dangerously-skip-permissions`. Setting `trust_cwd = true` on an Antigravity or
Codex role explicitly passes session-only folder trust for that role's `cwd`
(`--settings '{"trustedWorkspaces":["<cwd>"]}'` for Antigravity;
`-c 'projects={"<cwd>"={trust_level="trusted"}}'` for Codex) without editing global
user configuration. Setting optional `auto_compact_override` (Antigravity only;
validated as a positive integer such as `"120000"`, positive `K`/`M` shorthand
such as `"120K"`/`"0.5M"`, or `"1%"`..`"100%"`) injects
`AGY_CLI_AUTO_COMPACT_OVERRIDE=<value>` only into that role's child process across
core (`app::child_argv`), TUI (`--env`), and `team rotate`, while `CHILD_MARKERS`
and native launch env sanitization strip any inherited
`AGY_CLI_AUTO_COMPACT_OVERRIDE` from unconfigured roles without modifying global
environment or shared servers. An optional `initial_prompt` uses `agy --prompt-interactive` on single-role
`launch` (or when `CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS=0` in `team start`);
by default `team start` omits `--prompt-interactive` from launch argv
(`defer_initial_prompt: true`) and submits `initial_prompt` once after the
configured settle delay (`CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS`, default
`10000` ms) so `agy` does not race cold experiment refresh and skip
`SessionStart`.
CLI contracts were checked with Antigravity `1.5.22`, Herdr `0.9.5`, and hc `0.1.17`.
[Google CLI reference](https://antigravity.google/docs/cli/reference),
[Herdr automation](https://herdr.dev/tui/docs/agent-automation/).

Use the same Agent kind for a team role. Install the
[Antigravity Hooks](agent-feedback.md#antigravity-cli) with the team's registry
before starting it. The role stays in the native CLI and its
[message delivery](messages.md#antigravity-cli) checks the bound conversation.

## External TUI host (Issue #15)

With `host = { socket, server_version }`, a TUI launch uses the user's existing
server instead of a private one: no boot, `server_owned=false`,
`binding_scope=workspace`, and the owner binding is `<store>/<team>.<role>.json`
so several roles of one team share the server. With `feedback_instance`,
`workspace create` adds `--env CREWMOOR_FEEDBACK_INSTANCE=...`; on an App/core
target the same key goes into `terminal.run` `env`. Codex/Claude may take one
positional `initial_prompt`; OpenCode uses `--prompt` on the actual interactive
child attached to its API-created main session. See [initialization timing and
limits](team-launch.md#optional-initialization-with-initial_prompt).
In a team the dispatcher creates the one team workspace and later roles open
their own labeled `tab create --workspace` tabs in it; an optional
`[host].workspace_id` adds every tab to an existing user workspace instead.
Stop closes only the own pane, and the owned workspace only after its last
team pane, never an external or user-tabbed workspace, and never
calls `session stop`. See [team launch](team-launch.md).

## End only this target

Before a mutation, the stored team binding and server/socket identity must still match. TUI closes only its returned pane after matching pane/terminal/workspace ids. If its returned workspace had no additional pane/tab and is now empty, it also closes that workspace and checks the resulting inventory. User-added panes/tabs keep their workspace intact. TUI does not require the original shell to remain alive, the Agent to remain in a unique foreground, or the entire instance to be exclusive. Core checks its returned address, creation generation and owner/team/launch tuple, then calls native kill/rm for that terminal. There are no raw Agent PID signals.

After target removal, recorded process exit is checked. Only an empty native instance may be stopped, with recorded service/holder exit and socket absence confirmed before binding release. If the user has added resources, only our target is closed: `phase=partial-stop`, instance/binding retained, no server/session stop. Unknown removal, timeout, changed native identity or unconfirmed exit retains evidence/binding. There is no generic recovery or adoption of existing panes; do not retry an unknown operation blindly.

The preceding whole-instance stop applies only to private mode. App mode always retains its external host, even if empty. `server_owned=false`, `binding_scope=terminal` and `phase=target-stopped-host-retained` distinguish confirmed own-terminal removal/recorded Agent exit from a host that remains available. The terminal binding is then released; host/holders/socket and all user layout/resources are left alone. A host remaining alive does not mean the Agent remains alive.

`phase=stopped` describes owned resource cleanup, not Agent task completion or proof that an Agent ever launched. The Agent's prior fingerprint remains as historical evidence; `process_verified=false` after stop and semantic `agent_status=unknown` are explicit. State/cwd/logs are retained, not deleted automatically. This minimal record format is for new instances, not a migration/recovery tool for old held records.

## Environment and acceptance

Future children retain user authentication, tools, HOME/PATH, Cargo/Rustup and all proxy/bypass settings. The explicit native denylist removes inherited developer conversation/tool identifiers, CI/color markers and old routing selectors before establishing fresh instance routing. It does not clear the whole environment, purge all CODEX variables, edit `~/.codex/.env`, alter shell/Orca configuration or restart existing services.

On an existing App/core host, cleaning the client does not clean the core's inherited environment. The launch uses `/usr/bin/env -u KEY ... -- AGENT ARGS` in the single native `terminal.run` argv to remove those inherited launcher markers in the child, retaining the core's fresh native terminal/session scope. A supplied feedback instance is set through the official string env overlay; an old feedback selector is otherwise removed. Host process/core identity checks and owned terminal cleanup remain in force. See [App launch](app-launch.md).

Rust transport tests cover both runtimes × both Agents, official response shapes, unknown admission without resend, target mismatch refusal, partial cleanup with extra user resources, exit/socket evidence, environment inheritance and minimal evidence storage. Synthetic alias tests never execute `gh auth token`.

[Evidence layers](issue-evidence-index.md#issue-2) distinguish 769/v9 history, a1's explicit App Claude case, external native probes, and the accepted bd4/v13 App project Codex and private TUI Claude cases. Issue #2 was accepted and merged; its historical proposals do not authorize another launch. [Issue #4 feedback](agent-feedback.md) is separate from the launch receipt, whose Agent semantic status remains unknown. Old core/user resources remain HOLD.
