# App project placement

This core mode launches Codex, Claude or explicit OpenCode v2 on an existing,
confirmed App connection. OpenCode reuses this placement and environment path
with its [private native endpoint and fixed-session API](opencode.md). Choose a
project cwd and that connection's target profile; no manual Space creation or
space/tab ID lookup is needed. CrewMoor records its own project placement IDs and
sends official keep/adoption labels with terminal.run. The App creates unknown IDs
or reuses their existing layout. Explicit existing-space binding remains supported.
There is no GUI automation, connection creation or inferred Agent status adapter.

## Versioned contract

Inspected core: installed `hc 0.1.15`, offline `hc schema`, source [4a3591aa](https://github.com/herdrdev/herdr-core/tree/4a3591aa835c197f57a5d1b8e8951a75e2a79faa). User-reported Windows App: `0.1.10`; the matching [v0.1.10 official AGENTS](https://github.com/herdrdev/herdr-app/blob/v0.1.10/defaults/AGENTS.md) resolves to `36725d47c89cd19345994363d6d9cdee5c42c80b`. The earlier master reference was `0c1a102`; the matching tag also explicitly supports unknown-ID creation. Installed binary provenance beyond the user's version report is not independently established.

The official chain is equivalent to:

```text
HC_SESSION=EXPLICIT_SESSION HC_SOCKET=EXPLICIT_SOCKET hc run --bg --no-parent --no-notify --keep \
  --name TEAM-ROLE --cwd CWD --label crewmoor-owner=OWNER --label crewmoor-team=TEAM \
  --label crewmoor-role=ROLE --label herdr.space=LOCAL_SPACE --label herdr.tab=LOCAL_TAB -- /absolute/agent [args]
```

`TEAM-ROLE` is the team-scoped terminal name (`<team>-<role>` when it fits hc's
1-32 `a-z 0-9 - _ .`, otherwise `<role>-<7 hex digits of the team name hash>`), so
teams that reuse role names on one core never collide. In a team with project
placement, later roles reuse the dispatcher's project Space and get their own
new Tab ([team launch](team-launch.md)).

App code reconciles labelled live terminals into the machine's layout ([v0.1.10 source](https://github.com/herdrdev/herdr-app/blob/36725d47c89cd19345994363d6d9cdee5c42c80b/src/window.rs#L1954)). Unknown IDs become unnamed spaces/tabs; an existing tab receives a new pane while keeping its focus. `--keep` supports adoption. A machine registered with `--temp` is excluded from App layout; use a persistent user-confirmed connection. CrewMoor neither creates nor changes that connection.

**The implementation does not execute that CLI chain in App mode.** Core's [CLI call](https://github.com/herdrdev/herdr-core/blob/4a3591aa835c197f57a5d1b8e8951a75e2a79faa/crates/herdr-core/src/cli.rs#L214) uses `connect_or_start`, which could start an external host. Instead a small existing-socket transport uses the official [plain JSON-RPC protocol](https://github.com/herdrdev/herdr-core/blob/4a3591aa835c197f57a5d1b8e8951a75e2a79faa/crates/herdr-core/src/client.rs#L212): one JSON-RPC 2.0 request/reply per connection. Launch/stop map `server.status`, read-only `doc.get` for `herdr-app`, and `terminal.run/get/kill/rm`; owned role tab naming (`team rename-tabs` and best-effort on `team bind`) uses CAS `doc.set` on `herdr-app` strictly for already-adopted tabs whose panes belong solely to this team. No fallback, service start/stop or space/pane layout fabrication is allowed. Read/write timeouts are ten seconds and replies are bounded to 1 MiB. Offline `--version` preflight still checks the installed binaries without starting a service.

## Project configuration

Save an already-confirmed target once, using [app-target.toml](../examples/app-target.toml). These are connection facts, not values guessed from a machine alias. For subsequent projects select that file through `app_target` and set `cwd` in the [Claude](../examples/app-project-claude.toml) or [Codex](../examples/app-project-codex.toml) startup configuration:

```toml
cwd = "/absolute/project"
app_target = "/absolute/crewmoor/targets/vps.toml"
```

The target file contains session/socket/core-id/machine. **Omit both space_id and tab_id** for project placement. The ordinary entry remains `crewmoor launch CONFIG FRESH_STATE`; inspect/stop use that same state. Target configuration is resolved before connecting; the receipt keeps the resolved snapshot, so editing a profile does not retarget an existing receipt. Supplying both `app_target` and an inline `[app]` is rejected.

`store/projects/index.json` records a project UUID and its local space/tab UUIDs, keyed by the confirmed core-id plus canonical cwd. A short file lock and atomic replacement keep concurrent creation from losing that association; contention/error withholds the request without waiting or recovery. IDs are persisted before the single Agent request and also returned in the receipt's `project` field. Automatic terminals carry a `crewmoor-project` label in addition to owner/team. Different aliases/symlink spellings of the same core/project reuse the record; different canonical directories or core identities get separate records.

Only this ownership record causes reuse. CrewMoor does not scan display names, directory labels or old native-probe spaces to adopt a same-named user Space. New IDs are checked for collision before recording, and unknown IDs are deliberately passed to native adoption. A zero-version missing document is treated as empty, as the App does. Invalid/duplicate records are not discarded to manufacture a new association. Preserve the store: deleting it loses the mapping. If the App has removed an empty project layout, the recorded IDs can be recreated by native adoption on a later explicitly requested launch. Stop never deletes the project record or explicitly deletes its Space/tab.

Space IDs are not display names. The App derives unnamed labels from its first terminal's project/folder, while unnamed tabs are numbered or fall back to terminal titles. For `runtime = "core"` teams, `crewmoor team rename-tabs TEAM_DIR` (and best-effort on `team bind`) updates `tabs[].name` in `herdr-app` via optimistic-lock CAS `doc.set` using each role's `label` (default `<role> · <agent>`), strictly when the adopted tab contains that role's launched terminal and no foreign terminals. Space names remain untouched; if a precise space name is later required, the matching version documents `herdr-app do space.rename --id <qualified-space-id> --name <name>`.

## Explicit existing-space configuration

Add an `[app]` table to a core configuration, as in [the non-runnable template](../examples/app-claude.toml). No default core, space or tab is inferred:

```toml
[app]
session = "user-session"
socket = "/absolute/existing/core.sock"
core_id = "user-confirmed-core-id"
machine = "user-machine"
space_id = "existing-local-space-id"
tab_id = "new-or-existing-local-tab-id"
```

Use the stable session/socket already connected by the App. `server.status` must match the configured core id, installed core version and recorded server fingerprint. StatusResult has no session field: the session is explicit routing intent associated with that socket by the user, not invented server evidence. `machine` is the App client's connection name, not a request to route the server to another machine.

Space/tab IDs are machine-local. An ID prefixed with exactly the configured `machine/` is accepted and that prefix alone is removed; another prefix or an additional slash is rejected ([v0.1.10 mapping](https://github.com/herdrdev/herdr-app/blob/36725d47c89cd19345994363d6d9cdee5c42c80b/src/mirror.rs#L65)). Both IDs are required in this explicit mode; a half-specified pair is rejected. The shared launch/team/generation policy uses read-only `doc.get {name: "herdr-app"}` to require the selected space and a valid layout. The tab may already exist or be new; the connected App adopts the native labels and creates a new unnamed tab as needed. A mistyped valid tab ID creates an extra tab. After the owned terminal ends, the App removes an empty new tab. CrewMoor does not write the layout or explicitly delete tabs/spaces. Missing explicit spaces still withhold the request, and project placement with both IDs omitted keeps its existing behavior. Do not delete/reassign selected IDs during launch.

Core 0.1.17+'s `terminal.run.env` is a string overlay on the service environment, not a null/unset interface ([matching RunParams](https://github.com/herdrdev/herdr-core/blob/ce87721557176f6cddaac1c7aefbf76929923263/crates/herdr-core/src/api/types.rs)). App launches therefore use a single direct argv chain: `/usr/bin/env -u KEY ... -- /absolute/agent [args]`. The explicit `app::CHILD_MARKERS` list removes inherited developer conversation/tool identifiers (including Codex and Antigravity session markers and `AGY_CLI_AUTO_COMPACT_OVERRIDE`), old launcher selectors, `OSC7577_TOKEN` (injected by core 0.1.23+, which causes Codex to set `PR_SET_DUMPABLE=0` and block `/proc/<pid>/exe`/`cwd` kernel inspection), and CI/color flags in that child. A new feedback instance is overlaid through the official env map; without one, the inherited feedback selector is removed; an Antigravity role configured with `auto_compact_override` receives `AGY_CLI_AUTO_COMPACT_OVERRIDE=<value>` directly via `app::child_argv` after `-u` stripping so unconfigured roles stay isolated. No shell, environment dump, host rewrite or service restart is involved. `/usr/bin/env` must be executable before launch. Authentication, CODEX_HOME, ANTIGRAVITY_CLI_CONFIG_DIR, tools, PATH/HOME, proxy/bypass settings and the core's own terminal/session routing remain intact. Server/holder process and core identities are still checked; these removable markers no longer reject the whole host. Native target verification checks the exact wrapper argv as well as owner/team/creation identity, while kernel inspection still verifies the actual Agent executable/cwd. The old held core is never a target.

## Location, input and stop

The receipt records the external session/core, `server_owned=false`, `binding_scope=terminal`, returned local address and the client-qualified `app_terminal` such as `user-machine/t7`. Configured App target is an intended route, not proof that a Windows UI adopted it. Codex uses its canonical executable plus `--no-daemon` once; Claude uses its own canonical executable and whitelisted native arguments. Optional `initial_prompt` appends the literal interactive positional prompt for either; OpenCode uses its fixed API-created session and interactive `--prompt`. Without that field no startup text is added. See [team initialization](team-launch.md#optional-initialization-with-initial_prompt) for the CrewMoor byte/control-character limits, persistence, receipt/guard distinction and no-replay rule. Admission and kernel executable/cwd/process facts remain separate; all Agent semantic status is unknown.

Stop verifies the returned terminal's owner/team/generation/launch tuple, calls native kill/rm on that address and confirms target absence and recorded Agent exit. It **never stops the external server/holder or removes its socket**, even if empty. `target-stopped-host-retained` and released terminal binding report these facts separately. Unknown terminal handle/removal/exit retains the terminal binding and evidence. No other terminal, space/tab or Windows entry is removed.

## User acceptance — stop here until coordinated

1. Choose the project cwd and a previously confirmed persistent target profile. Internal socket/core-id facts can be obtained read-only by the coordinator; the user does not have to find Space/tab IDs. No password/token is needed. Old held resources are not test targets.
2. After exact-candidate audit and specific real-start permission, launch once. The user finds the new/reused project Space, verifies the receipt's same Agent/address and types directly. Record the actually observed display name separately. No `terminal.show`, manual Space creation or Agents-panel gate is needed.
3. Once the user confirms observation/input is finished, run owned stop once. Confirm that terminal/Agent ended while the host, user terminals and space/tab remain. No extra launch is authorized by failure or unknown.

See [the evidence layers](issue-evidence-index.md#issue-2): a1/v11's explicit App Claude case has user-confirmed display/input and owned stop; two later external native auto-Space probes are separate. The new automatic **CrewMoor entrypoint** still requires its own exact-candidate review and newly authorized real acceptance. Synthetic tests and native probes do not replace it.
