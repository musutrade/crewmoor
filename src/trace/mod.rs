//! Unified zero-write, lock-free, FIFO-safe read-only causal timeline (`crewmoor trace`, Issue #144).
//!
//! Stitches local facts from `TEAM_DIR` across all roles and archived rotations:
//! - `roles/<role>/binding.json.receipts.jsonl` and `roles/<role>/rotations/<seq>/binding.json.receipts.jsonl`
//! - `<feedback_registry>/instances/<instance>/events.jsonl` (current + rotated instances)
//! - `roles/<role>/rotations/<seq>/` generation boundaries
//!
//! Strictly read-only: creates zero files, acquires zero locks, makes zero container/Hook calls,
//! rejects FIFOs/symlinks safely without blocking, and preserves `business_completion: "unknown"`
//! and `agent_state: "unknown"`.

mod collect;

use crate::{
    Result,
    config::Runtime,
    message::{DeliveryStatus, HandoffKind, HandoffVerdict, VerificationStatus},
    team::Team,
};
use collect::{Collector, build_causal_chains, read_regular_json, sort_and_number_events};
use serde::Serialize;
use std::path::Path;

const TRACE_USAGE: &str = "usage: crewmoor trace TEAM_DIR [--compact|--json] [--sanitize]";
const TRACE_NOTE: &str = "zero-write read-only local causal facts; business_completion and agent_state remain unknown; does not infer completion or authorize dispatch";

/// Complete stitched read-only causal timeline for one team directory.
#[derive(Clone, Debug, Serialize)]
pub struct TraceReport {
    pub team_dir: String,
    pub team: String,
    pub task: String,
    pub runtime: Runtime,
    pub dispatcher: String,
    pub sanitized: bool,
    pub business_completion: &'static str,
    pub agent_state: &'static str,
    pub note: &'static str,
    pub incomplete: bool,
    pub pending_escalations: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub roles: Vec<TraceRoleSummary>,
    pub chains: Vec<CausalChain>,
    pub events: Vec<TraceEvent>,
}

/// Read-only role generation inventory included in [`TraceReport`].
#[derive(Clone, Debug, Serialize)]
pub struct TraceRoleSummary {
    pub role: String,
    pub is_dispatcher: bool,
    pub current_instance: Option<String>,
    pub rotated_generations: Vec<u64>,
    pub session_rejected_flag: bool,
}

/// Grouped causal chain anchored on a root `message_id`.
#[derive(Clone, Debug, Serialize)]
pub struct CausalChain {
    pub root_message_id: String,
    pub message_ids: Vec<String>,
    pub had_accepted: bool,
    pub had_unconfirmed: bool,
    pub had_revoked: bool,
    pub business_completion: &'static str,
}

/// One event in the monotonic causal timeline.
#[derive(Clone, Debug, Serialize)]
pub struct TraceEvent {
    pub seq: usize,
    pub timestamp_ms: u64,
    pub kind: &'static str,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_session_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub causal_parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_kind: Option<HandoffKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_verdict: Option<HandoffVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_verification: Option<VerificationStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_name: Option<String>,
    pub detail: String,
    #[serde(skip)]
    phase_rank: u8,
}

struct TraceArgs<'a> {
    team_dir: &'a str,
    compact: bool,
    sanitize: bool,
}

struct RoleInstance {
    role: String,
    instance: String,
    generation: Option<u64>,
}

/// CLI entrypoint for `crewmoor trace TEAM_DIR [--compact|--json] [--sanitize]`.
pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, TRACE_USAGE) {
        return Ok(());
    }
    let parsed = parse_trace_args(args)?;
    let report = trace_team(Path::new(parsed.team_dir), parsed.sanitize)?;
    if parsed.compact {
        println!("{}", format_trace_compact(&report));
        return Ok(());
    }
    let json = serde_json::to_string_pretty(&report)?;
    println!("{json}");
    Ok(())
}

fn parse_trace_args(args: &[String]) -> Result<TraceArgs<'_>> {
    let mut mode: Option<bool> = None;
    let mut sanitize = false;
    let mut positional: Vec<&str> = Vec::new();
    for arg in args {
        feed_trace_arg(arg, &mut mode, &mut sanitize, &mut positional)?;
    }
    let [team_dir] = positional.as_slice() else {
        return Err(TRACE_USAGE.into());
    };
    Ok(TraceArgs {
        team_dir,
        compact: mode.unwrap_or(false),
        sanitize,
    })
}

fn feed_trace_arg<'a>(
    arg: &'a str,
    mode: &mut Option<bool>,
    sanitize: &mut bool,
    positional: &mut Vec<&'a str>,
) -> Result<()> {
    match arg {
        "--compact" => set_format_flag(mode, true),
        "--json" => set_format_flag(mode, false),
        "--sanitize" => {
            *sanitize = true;
            Ok(())
        }
        other if other.starts_with('-') => Err(format!("unknown trace option: {other}").into()),
        pos => {
            positional.push(pos);
            Ok(())
        }
    }
}

fn set_format_flag(mode: &mut Option<bool>, compact: bool) -> Result<()> {
    if mode.is_some() {
        return Err("conflicting or duplicate format option for trace".into());
    }
    *mode = Some(compact);
    Ok(())
}

/// Builds a strictly read-only, zero-write causal timeline for `team_dir`.
pub fn trace_team(team_dir: &Path, sanitize: bool) -> Result<TraceReport> {
    let team: Team = read_regular_json(&team_dir.join("team.json"), "team config")?;
    let mut collector = Collector::new(sanitize);
    let mut roles = Vec::new();
    for spec in &team.roles {
        roles.push(collector.collect_role(team_dir, &team, &spec.role));
    }
    collector.collect_all_feedback(&team.feedback_registry);
    let pending_escalations = collector.collect_escalations(team_dir);
    sort_and_number_events(&mut collector.events);
    let chains = build_causal_chains(&collector.events);
    Ok(TraceReport {
        team_dir: format_team_dir(team_dir, sanitize),
        team: team.team,
        task: team.task,
        runtime: team.runtime,
        dispatcher: team.dispatcher,
        sanitized: sanitize,
        business_completion: "unknown",
        agent_state: "unknown",
        note: TRACE_NOTE,
        incomplete: !collector.warnings.is_empty(),
        pending_escalations,
        warnings: collector.warnings,
        roles,
        chains,
        events: collector.events,
    })
}

/// Formats a [`TraceReport`] as a concise monotonic human-readable timeline for `--compact`.
pub fn format_trace_compact(report: &TraceReport) -> String {
    let esc_tag = if report.pending_escalations > 0 {
        format!(" · 待审升级={}", report.pending_escalations)
    } else {
        String::new()
    };
    let mut lines = vec![format!(
        "团队 {} · 因果时间线（{} 条事件 · {} 条消息链{esc_tag} · 业务完成={} · Agent状态={}）",
        report.team,
        report.events.len(),
        report.chains.len(),
        report.business_completion,
        report.agent_state,
    )];
    for ev in &report.events {
        lines.push(format_compact_event(ev));
    }
    for warn in &report.warnings {
        lines.push(format!("  [warn] {warn}"));
    }
    lines.join("\n")
}

fn format_compact_event(ev: &TraceEvent) -> String {
    let gen_tag = match ev.generation {
        Some(seq) => format!(" gen#{seq}"),
        None => String::new(),
    };
    let parent = match &ev.causal_parent {
        Some(p) => format!(" <- {p}"),
        None => String::new(),
    };
    format!(
        "  #{:03} [{}ms] {}{} [{}]: {}{}",
        ev.seq, ev.timestamp_ms, ev.role, gen_tag, ev.kind, ev.detail, parent
    )
}

fn format_team_dir(team_dir: &Path, sanitize: bool) -> String {
    if sanitize {
        "<redacted-team-dir>".into()
    } else {
        team_dir.display().to_string()
    }
}
