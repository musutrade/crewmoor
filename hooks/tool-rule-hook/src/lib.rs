//! Standalone static command rules; host/session selection is explicit.
mod ansi;
mod assets;
pub mod authority;
mod codex;
mod hook;
mod normalize;
pub mod policy_kernel;
mod python;
mod session;
mod shell;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub use hook::{Decision, cli};

use policy_kernel::{CargoArgClass, CommandEvalFacts, CommandVerdict, ManagedTool, WrapperOption};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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
    #[serde(default)]
    pub strict_unresolved: bool,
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
        "subprocess.getoutput",
        "subprocess.getstatusoutput",
        "os.system",
        "os.popen",
        "os.execv",
        "os.execve",
        "os.execvp",
        "os.execvpe",
        "os.execl",
        "os.execle",
        "os.execlp",
        "os.execlpe",
        "os.spawnv",
        "os.spawnve",
        "os.spawnvp",
        "os.spawnvpe",
        "os.spawnl",
        "os.spawnle",
        "os.spawnlp",
        "os.spawnlpe",
        "os.posix_spawn",
        "os.posix_spawnp",
        "asyncio.create_subprocess_exec",
        "asyncio.create_subprocess_shell",
        "pty.spawn",
        "runpy.run_path",
        "runpy.run_module",
        "exec",
        "eval",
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
            validate_cargo_allow_flags(argv)?;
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
            if !self.matches_any_entry_prefix(&canonical)? {
                return Err(
                    "a targeted exception must extend a configured entry with exact arguments"
                        .into(),
                );
            }
        }
        Ok(())
    }
    fn matches_any_entry_prefix(&self, canonical: &[String]) -> Result<bool> {
        for entry in &self.entries {
            let prefix = normalize::argv(&entry.argv, Some(&self.base_dir))?;
            if canonical.starts_with(&prefix) && canonical.len() > prefix.len() {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn validate_source_exceptions(&self) -> Result<()> {
        for argv in &self.skip_source {
            let canonical = normalize::argv(argv, Some(&self.base_dir))?;
            if !self.allow.contains(argv) || !normalize::python_script(&canonical)? {
                return Err(
                    "skip_source must name an exact allow entry for a Python script".into(),
                );
            }
        }
        Ok(())
    }
}
fn validate_cargo_allow_flags(argv: &[String]) -> Result<()> {
    let Some(first) = argv.first() else {
        return Ok(());
    };
    if authority::classify_managed_tool(normalize::program_name(first).as_bytes())?
        != ManagedTool::Cargo
    {
        return Ok(());
    }
    for arg in &argv[1..] {
        if arg == "--" {
            break;
        }
        let cls = authority::classify_cargo_arg(arg.as_bytes())?;
        if matches!(
            cls,
            CargoArgClass::DisqualifyingFlag1 | CargoArgClass::DisqualifyingFlag2
        ) {
            return Err(
                "cargo allow exception cannot contain --config, --manifest-path, -C, or -Z".into(),
            );
        }
    }
    Ok(())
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
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CommandFlags {
    pub has_dynamic: bool,
    pub has_non_stdin_fd_decoy: bool,
    pub has_shell_control_bypass: bool,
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
            .map(|a| normalize::argv_for_allow(a, base))
            .collect::<Result<Vec<_>>>()?;
        let skip_source = policy
            .skip_source
            .iter()
            .map(|s| normalize::argv_for_allow(s, base))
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
    cargo_aliases: BTreeMap<String, Vec<String>>,
    has_cargo_alias_env: bool,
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
        cargo_aliases: BTreeMap::new(),
        has_cargo_alias_env: false,
    };
    scanner.shell(command)?;
    Ok(scanner.scan)
}
impl Scanner<'_> {
    fn argv(&mut self, argv: &[String], stdin: Option<&str>) -> Result<()> {
        self.argv_with_flags(argv, stdin, CommandFlags::default())
    }
    pub(crate) fn argv_with_flags(
        &mut self,
        argv: &[String],
        stdin: Option<&str>,
        flags: CommandFlags,
    ) -> Result<()> {
        if self.depth >= 16 {
            return Err("tool policy wrapper nesting exceeds 16".into());
        }
        self.depth += 1;
        let result = self.check_argv(argv, stdin, flags);
        self.depth -= 1;
        result
    }
    fn check_argv(
        &mut self,
        argv: &[String],
        stdin: Option<&str>,
        flags: CommandFlags,
    ) -> Result<()> {
        let Some(first) = argv.first() else {
            return Ok(());
        };
        let tool = authority::classify_managed_tool(normalize::program_name(first).as_bytes())?;
        let cwd = self.cwd_known.then_some(self.cwd.as_path());
        let (allow_argv, entries_argv, cargo_disq) = self.normalize_pair(tool, argv, cwd)?;
        let eval = self.build_eval_facts(tool, &allow_argv, &entries_argv, cargo_disq, flags);
        let verdict = authority::decide_command_verdict(eval.facts)?;
        self.apply_verdict(verdict, eval.matched_entry, tool, &entries_argv, stdin)
    }

    fn normalize_pair(
        &self,
        tool: ManagedTool,
        argv: &[String],
        cwd: Option<&Path>,
    ) -> Result<(Vec<String>, Vec<String>, bool)> {
        let allow_argv = normalize::argv_for_allow(argv, cwd)?;
        if tool != ManagedTool::Cargo {
            return Ok((allow_argv, normalize::argv(argv, cwd)?, false));
        }
        let mut inline_aliases = self.cargo_aliases.clone();
        let disq = inspect_cargo_disqualifiers(argv, &mut inline_aliases)?;
        let mut entries_argv = argv.to_vec();
        entries_argv[0] = "cargo".into();
        cargo_global(&mut entries_argv)?;
        expand_cargo_user_alias(&mut entries_argv, &inline_aliases);
        Ok((allow_argv, entries_argv, disq))
    }

    fn build_eval_facts(
        &self,
        tool: ManagedTool,
        allow_argv: &[String],
        entries_argv: &[String],
        cargo_disq: bool,
        flags: CommandFlags,
    ) -> EvalBuild {
        let matched_entry = self
            .compiled
            .entries
            .iter()
            .find(|(prefix, _)| entries_argv.starts_with(prefix))
            .map(|(_, label)| label.clone());
        let has_dynamic = flags.has_dynamic || entries_argv.iter().any(|a| a.contains('\0'));
        let dynamic_program = entries_argv
            .first()
            .is_some_and(|program| program.contains('\0'));
        let facts = CommandEvalFacts {
            raw_matches_allow: self.compiled.allow.iter().any(|a| a == allow_argv),
            raw_matches_skip_source: self.compiled.skip_source.iter().any(|s| s == allow_argv),
            normalized_matches_entry: matched_entry.is_some(),
            has_cargo_disqualifying_flag: cargo_disq,
            has_cargo_alias_env: self.has_cargo_alias_env,
            is_managed_tool: tool != ManagedTool::Unknown || dynamic_program,
            has_unknown_flag: false,
            has_dynamic_expansion: has_dynamic,
            has_multiple_stdin_redirects: false,
            has_non_stdin_fd_decoy: flags.has_non_stdin_fd_decoy,
            has_shell_control_bypass: flags.has_shell_control_bypass,
            strict_unresolved: self.policy.strict_unresolved,
        };
        EvalBuild {
            facts,
            matched_entry,
        }
    }

    fn apply_verdict(
        &mut self,
        verdict: CommandVerdict,
        matched_entry: Option<String>,
        tool: ManagedTool,
        entries_argv: &[String],
        stdin: Option<&str>,
    ) -> Result<()> {
        match verdict {
            CommandVerdict::AllowSkipSource => Ok(()),
            CommandVerdict::Allow | CommandVerdict::NoMatch => {
                self.wrapped(tool, entries_argv, stdin)
            }
            CommandVerdict::DenyEntry => {
                self.scan
                    .entry
                    .get_or_insert(matched_entry.unwrap_or_else(|| "cargo policy guard".into()));
                Ok(())
            }
            CommandVerdict::DenyUnresolved => {
                self.mark_unresolved_deny();
                Ok(())
            }
            CommandVerdict::Unresolved => {
                self.scan.unresolved = true;
                self.wrapped(tool, entries_argv, stdin)
            }
        }
    }

    fn mark_unresolved_deny(&mut self) {
        self.scan.unresolved = true;
        self.scan
            .entry
            .get_or_insert("unresolved managed command".into());
    }

    fn mark_unresolved(&mut self, managed: bool) -> Result<()> {
        self.scan.unresolved = true;
        if managed && self.policy.strict_unresolved {
            let verdict = authority::decide_command_verdict(CommandEvalFacts {
                raw_matches_allow: false,
                raw_matches_skip_source: false,
                normalized_matches_entry: false,
                has_cargo_disqualifying_flag: false,
                has_cargo_alias_env: false,
                is_managed_tool: true,
                has_unknown_flag: true,
                has_dynamic_expansion: false,
                has_multiple_stdin_redirects: false,
                has_non_stdin_fd_decoy: false,
                has_shell_control_bypass: false,
                strict_unresolved: true,
            })?;
            if verdict == CommandVerdict::DenyUnresolved {
                self.mark_unresolved_deny();
            }
        }
        Ok(())
    }

    fn wrapped(&mut self, tool: ManagedTool, argv: &[String], stdin: Option<&str>) -> Result<()> {
        match tool {
            ManagedTool::Npm => self.mark_unresolved(true),
            ManagedTool::Cd | ManagedTool::Pushd | ManagedTool::Popd => {
                self.cwd_known = false;
                self.mark_unresolved(true)
            }
            ManagedTool::Eval => self.eval_wrapper(&argv[1..]),
            ManagedTool::Builtin => self.builtin_wrapper(&argv[1..], stdin),
            ManagedTool::Trap => self.trap_wrapper(&argv[1..]),
            ManagedTool::Source => self.source_wrapper(&argv[1..]),
            _ => self.wrapped_exec(tool, argv, stdin),
        }
    }

    fn wrapped_exec(
        &mut self,
        tool: ManagedTool,
        argv: &[String],
        stdin: Option<&str>,
    ) -> Result<()> {
        match tool {
            ManagedTool::Env => self.env_wrapper(&argv[1..], stdin),
            ManagedTool::Shell => self.shell_wrapper(&argv[1..], stdin),
            ManagedTool::Python => self.python_entry(&argv[1..], stdin),
            t if is_wrapper_tool(t) => self.wrapper(t, &argv[1..], stdin),
            _ => Ok(()),
        }
    }

    fn eval_wrapper(&mut self, args: &[String]) -> Result<()> {
        let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
        if args.is_empty() || args.iter().any(|a| a.contains('\0')) {
            return self.mark_unresolved(true);
        }
        self.shell(&args.join(" "))
    }

    fn builtin_wrapper(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
        if args.is_empty() {
            return self.mark_unresolved(true);
        }
        self.argv(args, stdin)
    }

    fn trap_wrapper(&mut self, args: &[String]) -> Result<()> {
        let Some(action) = trap_action(args) else {
            return Ok(());
        };
        if action.contains('\0') {
            return self.mark_unresolved(true);
        }
        self.shell(action)
    }

    fn source_wrapper(&mut self, args: &[String]) -> Result<()> {
        let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
        let Some(target) = args.first() else {
            return Err("source script path missing".into());
        };
        if target.contains('\0') {
            return Err("dynamic source script path is unsupported".into());
        }
        let path = shell::source_path(self.cwd_known.then_some(self.cwd.as_path()), target)?;
        self.shell(&shell::read_source(&path)?)
    }

    fn env_wrapper(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        let saved_cwd = (self.cwd.clone(), self.cwd_known);
        let saved_env = (self.cargo_aliases.clone(), self.has_cargo_alias_env);
        let result = self.env_step(args, stdin);
        self.cwd = saved_cwd.0;
        self.cwd_known = saved_cwd.1;
        self.cargo_aliases = saved_env.0;
        self.has_cargo_alias_env = saved_env.1;
        result
    }

    fn env_step(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        let mut index = 0;
        while let Some(arg) = args.get(index) {
            let opt = authority::classify_wrapper_option(ManagedTool::Env, arg.as_bytes())?;
            if let Some(done) = self.env_option(args, index, opt, stdin)? {
                return done;
            }
            index += env_advance(opt);
        }
        Ok(())
    }

    fn env_option(
        &mut self,
        args: &[String],
        index: usize,
        opt: WrapperOption,
        stdin: Option<&str>,
    ) -> Result<Option<Result<()>>> {
        match opt {
            WrapperOption::EndOfOptions => Ok(Some(self.argv(&args[index + 1..], stdin))),
            WrapperOption::Positional => Ok(Some(self.argv(&args[index..], stdin))),
            WrapperOption::EnvAssign => {
                let arg = &args[index];
                let val = arg.split_once('=').map(|(_, v)| v);
                self.apply_env_assignment(arg, val)?;
                Ok(None)
            }
            _ => self.env_flag_option(args, index, opt, stdin),
        }
    }

    fn env_flag_option(
        &mut self,
        args: &[String],
        index: usize,
        opt: WrapperOption,
        stdin: Option<&str>,
    ) -> Result<Option<Result<()>>> {
        match opt {
            WrapperOption::EnvSplit1 | WrapperOption::EnvSplit2 => {
                Ok(Some(self.env_split(args, index, opt, stdin)))
            }
            WrapperOption::EnvChdir1 | WrapperOption::EnvChdir2 => {
                self.apply_env_chdir(args, index, opt)?;
                Ok(None)
            }
            WrapperOption::Flag1 => Ok(None),
            WrapperOption::Flag2 => {
                args.get(index + 1).ok_or("env option operand missing")?;
                Ok(None)
            }
            _ => Ok(Some(self.mark_unresolved(true))),
        }
    }

    fn env_split(
        &mut self,
        args: &[String],
        index: usize,
        opt: WrapperOption,
        stdin: Option<&str>,
    ) -> Result<()> {
        let (raw, rest_start) = extract_env_split_raw(args, index, opt)?;
        let Some(mut expanded) = shlex::split(raw) else {
            return self.mark_unresolved(true);
        };
        expanded.extend_from_slice(&args[rest_start..]);
        self.run_env_nested(&expanded, stdin)
    }

    fn run_env_nested(&mut self, expanded: &[String], stdin: Option<&str>) -> Result<()> {
        if self.depth >= 16 {
            return Err("tool policy wrapper nesting exceeds 16".into());
        }
        self.depth += 1;
        let res = self.env_step(expanded, stdin);
        self.depth -= 1;
        res
    }

    fn apply_env_chdir(&mut self, args: &[String], index: usize, opt: WrapperOption) -> Result<()> {
        let dir = extract_env_chdir_dir(args, index, opt)?;
        if dir.contains('\0') {
            self.cwd_known = false;
            self.scan.unresolved = true;
            return Ok(());
        }
        self.update_cwd(dir);
        Ok(())
    }

    fn update_cwd(&mut self, dir: &str) {
        if Path::new(dir).is_absolute() {
            self.cwd_known = true;
            self.cwd = PathBuf::from(dir);
        } else if self.cwd_known {
            self.cwd = self.cwd.join(dir);
        }
    }

    fn wrapper(&mut self, tool: ManagedTool, args: &[String], stdin: Option<&str>) -> Result<()> {
        if is_command_query(tool, args)? {
            return Ok(());
        }
        if let Some(next) = wrapper_args(tool, args)? {
            return self.argv(next, stdin);
        }
        self.mark_unresolved(true)
    }

    fn shell_wrapper(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        match shell_source(args)? {
            ShellSource::Command(source) => self.shell(source),
            ShellSource::Stdin => self.shell(stdin.ok_or("shell stdin source unavailable")?),
            ShellSource::Unresolved => self.mark_unresolved(true),
        }
    }

    pub(crate) fn record_cargo_alias_env(&mut self, assign: &str, literal_val: Option<&str>) {
        self.has_cargo_alias_env = true;
        if let Some((name, tokens)) = parse_cargo_alias_env(assign, literal_val) {
            self.cargo_aliases.insert(name, tokens);
        }
    }
}

fn trap_action(args: &[String]) -> Option<&str> {
    let rest = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
    let first = rest.first()?;
    if matches!(first.as_str(), "-p" | "-l" | "-" | "") {
        return None;
    }
    Some(first.as_str())
}

fn extract_env_split_raw(
    args: &[String],
    index: usize,
    opt: WrapperOption,
) -> Result<(&str, usize)> {
    if opt == WrapperOption::EnvSplit2 {
        let raw = args
            .get(index + 1)
            .ok_or("env -S argument missing")?
            .as_str();
        return Ok((raw, index + 2));
    }
    Ok((extract_env_inline(&args[index], 'S')?, index + 1))
}

fn extract_env_chdir_dir(args: &[String], index: usize, opt: WrapperOption) -> Result<&str> {
    if opt == WrapperOption::EnvChdir2 {
        return Ok(args
            .get(index + 1)
            .ok_or("env -C directory missing")?
            .as_str());
    }
    extract_env_inline(&args[index], 'C')
}

fn parse_cargo_alias_env(assign: &str, literal_val: Option<&str>) -> Option<(String, Vec<String>)> {
    let (key, _) = assign.split_once('=')?;
    let suffix = key.strip_prefix("CARGO_ALIAS_")?;
    let val = literal_val.filter(|v| !v.is_empty() && !v.contains('\0'))?;
    let tokens = shlex::split(val).filter(|t| !t.is_empty())?;
    Some((suffix.to_ascii_lowercase().replace('_', "-"), tokens))
}

fn is_command_query(tool: ManagedTool, args: &[String]) -> Result<bool> {
    if tool != ManagedTool::Command {
        return Ok(false);
    }
    let Some(first) = args.first() else {
        return Ok(false);
    };
    Ok(
        authority::classify_wrapper_option(ManagedTool::Command, first.as_bytes())?
            == WrapperOption::CommandQuery,
    )
}

struct EvalBuild {
    facts: CommandEvalFacts,
    matched_entry: Option<String>,
}

fn env_advance(opt: WrapperOption) -> usize {
    match opt {
        WrapperOption::Flag2 | WrapperOption::EnvChdir2 => 2,
        _ => 1,
    }
}

fn extract_env_inline(arg: &str, short_ch: char) -> Result<&str> {
    if let Some((_, val)) = arg.split_once('=') {
        return Ok(val);
    }
    let rest = arg.strip_prefix('-').ok_or("invalid env inline option")?;
    let pos = rest.find(short_ch).ok_or("invalid env inline option")?;
    Ok(&rest[pos + 1..])
}

pub(crate) enum ShellSource<'a> {
    Command(&'a str),
    Stdin,
    Unresolved,
}

pub(crate) fn shell_source(args: &[String]) -> Result<ShellSource<'_>> {
    let Some((index, command, stdin)) = shell_options(args)? else {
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

fn shell_options(args: &[String]) -> Result<Option<(usize, bool, bool)>> {
    let (mut command, mut stdin) = (false, false);
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let opt = authority::classify_wrapper_option(ManagedTool::Shell, arg.as_bytes())?;
        if let Some(done) = shell_opt_step(opt, index, &mut command, &mut stdin) {
            return Ok(done);
        }
        index += shell_opt_advance(opt);
    }
    Ok(Some((args.len(), command, stdin)))
}

fn shell_opt_step(
    opt: WrapperOption,
    index: usize,
    command: &mut bool,
    stdin: &mut bool,
) -> Option<Option<(usize, bool, bool)>> {
    match opt {
        WrapperOption::EndOfOptions => Some(Some((index + 1, *command, *stdin))),
        WrapperOption::Positional => Some(Some((index, *command, *stdin))),
        WrapperOption::UnknownFlag => Some(None),
        WrapperOption::ShellCommandFlag => {
            *command = true;
            None
        }
        WrapperOption::ShellStdinFlag => {
            *stdin = true;
            None
        }
        WrapperOption::ShellCommandAndStdinFlag => {
            *command = true;
            *stdin = true;
            None
        }
        _ => None,
    }
}

fn shell_opt_advance(opt: WrapperOption) -> usize {
    match opt {
        WrapperOption::Flag2 | WrapperOption::ShellOptWithOperand => 2,
        _ => 1,
    }
}

pub(crate) fn is_wrapper_tool(tool: ManagedTool) -> bool {
    matches!(
        tool,
        ManagedTool::Env
            | ManagedTool::Command
            | ManagedTool::Exec
            | ManagedTool::Nohup
            | ManagedTool::Timeout
            | ManagedTool::Nice
            | ManagedTool::Stdbuf
            | ManagedTool::Setsid
    )
}

pub(crate) fn wrapper_args(tool: ManagedTool, args: &[String]) -> Result<Option<&[String]>> {
    let mut index = 0;
    let mut skip_positional = usize::from(tool == ManagedTool::Timeout);
    while let Some(arg) = args.get(index) {
        let opt = authority::classify_wrapper_option(tool, arg.as_bytes())?;
        if opt == WrapperOption::EndOfOptions {
            return Ok(args.get(index + 1 + skip_positional..));
        }
        if opt == WrapperOption::Positional {
            if skip_positional > 0 {
                skip_positional -= 1;
                index += 1;
                continue;
            }
            return Ok(Some(&args[index..]));
        }
        let Some(width) = wrapper_opt_width(opt) else {
            return Ok(None);
        };
        index += width;
        if index > args.len() {
            return Ok(None);
        }
    }
    Ok(Some(&args[index..]))
}

fn wrapper_opt_width(opt: WrapperOption) -> Option<usize> {
    match opt {
        WrapperOption::Flag1 | WrapperOption::EnvAssign | WrapperOption::EnvChdir1 => Some(1),
        WrapperOption::Flag2 | WrapperOption::EnvChdir2 => Some(2),
        _ => None,
    }
}

pub(crate) fn cargo_global(argv: &mut Vec<String>) -> Result<()> {
    while let Some(arg) = argv.get(1) {
        let width = cargo_strip_width(authority::classify_cargo_arg(arg.as_bytes())?);
        if width == 0 || argv.len() <= width {
            break;
        }
        argv.drain(1..=width);
    }
    if let Some(sub) = argv.get_mut(1) {
        cargo_alias(sub)?;
    }
    Ok(())
}

fn cargo_strip_width(cls: CargoArgClass) -> usize {
    match cls {
        CargoArgClass::DisqualifyingFlag1 | CargoArgClass::SafeGlobalFlag1 => 1,
        CargoArgClass::DisqualifyingFlag2 | CargoArgClass::SafeGlobalFlag2 => 2,
        _ => 0,
    }
}

fn cargo_alias(sub: &mut String) -> Result<()> {
    let canonical = match authority::classify_cargo_arg(sub.as_bytes())? {
        CargoArgClass::AliasTest => "test",
        CargoArgClass::AliasBuild => "build",
        CargoArgClass::AliasCheck => "check",
        CargoArgClass::AliasRun => "run",
        _ => return Ok(()),
    };
    *sub = canonical.into();
    Ok(())
}

fn inspect_cargo_disqualifiers(
    argv: &[String],
    aliases: &mut BTreeMap<String, Vec<String>>,
) -> Result<bool> {
    let mut disq = false;
    let mut index = 1;
    while let Some(arg) = argv.get(index) {
        if arg == "--" {
            break;
        }
        let (is_disq, step) = inspect_cargo_token(argv, index, aliases)?;
        disq |= is_disq;
        index += step;
    }
    Ok(disq)
}

fn inspect_cargo_token(
    argv: &[String],
    index: usize,
    aliases: &mut BTreeMap<String, Vec<String>>,
) -> Result<(bool, usize)> {
    let arg = &argv[index];
    match authority::classify_cargo_arg(arg.as_bytes())? {
        CargoArgClass::DisqualifyingFlag1 => {
            if let Some(val) = arg.strip_prefix("--config=") {
                parse_cargo_config_alias(val, aliases);
            }
            Ok((true, 1))
        }
        CargoArgClass::DisqualifyingFlag2 => {
            if arg == "--config"
                && let Some(val) = argv.get(index + 1)
            {
                parse_cargo_config_alias(val, aliases);
            }
            Ok((true, 2))
        }
        _ => Ok((false, 1)),
    }
}

fn parse_cargo_config_alias(spec: &str, aliases: &mut BTreeMap<String, Vec<String>>) {
    let Some((lhs, rhs)) = spec.split_once('=') else {
        return;
    };
    let Some(name) = lhs.trim().strip_prefix("alias.") else {
        return;
    };
    let name = name.trim().trim_matches(['"', '\'']);
    if name.is_empty() {
        return;
    }
    if let Some(tokens) = parse_alias_value(rhs.trim()) {
        aliases.insert(name.to_owned(), tokens);
    }
}

fn parse_alias_value(rhs: &str) -> Option<Vec<String>> {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(rhs) {
        if let Some(s) = val.as_str() {
            return shlex::split(s);
        }
        if let Some(arr) = val.as_array() {
            let items: Option<Vec<String>> =
                arr.iter().map(|v| v.as_str().map(str::to_owned)).collect();
            return items;
        }
    }
    let unquoted = rhs.trim_matches(['"', '\'']);
    shlex::split(unquoted)
}

fn expand_cargo_user_alias(argv: &mut Vec<String>, aliases: &BTreeMap<String, Vec<String>>) {
    let Some(sub) = argv.get(1) else {
        return;
    };
    let Some(expansion) = aliases.get(sub.as_str()) else {
        return;
    };
    if expansion.is_empty() {
        return;
    }
    argv.splice(1..2, expansion.iter().cloned());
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
