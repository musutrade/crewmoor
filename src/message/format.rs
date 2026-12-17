//! Unified human-readable, body-first rendering for CrewMoor messages, system notices,
//! and concise sender receipts across Codex, Claude, OpenCode v2, and Antigravity CLI.
use super::{Envelope, FeedbackView, Message, Receipt, SUBMISSION_UNCONFIRMED};
use crate::Result;
use serde_json::Value;

pub(crate) const MESSAGE_PREFIX: &str = "【CrewMoor】";
pub(crate) const SYSTEM_PREFIX: &str = "【CrewMoor 系统通知】";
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
    let mut out = format!(
        "{MESSAGE_PREFIX}{} → {}\n{}\n\n{}",
        msg.from,
        msg.to,
        meta_line(envelope),
        msg.content
    );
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
    match &msg.reply_to {
        Some(reply) => format!("团队 {} · 消息 {} · 回复 {}", envelope.team, msg.id, reply),
        None => format!("团队 {} · 消息 {}", envelope.team, msg.id),
    }
}

fn render_system(envelope: &Envelope<'_>, view: &FeedbackView) -> Result<String> {
    let msg = envelope.message;
    let fact = &view.fact;
    let event = system_event_name(fact, msg);
    let is_halt = is_halt_fact(fact);
    let title = system_title(event, is_halt);
    let agent = fact["agent"].as_str().unwrap_or("unknown");
    let detail = system_detail(&msg.from, event, is_halt, fact);
    let action = system_action(&msg.from, event, is_halt);
    let compact_fact = serde_json::to_string(fact)?;
    Ok(format!(
        "{SYSTEM_PREFIX}{} → {} · {title}\n团队 {} · 角色 {}（{agent}） · 事件 {event} · 消息 {}\n{detail}\n建议动作：{action}\n{FACT_PREFIX}{compact_fact}",
        msg.from, msg.to, envelope.team, msg.from, msg.id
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

fn system_title(event: &str, is_halt: bool) -> &'static str {
    if is_halt {
        "停派（会话变化）"
    } else if event == "SessionEnd" {
        "会话结束"
    } else if event.starts_with("permission.") {
        "OpenCode 权限请求"
    } else if event.starts_with("form.") {
        "OpenCode 表单请求"
    } else {
        "原生事件"
    }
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

fn system_action(role: &str, event: &str, is_halt: bool) -> String {
    if is_halt {
        format!("立即停止向 {role} 派工，向用户报告一次并等待决定，勿自动重发或恢复")
    } else if event == "SessionEnd" {
        "仅作通知，不等于业务完成；无后续任务时勿回复，确需处理至多回复一次".into()
    } else if event.starts_with("permission.") {
        "需人工或调度介入处理该 OpenCode 权限请求（详见下方结构化事实）".into()
    } else if event.starts_with("form.") {
        "需人工或调度介入处理该 OpenCode 表单请求（详见下方结构化事实）".into()
    } else {
        "请核对下方原生结构化事实后按需处理".into()
    }
}

/// Concise human-readable sender receipt for a successful send.
pub fn format_receipt(receipt: &Receipt<'_>) -> String {
    let msg = receipt.envelope.message;
    let status = transport_label(receipt.transport);
    format!("{} → {}  {}  {status}", msg.from, msg.to, msg.id)
}

fn transport_label(transport: &str) -> &'static str {
    match transport {
        "accepted" => "已受理（仅表示原生受理，不代表已读、执行或完成）",
        "ticket-queued" => "已排队（接收端忙碌，票据待认领，不代表已执行或完成）",
        "hook-injected" => "Hook 已注入（原生 Hook 已注入，不代表已读、执行或完成）",
        _ => "已提交（不代表已读、执行或完成）",
    }
}

/// Concise human-readable sender receipt for a rejected or unconfirmed send.
pub fn format_send_error(message: &Message, error: &str) -> String {
    let detail = summarize_error(error);
    if error.starts_with(SUBMISSION_UNCONFIRMED) {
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
