//! Top-level CLI entrypoint for `crewmoor receive --config POLICY [--compact|--json]`.
//!
//! Zero listening sockets, zero background daemon: reads one bounded [`RemoteIntakeRequest`] JSON
//! from stdin, runs fail-closed auth/integrity/idempotency/session checks, delivers to the local
//! target HostAdapter, writes structured [`ReceiveReceipt`] JSON to stdout, and exits.

use super::receive::{ReceiveReceipt, RemoteIntakeRequest, handle_intake_path};
use crate::{Result, message::Native};
use std::{io::Read, path::Path};

const USAGE: &str = "usage: crewmoor receive --config POLICY_PATH [--compact|--json]";
const MAX_STDIN_INTAKE_BYTES: usize = 256 * 1024;

struct ReceiveCliArgs<'a> {
    config_path: &'a str,
    compact: bool,
}

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let parsed = parse_args(args)?;
    let raw = read_stdin_bounded(std::io::stdin().lock())?;
    let request: RemoteIntakeRequest = serde_json::from_slice(&raw)?;
    let receipt = handle_intake_path(Path::new(parsed.config_path), &request, &Native)?;
    emit_receipt(&receipt, parsed.compact)
}

fn parse_args(args: &[String]) -> Result<ReceiveCliArgs<'_>> {
    let mut config_path: Option<&str> = None;
    let mut mode: Option<bool> = None;
    let mut idx = 0;
    while idx < args.len() {
        idx += feed_arg(&args[idx..], &mut config_path, &mut mode)?;
    }
    let path = config_path.ok_or(USAGE)?;
    Ok(ReceiveCliArgs {
        config_path: path,
        compact: mode.unwrap_or(false),
    })
}

fn feed_arg<'a>(
    slice: &'a [String],
    config_path: &mut Option<&'a str>,
    mode: &mut Option<bool>,
) -> Result<usize> {
    match slice[0].as_str() {
        "--config" => take_config_path(slice, config_path),
        "--compact" => set_mode(mode, true).map(|()| 1),
        "--json" => set_mode(mode, false).map(|()| 1),
        other => Err(format!("unknown receive option: {other}").into()),
    }
}

fn take_config_path<'a>(slice: &'a [String], slot: &mut Option<&'a str>) -> Result<usize> {
    let value = slice.get(1).ok_or("missing value for --config")?;
    if slot.is_some() {
        return Err("duplicate --config option".into());
    }
    *slot = Some(value.as_str());
    Ok(2)
}

fn set_mode(mode: &mut Option<bool>, compact: bool) -> Result<()> {
    if mode.is_some() {
        return Err("conflicting or duplicate format option for receive".into());
    }
    *mode = Some(compact);
    Ok(())
}

fn read_stdin_bounded(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_STDIN_INTAKE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_STDIN_INTAKE_BYTES {
        return Err(
            format!("stdin receive intake exceeds {MAX_STDIN_INTAKE_BYTES} byte limit").into(),
        );
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err("stdin receive intake is empty".into());
    }
    Ok(bytes)
}

fn emit_receipt(receipt: &ReceiveReceipt, compact: bool) -> Result<()> {
    if compact {
        let line = format_receive_compact(receipt);
        println!("{line}");
    } else {
        let rendered = serde_json::to_string_pretty(receipt)?;
        println!("{rendered}");
    }
    if receipt.is_accepted() {
        return Ok(());
    }
    let kind = receipt.failure_kind.as_deref().unwrap_or("receive_failed");
    let detail = receipt.detail.as_deref().unwrap_or("remote receive failed");
    Err(format!("receive {kind}: {detail}").into())
}

pub fn format_receive_compact(receipt: &ReceiveReceipt) -> String {
    let status = match receipt.status {
        super::receive::ReceiveStatus::Accepted => "accepted",
        super::receive::ReceiveStatus::AlreadyAccepted => "already_accepted",
        super::receive::ReceiveStatus::RejectedBeforeSubmit => "rejected_before_submit",
        super::receive::ReceiveStatus::Unconfirmed => "unconfirmed",
    };
    format!(
        "{} → {}  {}  {}  business_completion={}",
        receipt.sender.display_full(),
        receipt.target.display_full(),
        receipt.message_id,
        status,
        receipt.business_completion
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_receive_cli_args_and_rejects_bad_inputs() {
        let args = vec!["--config".into(), "/tmp/p.json".into(), "--compact".into()];
        let parsed = parse_args(&args).unwrap();
        assert_eq!(parsed.config_path, "/tmp/p.json");
        assert!(parsed.compact);

        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&["--config".into()]).is_err());
        assert!(parse_args(&["--unknown".into()]).is_err());
        assert!(
            parse_args(&[
                "--config".into(),
                "/a".into(),
                "--compact".into(),
                "--json".into()
            ])
            .is_err()
        );
        assert!(
            parse_args(&[
                "--config".into(),
                "/a".into(),
                "--config".into(),
                "/b".into()
            ])
            .is_err()
        );

        assert!(read_stdin_bounded(&b""[..]).is_err());
        assert!(read_stdin_bounded(&vec![b'x'; MAX_STDIN_INTAKE_BYTES + 1][..]).is_err());
    }
}
