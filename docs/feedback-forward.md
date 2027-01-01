# Feedback forwarding (historical note)

The standalone authored-report forwarding subcommand from Issue #6 step 1 was
removed in Issue #101. All worker ↔ dispatcher business handoffs now go
directly through `crewmoor message send` (defaulting to stdin piping
`crewmoor message send --compact BINDING -` or a flat JSON file); see
[messages.md](messages.md) and
[crewmoor-team-flow](../skills/crewmoor-team-flow/SKILL.md).

Local authored reports (`crewmoor feedback report`) remain journal-only and do
not forward automatically. Native system forwarding (`SessionEnd`,
`session-rejected` halt, and OpenCode `permission.*`/`form.*` SSE events) uses
the Hook/SSE pipeline documented in [hook-forward.md](hook-forward.md) and
[feedback-view.md](feedback-view.md); routine `Stop` events stay in the local
journal (`crewmoor feedback show --summary` / `crewmoor team status`).

For historical acceptance evidence from Issue #6, see
[issue-evidence-index.md](issue-evidence-index.md#issue-6).
