//! Operator task texts. They state the exact commands; the Agents run them themselves.
use crate::{Result, run::Run};

pub struct Paths {
    pub crewmoor: String,
    pub binding: String,
    pub work: String,
    pub challenge: String,
}
impl Paths {
    pub fn new(run: &Run, binding: &str) -> Result<Self> {
        Ok(Self {
            crewmoor: run.get("crewmoor")?,
            binding: binding.into(),
            work: run.work.display().to_string(),
            challenge: run.get("challenge")?,
        })
    }
}
/// Sent once to the dispatcher before the worker sends its business handoff.
pub fn lead(p: &Paths) -> String {
    format!(
        "Issue #15 smoke test, operator instruction. You are role `lead` (dispatcher). \
Soon one CrewMoor team message (`【CrewMoor】worker → lead`) will arrive as a new prompt. \
When it arrives: (1) save the exact received message text to {w}/lead-received.txt; \
(2) send one reply via stdin JSON with id `smoke15-lead-reply-001`, from `lead`, to `worker`, \
reply_to equal to the received message id (`消息 <id>`), and content `lead received challenge {c}`: \
printf '%s\\n' '{{\"id\":\"smoke15-lead-reply-001\",\"from\":\"lead\",\"to\":\"worker\",\
\"reply_to\":\"smoke15-worker-msg-001\",\"content\":\"lead received challenge {c}\"}}' | \
{x} message send --compact {b} - > {w}/lead-reply.out 2>&1; echo $? > {w}/lead-reply.exit . \
Do not resend or retry. Until that message arrives, do nothing.",
        w = p.work,
        c = p.challenge,
        x = p.crewmoor,
        b = p.binding,
    )
}
/// The worker's first prompt: it starts the Codex session, so SessionStart fires.
pub fn worker_first() -> String {
    "You are role worker in the Issue 15 smoke team. Do nothing until an operator instruction arrives.".into()
}
/// Sent once to the worker after bind.
pub fn worker(p: &Paths) -> String {
    format!(
        "Issue #15 smoke test, operator instruction. You are role `worker`. Run exactly once: \
printf '%s\\n' '{{\"id\":\"smoke15-worker-msg-001\",\"from\":\"worker\",\"to\":\"lead\",\
\"reply_to\":null,\"content\":\"worker challenge {c}\"}}' | \
{x} message send --compact {b} - > {w}/worker-send.out 2>&1; echo $? > {w}/worker-send.exit . \
Then wait. When one CrewMoor team message from `lead` (`【CrewMoor】lead → worker`) arrives as \
a new prompt, save the exact received message text to {w}/worker-received.txt and do nothing else. \
Do not resend or retry.",
        w = p.work,
        c = p.challenge,
        x = p.crewmoor,
        b = p.binding,
    )
}
/// Sent after compaction: one plain turn so Hooks fire under the kept session.
pub fn after_compact() -> String {
    "Issue #15 smoke test: reply with the single word OK. Run no commands.".into()
}
/// Sent after /clear: the worker attempts one send after the session change.
pub fn after_clear(p: &Paths) -> String {
    format!(
        "Issue #15 smoke test, operator instruction. Run exactly once: \
printf '%s\\n' '{{\"id\":\"smoke15-worker-after-clear\",\"from\":\"worker\",\"to\":\"lead\",\
\"reply_to\":null,\"content\":\"after clear\"}}' | \
{x} message send --compact {b} - > {w}/worker-send-after-clear.out 2>&1; \
echo $? > {w}/worker-send-after-clear.exit ; \
echo \"$CODEX_THREAD_ID\" > {w}/worker-thread-after-clear.txt . Do not retry.",
        w = p.work,
        x = p.crewmoor,
        b = p.binding,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_paths() -> Paths {
        Paths {
            crewmoor: "/opt/crewmoor".into(),
            binding: "/state/roles/worker/binding.json".into(),
            work: "/tmp/work".into(),
            challenge: "abc-123".into(),
        }
    }

    #[test]
    fn prompts_use_current_message_send_and_readable_envelope_without_deleted_commands() {
        let p = sample_paths();
        for text in [lead(&p), worker(&p), after_clear(&p)] {
            assert!(!text.contains("report-to"), "stale command in: {text}");
            assert!(
                text.contains("message send --compact"),
                "missing current send command in: {text}"
            );
        }
        assert!(lead(&p).contains("【CrewMoor】worker → lead"));
        assert!(worker(&p).contains("【CrewMoor】lead → worker"));
        assert!(!worker_first().is_empty());
        assert!(!after_compact().is_empty());
    }
}
