//! CLI entrypoint for `crewmoor escalation list|query|ack|raise`.

use super::{
    EscalationKind, RaiseInput, ack, format_list_compact, list, load_team_sink_readonly, raise,
};
use crate::{Result, team::Team};
use serde_json::json;
use std::path::Path;

const USAGE: &str = "usage: crewmoor escalation list|query TEAM_DIR [--pending|--all] [--compact|--json] | ack TEAM_DIR ESCALATION_ID [--actor NAME] [--note TEXT] [--compact|--json] | raise TEAM_DIR --role ROLE --summary TEXT [--kind KIND] [--message-id ID] [--dedup-key KEY] [--compact|--json]";

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    match cmd.as_str() {
        "list" | "query" => list_cli(rest),
        "ack" => ack_cli(rest),
        "raise" => raise_cli(rest),
        _ => Err(USAGE.into()),
    }
}

struct ListOpts<'a> {
    dir: &'a str,
    pending_only: bool,
    compact: bool,
}

fn list_cli(args: &[String]) -> Result<()> {
    let opts = parse_list_opts(args)?;
    let report = list(Path::new(opts.dir), opts.pending_only)?;
    if opts.compact {
        println!("{}", format_list_compact(&report));
        return Ok(());
    }
    let encoded = serde_json::to_string_pretty(&report)?;
    println!("{encoded}");
    Ok(())
}

fn parse_list_opts(args: &[String]) -> Result<ListOpts<'_>> {
    let mut filter: Option<bool> = None;
    let mut format: Option<bool> = None;
    let mut pos = Vec::new();
    for arg in args {
        feed_list_arg(arg, &mut filter, &mut format, &mut pos)?;
    }
    let [dir] = pos.as_slice() else {
        return Err(USAGE.into());
    };
    Ok(ListOpts {
        dir,
        pending_only: filter.unwrap_or(true),
        compact: format.unwrap_or(false),
    })
}

fn feed_list_arg<'a>(
    arg: &'a str,
    filter: &mut Option<bool>,
    format: &mut Option<bool>,
    pos: &mut Vec<&'a str>,
) -> Result<()> {
    match arg {
        "--pending" => set_once(filter, true, "filter"),
        "--all" => set_once(filter, false, "filter"),
        "--compact" => set_once(format, true, "format"),
        "--json" => set_once(format, false, "format"),
        other if other.starts_with('-') => {
            Err(format!("unknown escalation list option: {other}").into())
        }
        value => {
            pos.push(value);
            Ok(())
        }
    }
}

struct AckOpts<'a> {
    dir: &'a str,
    id: &'a str,
    actor: String,
    note: Option<String>,
    compact: bool,
}

fn ack_cli(args: &[String]) -> Result<()> {
    let opts = parse_ack_opts(args)?;
    let rec = ack(Path::new(opts.dir), opts.id, &opts.actor, opts.note)?;
    if opts.compact {
        println!("已确认升级 {} (actor={})", rec.escalation_id, rec.actor);
        return Ok(());
    }
    let encoded = serde_json::to_string_pretty(&rec)?;
    println!("{encoded}");
    Ok(())
}

fn parse_ack_opts(args: &[String]) -> Result<AckOpts<'_>> {
    let mut actor: Option<String> = None;
    let mut note: Option<String> = None;
    let mut format: Option<bool> = None;
    let mut pos = Vec::new();
    let mut idx = 0;
    while idx < args.len() {
        idx += feed_ack_arg(&args[idx..], &mut actor, &mut note, &mut format, &mut pos)?;
    }
    let [dir, id] = pos.as_slice() else {
        return Err(USAGE.into());
    };
    Ok(AckOpts {
        dir,
        id,
        actor: actor.unwrap_or_else(|| "operator".into()),
        note,
        compact: format.unwrap_or(false),
    })
}

fn feed_ack_arg<'a>(
    slice: &'a [String],
    actor: &mut Option<String>,
    note: &mut Option<String>,
    format: &mut Option<bool>,
    pos: &mut Vec<&'a str>,
) -> Result<usize> {
    match slice[0].as_str() {
        "--actor" => take_opt(slice, actor, "--actor"),
        "--note" => take_opt(slice, note, "--note"),
        "--compact" => set_once(format, true, "format").map(|()| 1),
        "--json" => set_once(format, false, "format").map(|()| 1),
        other if other.starts_with('-') => {
            Err(format!("unknown escalation ack option: {other}").into())
        }
        value => {
            pos.push(value);
            Ok(1)
        }
    }
}

struct RaiseOpts<'a> {
    dir: &'a str,
    role: String,
    summary: String,
    kind: EscalationKind,
    message_id: Option<String>,
    dedup_key: Option<String>,
    compact: bool,
}

fn raise_cli(args: &[String]) -> Result<()> {
    let opts = parse_raise_opts(args)?;
    let dir = Path::new(opts.dir);
    let team_name = resolve_team_name(dir)?;
    let sink = load_team_sink_readonly(&dir.join("team.json"));
    let dedup_key = opts.dedup_key.unwrap_or_else(|| {
        format!(
            "{}:{}:{}",
            opts.kind,
            opts.role,
            opts.message_id.as_deref().unwrap_or("manual")
        )
    });
    let input = RaiseInput {
        team: team_name,
        kind: opts.kind,
        dedup_key,
        role: opts.role,
        instance: None,
        message_id: opts.message_id,
        summary: opts.summary,
        detail: json!({"source": "manual_cli"}),
    };
    let outcome = raise(dir, input, sink.as_ref())?;
    emit_raise_outcome(&outcome, opts.compact)
}

fn emit_raise_outcome(outcome: &super::RaiseOutcome, compact: bool) -> Result<()> {
    if !compact {
        let encoded = serde_json::to_string_pretty(outcome)?;
        println!("{encoded}");
        return Ok(());
    }
    match outcome {
        super::RaiseOutcome::Raised { record, .. } => {
            println!("已记录升级 {} ({})", record.escalation_id, record.kind);
        }
        super::RaiseOutcome::Deduplicated {
            existing_escalation_id,
            ..
        } => {
            println!("已去重（复用未确认升级 {existing_escalation_id}）");
        }
    }
    Ok(())
}

fn resolve_team_name(dir: &Path) -> Result<String> {
    let team_path = dir.join("team.json");
    let bytes = crate::fs_util::read_regular_bounded_optional(&team_path, 1_048_576, "team.json")?
        .ok_or("team.json missing in team directory")?;
    let team: Team = serde_json::from_slice(&bytes)?;
    Ok(team.team)
}

fn parse_raise_opts(args: &[String]) -> Result<RaiseOpts<'_>> {
    let mut fields = RaiseFields::default();
    let mut pos = Vec::new();
    let mut idx = 0;
    while idx < args.len() {
        idx += feed_raise_arg(&args[idx..], &mut fields, &mut pos)?;
    }
    let [dir] = pos.as_slice() else {
        return Err(USAGE.into());
    };
    fields.into_opts(dir)
}

#[derive(Default)]
struct RaiseFields {
    role: Option<String>,
    summary: Option<String>,
    kind: Option<String>,
    message_id: Option<String>,
    dedup_key: Option<String>,
    format: Option<bool>,
}

impl RaiseFields {
    fn into_opts(self, dir: &str) -> Result<RaiseOpts<'_>> {
        let role = self.role.ok_or("escalation raise requires --role ROLE")?;
        let summary = self
            .summary
            .ok_or("escalation raise requires --summary TEXT")?;
        let kind = match self.kind.as_deref() {
            Some(raw) => EscalationKind::parse(raw)?,
            None => EscalationKind::DeliveryBlocker,
        };
        Ok(RaiseOpts {
            dir,
            role,
            summary,
            kind,
            message_id: self.message_id,
            dedup_key: self.dedup_key,
            compact: self.format.unwrap_or(false),
        })
    }
}

fn feed_raise_arg<'a>(
    slice: &'a [String],
    fields: &mut RaiseFields,
    pos: &mut Vec<&'a str>,
) -> Result<usize> {
    if let Some(step) = feed_raise_value_arg(slice, fields)? {
        return Ok(step);
    }
    feed_raise_flag_or_pos(slice[0].as_str(), fields, pos)
}

fn feed_raise_value_arg(slice: &[String], fields: &mut RaiseFields) -> Result<Option<usize>> {
    let slot = match slice[0].as_str() {
        "--role" => &mut fields.role,
        "--summary" => &mut fields.summary,
        "--kind" => &mut fields.kind,
        "--message-id" => &mut fields.message_id,
        "--dedup-key" => &mut fields.dedup_key,
        _ => return Ok(None),
    };
    take_opt(slice, slot, slice[0].as_str()).map(Some)
}

fn feed_raise_flag_or_pos<'a>(
    arg: &'a str,
    fields: &mut RaiseFields,
    pos: &mut Vec<&'a str>,
) -> Result<usize> {
    match arg {
        "--compact" => set_once(&mut fields.format, true, "format").map(|()| 1),
        "--json" => set_once(&mut fields.format, false, "format").map(|()| 1),
        other if other.starts_with('-') => {
            Err(format!("unknown escalation raise option: {other}").into())
        }
        value => {
            pos.push(value);
            Ok(1)
        }
    }
}

fn take_opt(slice: &[String], slot: &mut Option<String>, flag: &str) -> Result<usize> {
    let val = slice
        .get(1)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    if slot.is_some() {
        return Err(format!("duplicate option {flag}").into());
    }
    *slot = Some(val.clone());
    Ok(2)
}

fn set_once(slot: &mut Option<bool>, value: bool, label: &str) -> Result<()> {
    if slot.is_some() {
        return Err(format!("duplicate or conflicting {label} option").into());
    }
    *slot = Some(value);
    Ok(())
}
