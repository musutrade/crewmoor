# Readable forwarded feedback

Native system forwarding (`SessionEnd`, `session-rejected` halt, and OpenCode
`permission.*`/`form.*` SSE events) delivers a slim compact single-line JSON envelope
with an explicit `feedback_view`. System notices omit `recipient_constraints`, omit
empty/default fields (`reply_to`, `summary`, `system_halt_notification: false`), and
place a brief label (`"SessionEnd"`, `"halt: Stop"`, `"permission.asked"`) in
`message.content` instead of duplicating the structured fact as escaped JSON.
Read `feedback_view.fact` for the structured record, and `message` for its id and roles:

```json
{
  "team": "example-team",
  "feedback_view": {
    "version": 1,
    "fact": {
      "feedback_instance": "worker-instance",
      "agent": "codex",
      "record": {
        "received_ms": 1793836800000,
        "source": "native-hook",
        "event": "SessionEnd",
        "native_session_id": "worker-session",
        "native": {}
      }
    }
  },
  "message": {
    "id": "example-notice",
    "from": "worker",
    "to": "lead",
    "content": "SessionEnd"
  }
}
```

This is an expanded shape example for documentation, not literal wire or a
real receipt. Actual wire has no formatting newlines. The fact is serialized from
the exact record returned by this append, not from the latest journal entry. It does
not expose the original unfiltered Hook input. Halt notices include
`"system_halt_notification": true`; non-halt notices omit that field. `Stop` events
stay in the local journal (`feedback show` / zero-write `feedback show --summary`,
and team-wide `crewmoor team status`) and are not forwarded. This view adds no
dispatch, completion decision or recovery behavior.

## Version and compatibility

`feedback_view.version = 1` identifies this additive presentation extension.
`feedback_view.fact` is an object equal to the JSON value in the legacy
`message.content`. The old String content, message fields and team association
remain available with their existing semantics. Keeping both copies costs extra
prompt bytes and leaves the escaped legacy content visible below the readable
object; readers can use the first object without unpacking that string.

Consumers selecting `team` and `message` can keep using the existing content.
Consumers that reject unknown envelope fields must add the optional
`feedback_view` field before consuming these updated feedback envelopes; such
strict consumers are not automatically compatible. A migrating reader should
use the view only when its version is understood, and otherwise retain the
legacy message path. There is no new legacy-output switch. Saved old envelopes
without a view remain valid. The `message send` input schema is unchanged and
still accepts only its existing flat fields, including String content.

Only the feedback producer requests a view. Ordinary `message send` and the
public Rust `message::send` do not parse or inspect content for JSON, even when
it resembles a feedback fact, a view, malformed JSON or plain text. They keep
their compact envelope with no `feedback_view`. The copied fact is data: a
JSON-looking authored summary stays a summary String.

The same serialized feedback envelope is sent through the existing TUI
`agent prompt` or core `terminal.send`; routing, session checks, halt routing,
native parameters and single-attempt submission semantics are unchanged.
Receipts include that same view, but `transport: accepted` still proves only
native acceptance. Actual dispatcher receipt and readability require a real
recipient's confirmation. Serialization/fixture tests cannot prove that.

## Choice of layer

Pretty-printing only the previous envelope leaves its nested JSON escaped.
Changing every content to an object would change ordinary text semantics, while
guessing a feedback type from JSON-looking content would misclassify text.
The explicit feedback presentation preserves the legacy fact and ordinary
message schema, with the additive-field migration and duplicate-byte tradeoff
described above. It requires no container changes or recipient-side decoder.

`tests/feedback_forward.rs` checks complete-view equality, literal Chinese,
quotes, backslashes, newlines, JSON-looking and invalid/nonstructured summaries.
`tests/feedback_hook_forward.rs` checks the same view equality on native Hook
and halt paths. `tests/message.rs` verifies ordinary content is never decoded;
`tests/core_message.rs` checks authored and Hook views with the existing native
core send parameters. These are synthetic tests. Actual receipt evidence is
kept with the task's batch records, outside this documentation.

## Read-only diagnostic matrix (Issue #26)

CrewMoor pairs its feedback journals with strictly zero-write, lock-free CLI
primitives (`team status`, `feedback show --summary`, `message query`) and
explicit manual intervention entries (`feedback repair`, `team rotate`,
`team stop`). Diagnostics never auto-retry, auto-recover, scrape terminal
screens, or silently mutate records/bindings:

| Symptom | Read-only commands | Native facts checked | Explicit manual action |
| --- | --- | --- | --- |
| Agent silent / no Hook status output / `team compact` refused | `crewmoor team status TEAM_DIR --compact`, `crewmoor feedback show REGISTRY INSTANCE --summary` | Latest native Hook/SSE event including tri-state `Stop.fully_idle` (`true`/`false`/`null`), Antigravity unclaimed pending tickets, and zero-write, zero-enumeration bounded tail-read native `context` (`single_step_native_request_fields_only`: deterministic Antigravity single-path `ctx=step(...)`/`ctx=compacted(...)`, symlink/FIFO-safe; Codex/Claude/OpenCode and absent/out-of-window logs honestly report `ctx=unknown`); `agent_state` stays `unknown` when native Hooks do not report it | Distinguish unlaunched, awaiting approval, working, lingering watchdog (`fully_idle=false` until explicitly killed via `manage_task(kill)`), or stalled; on any hallucination/forgery signs, halt dispatch immediately and verify with `crewmoor message query` by original request ID (compaction never substitutes for verification) |
| `message send` returns `unconfirmed` | `crewmoor message query --compact -- BINDING MESSAGE_ID` | Sibling receipt log delivery history (`channel_accepted`, `unconfirmed`, `rejected_before_submit`, `no_record`) and reverse-direction replies (`business_completion: "unknown"`) | **Never auto-resend**; preserve original request and receipt, verify receipt once before deciding next step |
| `team bind` fails or session mismatches | `crewmoor team status TEAM_DIR --json`, `crewmoor feedback show REGISTRY INSTANCE --summary` | Unregistered native session vs `binding` `partial`/`conflict` vs `halt.status: "halted"` (`session-rejected.flag` / native-hook `session-rejected`) vs explicit `feedback report` rejection | Wait for initial registration before manual `team bind`; halt dispatch immediately on `session-rejected` without auto-rebind or adoption |
| Core terminal vs record mismatch / `process changed` (#62) / corrupt completed journal line (#61) | `crewmoor team status TEAM_DIR --json`, `crewmoor feedback show REGISTRY INSTANCE --summary`, read-only check of `record.json`/`binding.json` and live `/proc` identity | Named process subject & `expected(pid, start_ticks, dev:ino, exe)` vs `actual(...)` (including `(deleted)`), or `corrupt_line` with `incomplete: true` | Keep original `binding.json` and logs; run `crewmoor feedback repair REGISTRY INSTANCE` for corrupt journal lines, or explicitly choose `crewmoor team rotate` + `team bind` (worker) or `crewmoor team stop` + fresh team directory |

Note: `crewmoor inspect` is **not** a zero-write read-only command—it locks and
mutates `launch/record.json` (`Observed` on success; `UnknownOutcome` with
`process_verified = false` on failure, which alters preserved evidence and
blocks subsequent `team rotate`). Reserve it for explicitly authorized
state-updating operations only.
