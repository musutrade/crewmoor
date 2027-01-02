# Remote Endpoints, Logical Addressing & `crewmoor receive` (Issue #156 / #75)

CrewMoor supports non-shared-filesystem cross-host and same-machine heterogeneous handoffs
(e.g. Host A Herdr ↔ Host B Orca) with **zero background daemons**, **zero listening ports**,
**zero polling loops**, and **zero automatic retries**.

## 1. Logical Addressing `(host_id, role, session_ref)`

Cross-host bindings and receipts carry explicit logical addresses:

- `host_id`: 1..=64 ASCII `[a-z0-9._-]` (never starting/ending with `-` or `.`, no `..`)
- `role`: CrewMoor role name (`[a-z0-9-]`, 1..=24 chars)
- `session_ref`: optional bound native session identifier

Two distinct Hosts with identical role names (e.g. `host-a/worker` and `host-b/worker`) are
uniquely addressed across routing, receipts, `intake-ledger.jsonl`, `crewmoor message query`,
and `crewmoor trace`. Single-host local workflows remain 100% unchanged when `host_id` is omitted.

When two bound hosts share the exact same role name (`worker` on both `host-a` and `host-b`),
outbound `Message` JSON must include `"from_host"` and `"to_host"` to prevent ambiguity. When
role names differ, existing business `Message` JSON works unchanged across Herdr, Orca, `file://`,
and `ssh://`.

## 2. Static `EndpointUri`

No plugin framework is introduced. `EndpointUri` supports two static schemes:

- **`file:///abs/path/to/receive.json`** — Same-machine zero-overhead local path (also supports
  same-machine heterogeneous handoff between distinct runtimes such as Herdr TUI/Core and Orca).
- **`ssh://[user@]host[:port]/abs/path/to/receive.json[?bin=/abs/path/to/crewmoor]`** —
  Single-shot SSH invocation of remote `crewmoor receive --config <path>`.
  - Strictly rejects option injection (`user`, `host`, or `bin` starting with `-`), whitespace,
    control characters, NUL bytes, fragments, `..` traversal, and shell metacharacters.
  - Passes `-o BatchMode=yes`, `-o ConnectTimeout=...`, `--`, and POSIX single-quoted remote
    command arguments.
  - Writes the structured `RemoteIntakeRequest` JSON on stdin via an async writer thread, reads
    bounded `ReceiveReceipt` JSON from stdout, and enforces a bounded timeout with
    `process_group(0)` `SIGKILL` + `wait()` cleanup.

## 3. `crewmoor receive` & Fail-Closed Authorization

```sh
crewmoor receive --config /abs/path/to/receive.json [--compact|--json] < request.json
```

Before touching the local host, container, or agent, `crewmoor receive` enforces:

1. **Static whitelist**: exact match on `(sender_host_id, sender_role, target_host_id, target_role, binding_id)`
   in the receiver's `ReceivePolicy` (`schema_version = 2`, `deny_unknown_fields`).
2. **Payload integrity**: constant-time verification of `payload_sha256` against canonical `Message` fields.
3. **Static HMAC-SHA256 anchor** (when `auth_secret` or `auth_secret_file` is configured):
   constant-time verification of `auth_mac` over all security-critical envelope fields.
4. **Session pinning & live verification**: verifies `expected_session_ref` and live local target
   session via the local `HostAdapter`. If the target session changed before submit, `receive`
   refuses (`session_changed`, raises `session_rejected` escalation if configured) without
   injecting into the new session.

## 4. Idempotency, Failure Honesty & CMRA `0x61` Explicit Resend

- `crewmoor receive` maintains the Phase 3 append-only `(binding_id, message_id)` ledger
  (`intake-ledger.jsonl`) on the receiver instance:
  - Duplicate `(binding_id, message_id)` with identical `payload_sha256` returns
    `status = "already_accepted"` (`transport = "remote-dedup"`) without re-injecting.
  - Duplicate `(binding_id, message_id)` with conflicting `payload_sha256` fails closed
    (`payload_conflict`).
- Pre-submit refusals never mark accepted in the ledger. Post-submit disconnects, timeouts, or
  lost receipts are recorded as `unconfirmed` (raising `unconfirmed_delivery` escalation if
  configured) and are **never** auto-retried or redirected to a new session.
- Explicit operator `crewmoor message resend` is gated by CMRA v4 opcode `0x61`
  (`decide_resend_admission_by_caps`) with `EndpointIdentity::RemoteEndpoint`: permitted only
  when `intake_idempotency = "receiver_dedup"`, the prior attempt is `unconfirmed` with a matching
  payload digest and target session, and no acceptance or reply exists.
- Late replies from an old session remain strictly attributed to their original `reply_to`
  `message_id` and `(host_id, role, session_ref)` and are never misattributed to a newer session.
- Both sides' `crewmoor message query` and `crewmoor trace` remain strictly zero-write read-only
  and preserve `business_completion = "unknown"`.
