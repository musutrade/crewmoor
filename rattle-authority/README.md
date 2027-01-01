# CrewMoor Rattle Authority (`CMRA` v2)

Standalone Bazel / Open Rattle module providing formally verified `#![total]` decision kernels and a pure Linux x86-64 `-O3` ELF (`//cli:crewmoor-rattle-authority`) with an end-to-end `.verdict` certificate and `0` `.axioms`.

## Kernels (`CMRA` v2)

- `//lifecycle` (capability bit 0, `0x0001`, opcodes `0x10..=0x21`):
  - Phase transition & `stop_unstarted` / `operate` non-corruption guards
  - TUI workspace ownership & Core tab ownership / shared-role conflict detection
  - Workers-first `team stop` ordering & post-stop cleanup gating
  - `Config` / `Team` cross-field constraints & Core reserved team name exclusion (`context`, `binding`, `tool-policy`, etc.)
  - `team status` binding consistency (`launch.handle == None` never `Consistent`)
  - `team compact` admission (`--if idle` gating) & pre-write vs unconfirmed error classification
- `//message_protocol` (capability bit 1, `0x0002`, opcodes `0x30..=0x3B`):
  - Single-source `SendOutcome -> (ReceiptCategory, CliDisplayKind)` bijection
  - Monotonic receipt timeline aggregation (`had_accepted`, `had_unconfirmed`, `business_completion == Unknown`) & orphan reply preservation
  - Antigravity `PreInvocation` ticket state machine (refuse-before-forward deadlock prevention, `Refused` never passes `same_terminated_batch`, uniform `is_subagent`, mixed-batch isolation) & `reconcile` expired/core-idle admissibility
  - Feedback `session-rejected.flag` halt-storm deduplication
- `//policy_kernel` (capability bit 2, `0x0004`, opcodes `0x40..=0x49`):
  - ANSI-C `$'...'` byte decoder (`decode_ansi_c`: `#![total]`, strict delimiters, zero-NUL output invariant)
  - Lexical path normalizer (`normalize_path_segments` with AnTT idempotence theorem, plus byte-level `normalize_lexical_path`)
  - Managed tool, getopt wrapper/interpreter, Cargo arg, env assignment, and npm subcommand classifiers
  - Core Theorem 1 (`decide_command_verdict`): Cargo `allow` guard (`--config`, `--manifest-path`, `-C`, `-Z`, `CARGO_ALIAS_*` never return `Allow`)
  - Core Theorem 2 (`decide_command_verdict`): Deny-before-Allow / fail-closed boundary (unknown flag, dynamic expansion, multiple stdin redirects, non-stdin fd decoy, shell control bypass never return `NoMatch` or `Allow`; `strict_unresolved` always denies)
  - Core Theorem 3 (`decide_session_admission`): Session ownership & isolation (`ended`, `directory`/`workspace` mismatch, cross-tree inheritance, `agent_id != null` subagent, corrupt rules/policy never return `AllowUnrestricted` or `EvaluatePolicy`)

## Wire Protocol (`CMRA` v2, One-Shot Framed Binary RPC)

- Request: `b"CMRA"` + `2u16 LE` + `0u16 LE` + `frame_len: u32 LE` + `op_count: u16 LE` + ops
- Response: `b"CMRK"` + `2u16 LE` + `0x0007u16 LE` + `resp_len: u32 LE` + `op_count: u16 LE` + resps
- Cleanly exits with code `0` immediately after flushing the single batch response (zero daemon).

## Build & Verify

```sh
cd rattle-authority
bazel build --override_module=rattle=/path/to/rattle/rattle //cli:crewmoor-rattle-authority
bazel test --override_module=rattle=/path/to/rattle/rattle //...
```
