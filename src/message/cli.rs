use super::{Binding, Message, Native};
use crate::{Result, feedback::model::write_new};
use std::{fs, io::Read, path::Path};

const USAGE: &str = "usage: crewmoor message bind CONFIG NEW_BINDING | send [--compact|--json] BINDING (MESSAGE|-) [--verify-handoff] | query [--compact|--json] [--] BINDING MESSAGE_ID | reconcile [--compact|--json] [--] BINDING MESSAGE_ID | verify-handoff [--compact|--json] [--fail-on-mismatch] (MESSAGE|-) | source BINDING TEAM_DIR";
/// Upper bound on raw stdin JSON bytes; accommodates a worst-case `\uXXXX`-escaped
/// 16,384-byte UTF-8 `content` plus metadata while preventing unbounded memory reads.
const MAX_STDIN_MESSAGE_BYTES: usize = 256 * 1024;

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
fn send_args(args: &[String]) -> Result<()> {
    let mut mode: Option<bool> = None;
    let mut verify = false;
    let mut positional: Vec<&str> = Vec::new();
    for arg in args {
        feed_send_arg(arg, &mut mode, &mut verify, &mut positional)?;
    }
    let [binding, message] = positional.as_slice() else {
        return Err(USAGE.into());
    };
    send(binding, message, mode.unwrap_or(false), verify)
}
fn feed_send_arg<'a>(
    arg: &'a str,
    mode: &mut Option<bool>,
    verify: &mut bool,
    positional: &mut Vec<&'a str>,
) -> Result<()> {
    if let Some(compact) = send_format_flag(arg) {
        return set_format_mode(mode, compact, "send");
    }
    if arg == "--verify-handoff" {
        *verify = true;
        return Ok(());
    }
    positional.push(arg);
    Ok(())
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
fn send(binding_path: &str, message: &str, compact: bool, verify: bool) -> Result<()> {
    let path = Path::new(binding_path);
    let binding = super::receipt::load_binding_readonly(path)?;
    let message = read_message(message)?;
    if verify {
        require_verified_handoff(&binding, &message)?;
    }
    let result = super::send_with_receipts(path, &binding, &message, &Native);
    emit_send(&message, result, compact)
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
