//! Unified human-readable, body-first rendering for CrewMoor messages, system notices,
//! and concise sender receipts across Codex, Claude, OpenCode v2, and Antigravity CLI.
use super::{Envelope, FeedbackView, Message, Receipt, SUBMISSION_UNCONFIRMED};
use crate::Result;
use serde_json::Value;

pub(crate) const MESSAGE_PREFIX: &str = "【CrewMoor】";
pub(crate) const SYSTEM_PREFIX: &str = "【CrewMoor 系统通知】";
pub(crate) const HANDOFF_HEADER: &str = "── 结构化交接声明（未核验声明，须客观验真） ──";
pub(crate) const CONSTRAINT_HEADER: &str = "── 角色约束 ──";
pub(crate) const FACT_PREFIX: &str = "事实：";

/// Render an envelope into the single text payload delivered to the receiving Agent.
pub(crate) fn render(envelope: &Envelope<'_>) -> Result<String> {
    match &envelope.feedback_view {
        Some(view) => render_system(envelope, view),
        None => Ok(render_business(envelope)),
    }
}

fn render_business(envelope: &Envelope<'_>) -> String {
    let msg = envelope.message;
    let from_label = crate::remote::format_endpoint(msg.from_host.as_deref(), &msg.from);
    let to_label = crate::remote::format_endpoint(msg.to_host.as_deref(), &msg.to);
    let mut out = format!(
        "{MESSAGE_PREFIX}{from_label} → {to_label}\n{}\n\n{}",
        meta_line(envelope),
        msg.content
    );
    if let Some(claim) = &msg.handoff {
        out.push_str("\n\n");
        out.push_str(HANDOFF_HEADER);
        out.push('\n');
        out.push_str(&claim.render_summary());
    }
    if !envelope.recipient_constraints.is_empty() {
        out.push_str("\n\n");
        out.push_str(CONSTRAINT_HEADER);
        out.push('\n');
        out.push_str(&envelope.recipient_constraints);
    }
    out
}

fn meta_line(envelope: &Envelope<'_>) -> String {
    let msg = envelope.message;
    let id = format_id(&msg.id);
    let mut line = match &msg.reply_to {
        Some(reply) => format!(
            "团队 {} · 消息 {id} · 回复 {}",
            envelope.team,
            format_id(reply)
        ),
        None => format!("团队 {} · 消息 {id}", envelope.team),
    };
    if let Some(deadline) = msg.reply_by {
        line.push_str(&format!(" · 期望回复截止 {deadline}ms"));
    }
    if let Some(hint) = &msg.sla_hint {
        line.push_str(&format!(" · SLA {hint}"));
    }
    line
}

fn format_id(id: &str) -> String {
    if id.chars().any(is_ambiguous_id_char) {
        serde_json::to_string(id).unwrap_or_else(|_| format!("{id:?}"))
    } else {
        id.to_owned()
    }
}

fn is_ambiguous_id_char(ch: char) -> bool {
    matches!(ch, '·' | '"' | '\\') || ch.is_whitespace() || ch.is_control()
}

fn render_system(envelope: &Envelope<'_>, view: &FeedbackView) -> Result<String> {
    let msg = envelope.message;
    let fact = &view.fact;
    let event = system_event_name(fact, msg);
    let is_halt = is_halt_fact(fact);
    let (title, action) = system_spec(&msg.from, event, is_halt);
    let agent = fact["agent"].as_str().unwrap_or("unknown");
    let detail = system_detail(&msg.from, event, is_halt, fact);
    let compact_fact = serde_json::to_string(fact)?;
    let id = format_id(&msg.id);
    Ok(format!(
        "{SYSTEM_PREFIX}{} → {} · {title}\n团队 {} · 角色 {}（{agent}） · 事件 {event} · 消息 {id}\n{detail}\n建议动作：{action}\n{FACT_PREFIX}{compact_fact}",
        msg.from, msg.to, envelope.team, msg.from
    ))
}

fn is_halt_fact(fact: &Value) -> bool {
    fact["system_halt_notification"] == true || fact["record"]["source"] == "session-rejected"
}

fn system_event_name<'a>(fact: &'a Value, msg: &'a Message) -> &'a str {
    fact["record"]["event"]
        .as_str()
        .unwrap_or(msg.content.as_str())
}

const SYSTEM_EVENT_SPECS: &[(&str, &str, &str)] = &[
    (
        "SessionEnd",
        "会话结束",
        "仅作通知，不等于业务完成；无后续任务时勿回复，确需处理至多回复一次",
    ),
    (
        "permission.asked",
        "OpenCode 权限请求",
        "需人工或调度介入处理该 OpenCode 权限请求（详见下方结构化事实）",
    ),
    (
        "permission.replied",
        "OpenCode 权限已答复",
        "仅作状态通知：该 OpenCode 权限请求已答复，无需重复处理（详见下方结构化事实）",
    ),
    (
        "form.created",
        "OpenCode 表单请求",
        "需人工或调度介入处理该 OpenCode 表单请求（详见下方结构化事实）",
    ),
    (
        "form.replied",
        "OpenCode 表单已答复",
        "仅作状态通知：该 OpenCode 表单请求已答复，无需重复处理（详见下方结构化事实）",
    ),
    (
        "form.cancelled",
        "OpenCode 表单已取消",
        "仅作状态通知：该 OpenCode 表单已取消，无需继续处理（详见下方结构化事实）",
    ),
];

fn system_spec(role: &str, event: &str, is_halt: bool) -> (&'static str, String) {
    if is_halt {
        return (
            "停派（会话变化）",
            format!("立即停止向 {role} 派工，向用户报告一次并等待决定，勿自动重发或恢复"),
        );
    }
    if let Some(&(_, title, action)) = SYSTEM_EVENT_SPECS
        .iter()
        .find(|&&(name, _, _)| name == event)
    {
        return (title, action.into());
    }
    ("原生事件", "请核对下方原生结构化事实后按需处理".into())
}

fn system_detail(role: &str, event: &str, is_halt: bool, fact: &Value) -> String {
    if is_halt {
        let associated = fact["record"]["native"]["associated_session"]
            .as_str()
            .unwrap_or("unknown");
        let new_session = fact["record"]["native_session_id"]
            .as_str()
            .unwrap_or("unknown");
        let source = fact["record"]["native"]["source"]
            .as_str()
            .unwrap_or("unknown");
        return format!(
            "停派角色：{role} · 原因：原生会话变化（{associated} → {new_session}，来源 {source}），原绑定已保留，未自动收养新会话"
        );
    }
    let session = fact["record"]["native_session_id"]
        .as_str()
        .unwrap_or("unknown");
    let instance = fact["feedback_instance"].as_str().unwrap_or("unknown");
    format!("会话：{session} · 实例：{instance} · 事件：{event}")
}

/// Concise human-readable sender receipt for a successful send.
pub fn format_receipt(receipt: &Receipt<'_>) -> String {
    let msg = receipt.envelope.message;
    let from = crate::remote::format_endpoint(msg.from_host.as_deref(), &msg.from);
    let to = crate::remote::format_endpoint(msg.to_host.as_deref(), &msg.to);
    let status = transport_label(receipt.transport);
    match &receipt.handoff_verification {
        Some(v) => format!(
            "{from} → {to}  {}  {status} · 交接验真={}",
            msg.id, v.overall
        ),
        None => format!("{from} → {to}  {}  {status}", msg.id),
    }
}

fn transport_label(transport: &str) -> &'static str {
    match transport {
        "accepted" | "remote-accepted" => "已受理（仅表示原生受理，不代表已读、执行或完成）",
        "remote-dedup" => "已幂等受理（远端账本已登记，未重复注入，不代表已读、执行或完成）",
        "ticket-queued" => "已排队（接收端忙碌，票据待认领，不代表已执行或完成）",
        "hook-injected" => "Hook 已注入（原生 Hook 已注入，不代表已读、执行或完成）",
        _ => "已提交（不代表已读、执行或完成）",
    }
}

/// Concise human-readable sender receipt for a rejected or unconfirmed send,
/// mapped from the exact same `SendOutcome -> (ReceiptCategory, CliDisplayKind)`
/// single-source authority as receipt persistence.
pub(crate) fn format_send_error_ref(
    message: &Message,
    error: &(dyn std::error::Error + 'static),
) -> crate::Result<String> {
    if let Some(reason) = error
        .downcast_ref::<super::SubmissionError>()
        .and_then(super::SubmissionError::pre_write_refusal)
    {
        return Ok(format!(
            "{} → {}  {}  已拒绝 · 目标终端等待确认对话框（{reason}）",
            message.from, message.to, message.id
        ));
    }
    let (outcome, _) = super::receipt::classify_send_error(error);
    let display = crate::authority::runtime::map_send_outcome(outcome)?.cli_display;
    let text = error.to_string();
    let detail = summarize_error(&text);
    Ok(format_by_cli_display(message, display, detail))
}

fn format_by_cli_display(
    message: &Message,
    display: crate::decisions::message_protocol::CliDisplayKind,
    detail: &str,
) -> String {
    if display == crate::decisions::message_protocol::CliDisplayKind::Unconfirmed {
        format!(
            "{} → {}  {}  结果未确认 · {detail}（切勿自动重发）",
            message.from, message.to, message.id
        )
    } else {
        format!(
            "{} → {}  {}  已拒绝 · {detail}",
            message.from, message.to, message.id
        )
    }
}

/// Concise human-readable sender receipt for a rejected or unconfirmed send.
pub fn format_send_error(message: &Message, error: &str) -> String {
    let detail = summarize_error(error);
    let display = if error.starts_with(SUBMISSION_UNCONFIRMED)
        || error.contains("do not automatically resend")
    {
        crate::decisions::message_protocol::CliDisplayKind::Unconfirmed
    } else {
        crate::decisions::message_protocol::CliDisplayKind::RejectedBeforeSubmit
    };
    format_by_cli_display(message, display, detail)
}

fn summarize_error(error: &str) -> &str {
    let trimmed = error
        .strip_prefix(SUBMISSION_UNCONFIRMED)
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(error)
        .trim();
    if trimmed.contains("changed native session") || trimmed.contains("native session changed") {
        "会话发生变化"
    } else if trimmed.contains("different instance or conversation") {
        "目标实例或会话不匹配"
    } else {
        trimmed
    }
}
