//! Standalone static command rules; host/session selection is explicit.
mod ansi;
mod assets;
mod codex;
mod hook;
mod normalize;
mod python;
mod session;
mod shell;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub use hook::{Decision, cli};

use serde::{Deserialize, Serialize};

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub base_dir: PathBuf,
    #[serde(default)]
    pub skip_source: Vec<Vec<String>>,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub allow: Vec<Vec<String>>,
    pub feedback: Feedback,
    #[serde(default = "python_calls")]
    pub python_calls: Vec<String>,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub argv: Vec<String>,
    pub label: String,
}
fn python_calls() -> Vec<String> {
    [
        "subprocess.run",
        "subprocess.call",
        "subprocess.check_call",
        "subprocess.check_output",
        "subprocess.Popen",
        "os.system",
        "os.popen",
        "os.execv",
        "os.execve",
        "os.execvp",
        "os.execvpe",
        "os.spawnv",
        "os.spawnve",
        "os.spawnvp",
        "os.spawnvpe",
        "os.posix_spawn",
        "os.posix_spawnp",
    ]
    .map(String::from)
    .into()
}
fn timeout() -> u64 {
    3_000
}
impl Policy {
    pub fn validate(&self) -> Result<()> {
        absolute(&self.base_dir)?;
        self.feedback.validate()?;
        if self.entries.is_empty() || !(1..=5_000).contains(&self.timeout_ms) {
            return Err("tool policy needs entries and timeout_ms in 1..5000".into());
        }
        for entry in &self.entries {
            validate_argv(&entry.argv)?;
            normalize::argv(&entry.argv, Some(&self.base_dir))?;
            nonblank(&entry.label)?;
        }
        self.validate_allow()
    }
    fn validate_allow(&self) -> Result<()> {
        self.validate_exception_entries()?;
        for argv in &self.allow {
            cargo_target(&normalize::argv(argv, Some(&self.base_dir))?)?;
        }
        self.validate_source_exceptions()?;
        for call in &self.python_calls {
            nonblank(call)?;
        }
        Ok(())
    }
    fn validate_exception_entries(&self) -> Result<()> {
        for argv in &self.allow {
            validate_argv(argv)?;
            let canonical = normalize::argv(argv, Some(&self.base_dir))?;
            if !self.entries.iter().any(|entry| {
                normalize::argv(&entry.argv, Some(&self.base_dir)).is_ok_and(|prefix| {
                    canonical.starts_with(&prefix) && canonical.len() > prefix.len()
                })
            }) {
                return Err(
                    "a targeted exception must extend a configured entry with exact arguments"
                        .into(),
                );
            }
        }
        Ok(())
    }
    fn validate_source_exceptions(&self) -> Result<()> {
        for argv in &self.skip_source {
            if !self.allow.contains(argv)
                || !normalize::python_script(&normalize::argv(argv, Some(&self.base_dir))?)
            {
                return Err(
                    "skip_source must name an exact allow entry for a Python script".into(),
                );
            }
        }
        Ok(())
    }
}
fn cargo_target(argv: &[String]) -> Result<()> {
    if !argv.starts_with(&["cargo".into(), "test".into()]) {
        return Ok(());
    }
    let arguments = &argv[2..];
    let end = arguments
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(arguments.len());
    if arguments[..end].iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--all"
                | "--workspace"
                | "--all-targets"
                | "--tests"
                | "--bins"
                | "--benches"
                | "--lib"
                | "--doc"
                | "--examples"
        )
    }) {
        return Err("cargo test exception cannot select a full test sweep".into());
    }
    let target = cargo_test_targets(arguments)?;
    let filter = arguments.first().is_some_and(|arg| concrete(arg));
    if !target && !filter {
        return Err(
            "cargo test exception needs a concrete --test target or a leading test filter".into(),
        );
    }
    Ok(())
}
fn cargo_test_targets(arguments: &[String]) -> Result<bool> {
    let mut args = arguments.iter();
    let mut selected = false;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let target = if arg == "--test" {
            Some(args.next().ok_or("Cargo --test target missing")?.as_str())
        } else {
            arg.strip_prefix("--test=")
        };
        if let Some(target) = target {
            if !concrete(target) {
                return Err("every Cargo --test target must be concrete".into());
            }
            selected = true;
        }
    }
    Ok(selected)
}
fn concrete(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('-') && !value.contains(['*', '?', '[', '\0'])
}
fn nonblank(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.contains('\0') || value.len() > 16_384 {
        return Err(
            "tool policy strings must have 1..16384 UTF-8 bytes, be nonblank and contain no NUL"
                .into(),
        );
    }
    Ok(())
}
fn validate_argv(argv: &[String]) -> Result<()> {
    if argv.is_empty() {
        return Err("tool policy argv must not be empty".into());
    }
    for arg in argv {
        nonblank(arg)?;
    }
    Ok(())
}

#[derive(Debug, Default, Serialize)]
pub struct Scan {
    pub entry: Option<String>,
    pub unresolved: bool,
}
struct Compiled {
    entries: Vec<(Vec<String>, String)>,
    allow: Vec<Vec<String>>,
    skip_source: Vec<Vec<String>>,
}
impl Compiled {
    fn from_policy(policy: &Policy) -> Result<Self> {
        let base = Some(policy.base_dir.as_path());
        let entries = policy
            .entries
            .iter()
            .map(|e| Ok((normalize::argv(&e.argv, base)?, e.label.clone())))
            .collect::<Result<Vec<_>>>()?;
        let allow = policy
            .allow
            .iter()
            .map(|a| normalize::argv(a, base))
            .collect::<Result<Vec<_>>>()?;
        let skip_source = policy
            .skip_source
            .iter()
            .map(|s| normalize::argv(s, base))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            entries,
            allow,
            skip_source,
        })
    }
}
pub struct Scanner<'a> {
    policy: &'a Policy,
    compiled: Compiled,
    parser: tree_sitter::Parser,
    cwd: PathBuf,
    scan: Scan,
    depth: usize,
    cwd_known: bool,
}
/// Synchronous analysis; the native CLI applies its finite timeout around the scan.
pub fn inspect(policy: &Policy, cwd: &Path, command: &str) -> Result<Scan> {
    policy.validate()?;
    scan(policy, cwd, command)
}
fn scan(policy: &Policy, cwd: &Path, command: &str) -> Result<Scan> {
    absolute(cwd)?;
    let compiled = Compiled::from_policy(policy)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_bash::LANGUAGE.into())?;
    let mut scanner = Scanner {
        policy,
        compiled,
        parser,
        cwd: cwd.into(),
        scan: Scan::default(),
        depth: 0,
        cwd_known: true,
    };
    scanner.shell(command)?;
    Ok(scanner.scan)
}
impl Scanner<'_> {
    fn argv(&mut self, argv: &[String], stdin: Option<&str>) -> Result<()> {
        if self.depth >= 16 {
            return Err("tool policy wrapper nesting exceeds 16".into());
        }
        self.depth += 1;
        let result = self.check_argv(argv, stdin);
        self.depth -= 1;
        result
    }
    fn check_argv(&mut self, argv: &[String], stdin: Option<&str>) -> Result<()> {
        let argv = normalize::argv(argv, self.cwd_known.then_some(self.cwd.as_path()))?;
        self.scan.unresolved |= argv.iter().any(|arg| arg.contains('\0'));
        if self.compiled.allow.iter().any(|a| a == &argv) {
            if self.compiled.skip_source.iter().any(|s| s == &argv) {
                return Ok(());
            }
            return self.wrapped(&argv, stdin);
        }
        for (prefix, label) in &self.compiled.entries {
            if argv.starts_with(prefix) {
                self.scan.entry.get_or_insert(label.clone());
                return Ok(());
            }
        }
        self.wrapped(&argv, stdin)
    }
    fn wrapped(&mut self, argv: &[String], stdin: Option<&str>) -> Result<()> {
        let Some(program) = argv.first().map(String::as_str) else {
            return Ok(());
        };
        match program {
            "npm" => {
                self.scan.unresolved = true;
                Ok(())
            }
            "cd" => {
                self.cwd_known = false;
                self.scan.unresolved = true;
                Ok(())
            }
            "eval" => self.eval_wrapper(&argv[1..]),
            p if is_wrapper(p) => self.wrapper(p, &argv[1..], stdin),
            "sh" | "bash" | "dash" | "zsh" => self.shell_wrapper(&argv[1..], stdin),
            name if normalize::python(name) => self.python_entry(&argv[1..], stdin),
            _ => Ok(()),
        }
    }
    fn eval_wrapper(&mut self, args: &[String]) -> Result<()> {
        let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
        if args.is_empty() || args.iter().any(|a| a.contains('\0')) {
            self.scan.unresolved = true;
            return Ok(());
        }
        self.shell(&args.join(" "))
    }
    fn wrapper(&mut self, program: &str, args: &[String], stdin: Option<&str>) -> Result<()> {
        if program == "command"
            && args
                .first()
                .is_some_and(|arg| matches!(arg.as_str(), "-v" | "-V"))
        {
            return Ok(());
        }
        if program == "env"
            && let Some(expanded) = env_split_string(args)
        {
            return self.argv(&expanded, stdin);
        }
        if let Some(args) = wrapper_args(program, args) {
            return self.argv(args, stdin);
        }
        self.scan.unresolved = true;
        Ok(())
    }
    fn shell_wrapper(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        match shell_source(args)? {
            ShellSource::Command(source) => self.shell(source),
            ShellSource::Stdin => self.shell(stdin.ok_or("shell stdin source unavailable")?),
            ShellSource::Unresolved => {
                self.scan.unresolved = true;
                Ok(())
            }
        }
    }
}
enum ShellSource<'a> {
    Command(&'a str),
    Stdin,
    Unresolved,
}
fn shell_source(args: &[String]) -> Result<ShellSource<'_>> {
    let Some((index, command, stdin)) = shell_options(args) else {
        return Ok(ShellSource::Unresolved);
    };
    if command {
        return Ok(ShellSource::Command(
            args.get(index).ok_or("shell -c source missing")?,
        ));
    }
    if stdin || index == args.len() {
        return Ok(ShellSource::Stdin);
    }
    Ok(ShellSource::Unresolved)
}
fn shell_options(args: &[String]) -> Option<(usize, bool, bool)> {
    let (mut command, mut stdin) = (false, false);
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if matches!(arg.as_str(), "--" | "-") {
            return Some((index + 1, command, stdin));
        }
        if matches!(arg.as_str(), "-o" | "+o") {
            index += 2;
            continue;
        }
        if shell_script(arg) {
            return Some((index, command, stdin));
        }
        if !parse_shell_flags(arg, &mut command, &mut stdin) {
            return None;
        }
        index += 1;
    }
    Some((args.len(), command, stdin))
}
fn parse_shell_flags(arg: &str, command: &mut bool, stdin: &mut bool) -> bool {
    let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) else {
        return false;
    };
    for ch in flags.chars() {
        match ch {
            'c' => *command = true,
            's' => *stdin = true,
            'l' | 'e' | 'x' | 'u' | 'v' | 'i' | 'r' | 'f' | 'h' | 'm' | 'n' | 'p' => {}
            _ => return false,
        }
    }
    true
}
fn shell_script(arg: &str) -> bool {
    !arg.starts_with('-')
}
pub(crate) fn is_wrapper(program: &str) -> bool {
    matches!(
        program,
        "env" | "command" | "exec" | "nohup" | "timeout" | "nice" | "stdbuf" | "setsid"
    )
}
fn env_split_string(args: &[String]) -> Option<Vec<String>> {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "-S" {
            let split = shlex::split(args.get(index + 1)?)?;
            let mut out = split;
            out.extend_from_slice(&args[index + 2..]);
            return Some(out);
        }
        if let Some(rest) = arg.strip_prefix("--split-string=") {
            let mut out = shlex::split(rest)?;
            out.extend_from_slice(&args[index + 1..]);
            return Some(out);
        }
        let width = wrapper_width("env", arg)?;
        if width == 0 {
            return None;
        }
        index += width;
    }
    None
}
fn wrapper_args<'a>(program: &str, args: &'a [String]) -> Option<&'a [String]> {
    let mut index = 0;
    let mut skip_positional = usize::from(program == "timeout");
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            return args.get(index + 1 + skip_positional..);
        }
        let width = wrapper_width(program, arg)?;
        if width == 0 {
            if skip_positional > 0 {
                skip_positional -= 1;
                index += 1;
                continue;
            }
            return Some(&args[index..]);
        }
        index += width;
        if index > args.len() {
            return None;
        }
    }
    Some(&args[index..])
}
fn wrapper_width(program: &str, arg: &str) -> Option<usize> {
    if !arg.starts_with('-') {
        return Some(usize::from(program == "env" && arg.contains('=')));
    }
    wrapper_option_width(program, arg)
}
fn wrapper_option_width(program: &str, arg: &str) -> Option<usize> {
    match program {
        "env" => env_option_width(arg),
        "command" => matches!(arg, "-p").then_some(1),
        "exec" => exec_option_width(arg),
        "timeout" => timeout_option_width(arg),
        "nice" => nice_option_width(arg),
        "stdbuf" => stdbuf_option_width(arg),
        "setsid" => matches!(arg, "-c" | "-f" | "-w" | "--ctty" | "--fork" | "--wait").then_some(1),
        _ => None,
    }
}
fn exec_option_width(arg: &str) -> Option<usize> {
    match arg {
        "-c" | "-l" => Some(1),
        "-a" => Some(2),
        _ => None,
    }
}
fn env_option_width(arg: &str) -> Option<usize> {
    if matches!(arg, "-i" | "--ignore-environment")
        || arg.starts_with("--unset=")
        || arg.starts_with("--chdir=")
        || (arg.starts_with("-u") && arg.len() > 2)
    {
        return Some(1);
    }
    matches!(arg, "-u" | "--unset" | "-C" | "--chdir").then_some(2)
}
fn timeout_option_width(arg: &str) -> Option<usize> {
    if matches!(
        arg,
        "--preserve-status" | "--foreground" | "-v" | "--verbose"
    ) || arg.starts_with("--kill-after=")
        || arg.starts_with("--signal=")
    {
        return Some(1);
    }
    matches!(arg, "-k" | "--kill-after" | "-s" | "--signal").then_some(2)
}
fn nice_option_width(arg: &str) -> Option<usize> {
    if arg == "-n" || arg == "--adjustment" {
        return Some(2);
    }
    (arg.starts_with("--adjustment=")
        || arg
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    .then_some(1)
}
fn stdbuf_option_width(arg: &str) -> Option<usize> {
    if matches!(arg, "-i" | "-o" | "-e" | "--input" | "--output" | "--error") {
        return Some(2);
    }
    (["-i", "-o", "-e", "--input=", "--output=", "--error="]
        .iter()
        .any(|p| arg.starts_with(p) && arg.len() > p.len()))
    .then_some(1)
}
pub(crate) fn cargo_global(argv: &mut Vec<String>) {
    while let Some(arg) = argv.get(1) {
        let width = cargo_option(arg);
        if width == 0 || argv.len() <= width {
            break;
        }
        argv.drain(1..=width);
    }
    if let Some(sub) = argv.get_mut(1) {
        cargo_alias(sub);
    }
}
fn cargo_alias(sub: &mut String) {
    let canonical = match sub.as_str() {
        "t" => "test",
        "b" => "build",
        "c" => "check",
        "r" => "run",
        _ => return,
    };
    *sub = canonical.into();
}
fn cargo_option(arg: &str) -> usize {
    if cargo_flag(arg) {
        return 1;
    }
    if matches!(
        arg,
        "--color" | "--config" | "--manifest-path" | "--target-dir" | "-C" | "-Z"
    ) {
        return 2;
    }
    0
}
fn cargo_flag(arg: &str) -> bool {
    arg.starts_with('+')
        || matches!(
            arg,
            "--locked" | "--offline" | "--frozen" | "--quiet" | "--verbose"
        )
        || repeated_flag(arg, b'v')
        || repeated_flag(arg, b'q')
        || [
            "--color=",
            "--config=",
            "--manifest-path=",
            "--target-dir=",
            "-C=",
            "-Z=",
        ]
        .iter()
        .any(|prefix| arg.starts_with(prefix))
}
fn repeated_flag(arg: &str, ch: u8) -> bool {
    arg.len() >= 2 && arg.as_bytes()[0] == b'-' && arg.as_bytes()[1..].iter().all(|b| *b == ch)
}
pub(crate) fn bounded_source(source: &str) -> Result<()> {
    if source.len() > 1_048_576 {
        return Err("tool policy source exceeds 1 MiB".into());
    }
    Ok(())
}

pub fn absolute(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err("path must be absolute".into());
    }
    Ok(())
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Feedback {
    Text(String),
    Detail(FeedbackDetail),
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FeedbackDetail {
    pub reason: String,
    #[serde(default)]
    pub responsibility: Option<String>,
    #[serde(default)]
    pub next: Option<String>,
}
impl Feedback {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Text(text) => nonblank(text),
            Self::Detail(detail) => {
                nonblank(&detail.reason)?;
                for value in [&detail.responsibility, &detail.next].into_iter().flatten() {
                    nonblank(value)?;
                }
                Ok(())
            }
        }
    }
    fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Detail(detail) => [
                &Some(detail.reason.clone()),
                &detail.responsibility,
                &detail.next,
            ]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n"),
        }
    }
}
