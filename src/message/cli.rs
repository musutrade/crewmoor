use super::{Binding, Message, Native};
use crate::{Result, feedback::model::write_new};
use std::{fs, io::Read, path::Path};

const USAGE: &str = "usage: crewmoor message bind CONFIG NEW_BINDING | send [--compact|--json] BINDING (MESSAGE|-) [--verify-handoff] [--reply-by EPOCH_MS|--reply-by-secs SECS] [--sla-hint TEXT] | resend [--compact|--json] BINDING (MESSAGE|-) | query [--compact|--json] [--] BINDING MESSAGE_ID | reconcile [--compact|--json] [--] BINDING MESSAGE_ID | verify-handoff [--compact|--json] [--fail-on-mismatch] (MESSAGE|-) | source BINDING TEAM_DIR";
/// Upper bound on raw stdin JSON bytes; accommodates a worst-case `\uXXXX`-escaped
/// 16,384-byte UTF-8 `content` plus metadata while preventing unbounded memory reads.
const MAX_STDIN_MESSAGE_BYTES: usize = 256 * 1024;
const MAX_REPLY_BY_SECS: u64 = 7 * 24 * 60 * 60;

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    dispatch(cmd, rest)
}
fn dispatch(cmd: &str, rest: &[String]) -> Result<()> {
    match cmd {
        "bind" => bind_args(rest),
        "send" => send_args(rest),
        "resend" => resend_args(rest),
        "query" => query_args(rest),
        "reconcile" => reconcile_args(rest),
        "verify-handoff" => verify_handoff_args(rest),
        "source" => source_args(rest),
        _ => Err(USAGE.into()),
    }
}
fn bind_args(args: &[String]) -> Result<()> {
    let [config, binding] = args else {
        return Err(USAGE.into());
    };
    bind(config, binding)
}
fn source_args(args: &[String]) -> Result<()> {
    let [binding, dir] = args else {
        return Err(USAGE.into());
    };
    source(binding, dir)
}
#[derive(Default)]
struct SendCliOpts<'a> {
    mode: Option<bool>,
    verify: bool,
    reply_by: Option<u64>,
    reply_by_secs: Option<u64>,
    sla_hint: Option<String>,
    positional: Vec<&'a str>,
}

fn send_args(args: &[String]) -> Result<()> {
    let mut opts = SendCliOpts::default();
    let mut idx = 0;
    while idx < args.len() {
        idx += feed_send_slice(&args[idx..], &mut opts)?;
    }
    let [binding, message] = opts.positional.as_slice() else {
        return Err(USAGE.into());
    };
    let resolved_reply_by = resolve_reply_by(opts.reply_by, opts.reply_by_secs)?;
    send(
        binding,
        message,
        opts.mode.unwrap_or(false),
        opts.verify,
        resolved_reply_by,
        opts.sla_hint,
    )
}

fn feed_send_slice<'a>(slice: &'a [String], opts: &mut SendCliOpts<'a>) -> Result<usize> {
    let arg = slice[0].as_str();
    if let Some(compact) = send_format_flag(arg) {
        return set_format_mode(&mut opts.mode, compact, "send").map(|()| 1);
    }
    if let Some(step) = feed_send_value_opt(slice, opts)? {
        return Ok(step);
    }
    feed_send_flag_or_pos(arg, opts)
}

fn feed_send_value_opt(slice: &[String], opts: &mut SendCliOpts<'_>) -> Result<Option<usize>> {
    match slice[0].as_str() {
        "--reply-by" => take_u64_opt(slice, &mut opts.reply_by, "--reply-by").map(Some),
        "--reply-by-secs" => {
            take_u64_opt(slice, &mut opts.reply_by_secs, "--reply-by-secs").map(Some)
        }
        "--sla-hint" => take_str_opt(slice, &mut opts.sla_hint, "--sla-hint").map(Some),
        _ => Ok(None),
    }
}

fn feed_send_flag_or_pos<'a>(arg: &'a str, opts: &mut SendCliOpts<'a>) -> Result<usize> {
    if arg == "--verify-handoff" {
        opts.verify = true;
        return Ok(1);
    }
    if arg != "-" && arg.starts_with('-') {
        return Err(format!("unknown send option: {arg}").into());
    }
    opts.positional.push(arg);
    Ok(1)
}

fn take_u64_opt(slice: &[String], slot: &mut Option<u64>, flag: &str) -> Result<usize> {
    let raw = slice
        .get(1)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    if slot.is_some() {
        return Err(format!("duplicate option {flag}").into());
    }
    let parsed: u64 = raw
        .parse()
        .map_err(|_| format!("invalid integer for {flag}: {raw}"))?;
    *slot = Some(parsed);
    Ok(2)
}

fn take_str_opt(slice: &[String], slot: &mut Option<String>, flag: &str) -> Result<usize> {
    let raw = slice
        .get(1)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    if slot.is_some() {
        return Err(format!("duplicate option {flag}").into());
    }
    *slot = Some(raw.clone());
    Ok(2)
}

fn resolve_reply_by(reply_by: Option<u64>, reply_by_secs: Option<u64>) -> Result<Option<u64>> {
    match (reply_by, reply_by_secs) {
        (Some(_), Some(_)) => Err("use either --reply-by or --reply-by-secs, not both".into()),
        (Some(0), None) => Err("--reply-by must be a positive epoch millisecond timestamp".into()),
        (Some(ms), None) => Ok(Some(ms)),
        (None, Some(secs)) => resolve_relative_reply_by(secs).map(Some),
        (None, None) => Ok(None),
    }
}

fn resolve_relative_reply_by(secs: u64) -> Result<u64> {
    if secs == 0 || secs > MAX_REPLY_BY_SECS {
        return Err(format!("--reply-by-secs must be in 1..={MAX_REPLY_BY_SECS}").into());
    }
    let now = super::dedup::now_ms()?;
    Ok(now.saturating_add(secs.saturating_mul(1000)))
}

fn resend_args(args: &[String]) -> Result<()> {
    let (compact, binding_path, message_src) = parse_resend_args(args)?;
    let path = Path::new(binding_path);
    let binding = super::receipt::load_binding_readonly(path)?;
    let message = read_message(message_src)?;
    let result = super::resend::resend(path, &binding, &message, &Native);
    emit_send(&message, result, compact)
}

fn parse_resend_args(args: &[String]) -> Result<(bool, &str, &str)> {
    let mut mode: Option<bool> = None;
    let mut positional: Vec<&str> = Vec::new();
    for arg in args {
        if let Some(compact) = send_format_flag(arg) {
            set_format_mode(&mut mode, compact, "resend")?;
        } else if arg != "-" && arg.starts_with('-') {
            return Err(format!("unknown resend option: {arg}").into());
        } else {
            positional.push(arg);
        }
    }
    let [binding, message] = positional.as_slice() else {
        return Err(USAGE.into());
    };
    Ok((mode.unwrap_or(false), binding, message))
}
fn send_format_flag(flag: &str) -> Option<bool> {
    match flag {
        "--compact" => Some(true),
        "--json" => Some(false),
        _ => None,
    }
}
fn bind(config: &str, binding: &str) -> Result<()> {
    let binding = Path::new(binding);
    crate::config::absolute(binding)?;
    let config = serde_json::from_slice(&fs::read(config)?)?;
    let result = Binding::bind(config, &Native)?;
    write_new(binding, &serde_json::to_vec_pretty(&result)?)?;
    print(&result)
}
fn send(
    binding_path: &str,
    message: &str,
    compact: bool,
    verify: bool,
    cli_reply_by: Option<u64>,
    cli_sla_hint: Option<String>,
) -> Result<()> {
    let path = Path::new(binding_path);
    let binding = super::receipt::load_binding_readonly(path)?;
    let mut message = read_message(message)?;
    apply_liveness_overrides(&mut message, cli_reply_by, cli_sla_hint)?;
    if verify {
        require_verified_handoff(&binding, &message)?;
    }
    let result = super::send_with_receipts(path, &binding, &message, &Native);
    emit_send(&message, result, compact)
}

fn apply_liveness_overrides(
    message: &mut Message,
    cli_reply_by: Option<u64>,
    cli_sla_hint: Option<String>,
) -> Result<()> {
    if let Some(ms) = cli_reply_by {
        message.reply_by = Some(ms);
    }
    if let Some(hint) = cli_sla_hint {
        super::validate_sla_hint(&hint)?;
        message.sla_hint = Some(hint);
    }
    Ok(())
}
fn require_verified_handoff(binding: &Binding, message: &Message) -> Result<()> {
    let report = super::verify_message_handoff_with_binding(binding, message)?;
    if report.overall != super::VerificationStatus::Verified {
        return Err(format!(
            "handoff verification did not pass ({}): {}",
            report.overall,
            super::format_verification_compact(&report)
        )
        .into());
    }
    Ok(())
}
fn verify_handoff_args(args: &[String]) -> Result<()> {
    let (compact, fail_on_mismatch, source) = parse_verify_args(args)?;
    let message = read_message(source)?;
    let report = super::verify_message_handoff(&message)?;
    emit_verify_handoff(&report, compact)?;
    if fail_on_mismatch && report.overall != super::VerificationStatus::Verified {
        return Err(format!("handoff verification status: {}", report.overall).into());
    }
    Ok(())
}
fn parse_verify_args(args: &[String]) -> Result<(bool, bool, &str)> {
    let mut mode: Option<bool> = None;
    let mut fail_on_mismatch = false;
    let mut positional: Vec<&str> = Vec::new();
    for arg in args {
        feed_verify_arg(arg, &mut mode, &mut fail_on_mismatch, &mut positional)?;
    }
    let [source] = positional.as_slice() else {
        return Err(USAGE.into());
    };
    Ok((mode.unwrap_or(false), fail_on_mismatch, source))
}
fn feed_verify_arg<'a>(
    arg: &'a str,
    mode: &mut Option<bool>,
    fail_on_mismatch: &mut bool,
    positional: &mut Vec<&'a str>,
) -> Result<()> {
    if let Some(compact) = send_format_flag(arg) {
        return set_format_mode(mode, compact, "verify-handoff");
    }
    if arg == "--fail-on-mismatch" {
        *fail_on_mismatch = true;
        return Ok(());
    }
    if arg != "-" && arg.starts_with('-') {
        return Err(format!("unknown verify-handoff option: {arg}").into());
    }
    positional.push(arg);
    Ok(())
}
fn emit_verify_handoff(report: &super::HandoffVerification, compact: bool) -> Result<()> {
    if compact {
        println!("{}", super::format_verification_compact(report));
        return Ok(());
    }
    print(report)
}
fn query_args(args: &[String]) -> Result<()> {
    let (compact, binding_path, message_id) = parse_format_args("query", args)?;
    let path = Path::new(binding_path);
    let binding = super::receipt::load_binding_readonly(path)?;
    let report = super::receipt::query(path, &binding, message_id)?;
    emit_query(&report, compact)
}
fn reconcile_args(args: &[String]) -> Result<()> {
    let (compact, binding_path, message_id) = parse_format_args("reconcile", args)?;
    let path = Path::new(binding_path);
    let binding = super::receipt::load_binding_readonly(path)?;
    let report = super::reconcile(path, &binding, message_id, &Native)?;
    emit_reconcile(&report, compact)
}
fn emit_reconcile(report: &super::ReconcileReport, compact: bool) -> Result<()> {
    if compact {
        println!("{}", super::format_reconcile_compact(report));
        return Ok(());
    }
    print(report)
}
struct QueryParser<'a> {
    subcommand: &'a str,
    mode: Option<bool>,
    literal: bool,
    positional: Vec<&'a str>,
}
impl<'a> QueryParser<'a> {
    fn feed(&mut self, arg: &'a str) -> Result<()> {
        if self.literal {
            self.positional.push(arg);
            return Ok(());
        }
        if arg == "--" {
            self.literal = true;
            return Ok(());
        }
        self.feed_option_or_pos(arg)
    }
    fn feed_option_or_pos(&mut self, arg: &'a str) -> Result<()> {
        if let Some(compact) = send_format_flag(arg) {
            return set_format_mode(&mut self.mode, compact, self.subcommand);
        }
        if arg.starts_with('-') {
            return Err(format!("unknown {} option: {arg}", self.subcommand).into());
        }
        self.positional.push(arg);
        Ok(())
    }
}
fn parse_format_args<'a>(
    subcommand: &'a str,
    args: &'a [String],
) -> Result<(bool, &'a str, &'a str)> {
    let mut parser = QueryParser {
        subcommand,
        mode: None,
        literal: false,
        positional: Vec::new(),
    };
    for arg in args {
        parser.feed(arg)?;
    }
    let [binding, message_id] = parser.positional.as_slice() else {
        return Err(USAGE.into());
    };
    Ok((parser.mode.unwrap_or(false), binding, message_id))
}
fn set_format_mode(mode: &mut Option<bool>, compact: bool, subcommand: &str) -> Result<()> {
    if mode.is_some() {
        return Err(
            format!("conflicting or duplicate format option for message {subcommand}").into(),
        );
    }
    *mode = Some(compact);
    Ok(())
}
fn emit_query(report: &super::QueryReport, compact: bool) -> Result<()> {
    if compact {
        println!("{}", super::format_query_compact(report));
        return Ok(());
    }
    print(report)
}
fn read_message(source: &str) -> Result<Message> {
    let bytes = read_message_bytes(source)?;
    Ok(serde_json::from_slice(&bytes)?)
}
fn read_message_bytes(source: &str) -> Result<Vec<u8>> {
    if source == "-" {
        return read_stdin_bytes(std::io::stdin().lock());
    }
    read_message_file(Path::new(source))
}
fn read_message_file(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(format!("message input is not a regular file: {}", path.display()).into());
    }
    crate::fs_util::read_bounded(
        fs::File::open(path)?,
        MAX_STDIN_MESSAGE_BYTES as u64,
        "message file input",
    )
}
fn read_stdin_bytes(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_STDIN_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_STDIN_MESSAGE_BYTES {
        return Err(
            format!("stdin message input exceeds {MAX_STDIN_MESSAGE_BYTES} byte limit").into(),
        );
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err("stdin message input is empty".into());
    }
    Ok(bytes)
}
fn emit_send(message: &Message, result: Result<super::Receipt<'_>>, compact: bool) -> Result<()> {
    if !compact {
        return print(&result?);
    }
    match result {
        Ok(receipt) => {
            println!("{}", super::format_receipt(&receipt));
            Ok(())
        }
        Err(error) => Err(super::format::format_send_error_ref(message, error.as_ref())?.into()),
    }
}
fn source(path: &str, dir: &str) -> Result<()> {
    let path = Path::new(path);
    crate::config::absolute(path)?;
    let mut document: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let mut binding: Binding = serde_json::from_value(document.clone())?;
    binding.attach_source(Path::new(dir).join("team.json"))?;
    document["config"]["team_config"] = serde_json::to_value(&binding.config.team_config)?;
    replace_binding(path, &document)?;
    print(&binding)
}
/// Persist the preserved binding document through the existing atomic replacement helper.
fn replace_binding(path: &Path, document: &serde_json::Value) -> Result<()> {
    let parent = path.parent().ok_or("binding parent missing")?;
    let file = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid binding filename")?;
    crate::fs_util::replace_atomic(parent, file, &serde_json::to_vec_pretty(document)?, false)
}
fn print(value: &impl serde::Serialize) -> Result<()> {
    let encoded = serde_json::to_string_pretty(value)?;
    println!("{encoded}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingReader;
    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("broken stdin"))
        }
    }

    #[test]
    fn read_stdin_bytes_accepts_valid_and_max_sized_input() {
        let sample = br#"{"id":"m1","from":"a","to":"b","content":"ok"}"#;
        let out = read_stdin_bytes(&sample[..]).unwrap();
        assert_eq!(out, sample);

        let exact_max = vec![b'a'; MAX_STDIN_MESSAGE_BYTES];
        let out_max = read_stdin_bytes(&exact_max[..]).unwrap();
        assert_eq!(out_max.len(), MAX_STDIN_MESSAGE_BYTES);
    }

    #[test]
    fn read_stdin_bytes_rejects_empty_oversized_and_io_error() {
        let empty = read_stdin_bytes(&b""[..]).unwrap_err().to_string();
        assert!(empty.contains("empty"), "{empty}");

        let ws = read_stdin_bytes(&b" \n\t "[..]).unwrap_err().to_string();
        assert!(ws.contains("empty"), "{ws}");

        let over = vec![b'x'; MAX_STDIN_MESSAGE_BYTES + 1];
        let over_err = read_stdin_bytes(&over[..]).unwrap_err().to_string();
        assert!(over_err.contains("exceeds"), "{over_err}");

        let io_err = read_stdin_bytes(FailingReader).unwrap_err().to_string();
        assert!(io_err.contains("broken stdin"), "{io_err}");
    }

    #[test]
    fn read_message_file_rejects_fifo_and_oversized_and_reconcile_errors_name_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("msg.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let fifo_err = read_message_file(&fifo).unwrap_err().to_string();
        assert!(fifo_err.contains("not a regular file"), "{fifo_err}");

        let huge = dir.path().join("huge.json");
        fs::write(&huge, vec![b'a'; MAX_STDIN_MESSAGE_BYTES + 1]).unwrap();
        let huge_err = read_message_file(&huge).unwrap_err().to_string();
        assert!(huge_err.contains("exceeds"), "{huge_err}");

        let bad_opt = parse_format_args("reconcile", &["--bogus".into()])
            .unwrap_err()
            .to_string();
        assert!(bad_opt.contains("unknown reconcile option"), "{bad_opt}");
        let dup_opt = parse_format_args(
            "reconcile",
            &["--compact".into(), "--json".into(), "b".into(), "id".into()],
        )
        .unwrap_err()
        .to_string();
        assert!(dup_opt.contains("for message reconcile"), "{dup_opt}");
    }
}
