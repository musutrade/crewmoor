//! Pure zero-I/O Rust mirror of `rattle-authority//policy_kernel` (`CMRA` v2).
//!
//! Kept 1:1 isomorphic to `rattle-authority/policy_kernel/src/lib.rt` for
//! differential parity verification and shadow-mode checking.

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AnsiDecodeError {
    InvalidSyntax = 0,
    NulForbidden = 1,
    NonUtf8 = 2,
    UnsupportedEscape = 3,
}

impl AnsiDecodeError {
    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::InvalidSyntax),
            1 => Some(Self::NulForbidden),
            2 => Some(Self::NonUtf8),
            3 => Some(Self::UnsupportedEscape),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PathNormError {
    NotAbsolute = 0,
    ContainsNul = 1,
}

impl PathNormError {
    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::NotAbsolute),
            1 => Some(Self::ContainsNul),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PathSeg {
    Empty,
    Dot,
    DotDot,
    Name(u32),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ManagedTool {
    Unknown = 0,
    Env = 1,
    Command = 2,
    Exec = 3,
    Nohup = 4,
    Timeout = 5,
    Nice = 6,
    Stdbuf = 7,
    Setsid = 8,
    Shell = 9,
    Python = 10,
    Npm = 11,
    Cargo = 12,
    Cd = 13,
    Pushd = 14,
    Popd = 15,
    Eval = 16,
    Builtin = 17,
    Trap = 18,
    Source = 19,
}

impl ManagedTool {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [ManagedTool; 20] = [
            ManagedTool::Unknown,
            ManagedTool::Env,
            ManagedTool::Command,
            ManagedTool::Exec,
            ManagedTool::Nohup,
            ManagedTool::Timeout,
            ManagedTool::Nice,
            ManagedTool::Stdbuf,
            ManagedTool::Setsid,
            ManagedTool::Shell,
            ManagedTool::Python,
            ManagedTool::Npm,
            ManagedTool::Cargo,
            ManagedTool::Cd,
            ManagedTool::Pushd,
            ManagedTool::Popd,
            ManagedTool::Eval,
            ManagedTool::Builtin,
            ManagedTool::Trap,
            ManagedTool::Source,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WrapperOption {
    EndOfOptions = 0,
    Positional = 1,
    Flag1 = 2,
    Flag2 = 3,
    EnvAssign = 4,
    EnvSplit1 = 5,
    EnvSplit2 = 6,
    EnvChdir1 = 7,
    EnvChdir2 = 8,
    CommandQuery = 9,
    ShellCommandFlag = 10,
    ShellStdinFlag = 11,
    ShellCommandAndStdinFlag = 12,
    ShellOptWithOperand = 13,
    PythonCommandInline = 14,
    PythonCommandNext = 15,
    PythonModuleInline = 16,
    PythonModuleNext = 17,
    NpmPrefixInline = 18,
    NpmPrefixNext = 19,
    UnknownFlag = 20,
}

impl WrapperOption {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [WrapperOption; 21] = [
            WrapperOption::EndOfOptions,
            WrapperOption::Positional,
            WrapperOption::Flag1,
            WrapperOption::Flag2,
            WrapperOption::EnvAssign,
            WrapperOption::EnvSplit1,
            WrapperOption::EnvSplit2,
            WrapperOption::EnvChdir1,
            WrapperOption::EnvChdir2,
            WrapperOption::CommandQuery,
            WrapperOption::ShellCommandFlag,
            WrapperOption::ShellStdinFlag,
            WrapperOption::ShellCommandAndStdinFlag,
            WrapperOption::ShellOptWithOperand,
            WrapperOption::PythonCommandInline,
            WrapperOption::PythonCommandNext,
            WrapperOption::PythonModuleInline,
            WrapperOption::PythonModuleNext,
            WrapperOption::NpmPrefixInline,
            WrapperOption::NpmPrefixNext,
            WrapperOption::UnknownFlag,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CargoArgClass {
    DisqualifyingFlag1 = 0,
    DisqualifyingFlag2 = 1,
    SafeGlobalFlag1 = 2,
    SafeGlobalFlag2 = 3,
    AliasTest = 4,
    AliasBuild = 5,
    AliasCheck = 6,
    AliasRun = 7,
    Positional = 8,
}

impl CargoArgClass {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [CargoArgClass; 9] = [
            CargoArgClass::DisqualifyingFlag1,
            CargoArgClass::DisqualifyingFlag2,
            CargoArgClass::SafeGlobalFlag1,
            CargoArgClass::SafeGlobalFlag2,
            CargoArgClass::AliasTest,
            CargoArgClass::AliasBuild,
            CargoArgClass::AliasCheck,
            CargoArgClass::AliasRun,
            CargoArgClass::Positional,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvAssignClass {
    NotAssign = 0,
    NormalAssign = 1,
    CargoAlias = 2,
    ShellHookEnv = 3,
}

impl EnvAssignClass {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [EnvAssignClass; 4] = [
            EnvAssignClass::NotAssign,
            EnvAssignClass::NormalAssign,
            EnvAssignClass::CargoAlias,
            EnvAssignClass::ShellHookEnv,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NpmSubcommand {
    Other = 0,
    Test = 1,
    Run = 2,
}

impl NpmSubcommand {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [NpmSubcommand; 3] = [
            NpmSubcommand::Other,
            NpmSubcommand::Test,
            NpmSubcommand::Run,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CommandEvalFacts {
    pub raw_matches_allow: bool,
    pub raw_matches_skip_source: bool,
    pub normalized_matches_entry: bool,
    pub has_cargo_disqualifying_flag: bool,
    pub has_cargo_alias_env: bool,
    pub is_managed_tool: bool,
    pub has_unknown_flag: bool,
    pub has_dynamic_expansion: bool,
    pub has_multiple_stdin_redirects: bool,
    pub has_non_stdin_fd_decoy: bool,
    pub has_shell_control_bypass: bool,
    pub strict_unresolved: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CommandVerdict {
    Allow = 0,
    AllowSkipSource = 1,
    DenyEntry = 2,
    DenyUnresolved = 3,
    Unresolved = 4,
    NoMatch = 5,
}

impl CommandVerdict {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [CommandVerdict; 6] = [
            CommandVerdict::Allow,
            CommandVerdict::AllowSkipSource,
            CommandVerdict::DenyEntry,
            CommandVerdict::DenyUnresolved,
            CommandVerdict::Unresolved,
            CommandVerdict::NoMatch,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SessionHost {
    Codex = 0,
    OpenCode = 1,
}

impl SessionHost {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [SessionHost; 2] = [SessionHost::Codex, SessionHost::OpenCode];
        ALL.get(usize::from(tag)).copied()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SessionAdmissionFacts {
    pub host: SessionHost,
    pub store_has_codex_bindings: bool,
    pub binding_found: bool,
    pub binding_ended: bool,
    pub directory_matches: bool,
    pub workspace_matches: bool,
    pub cross_tree_or_inherited: bool,
    pub has_agent_id: bool,
    pub has_rules: bool,
    pub has_policy: bool,
    pub has_unsupported_workspace: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SessionAdmission {
    AllowUnrestricted = 0,
    EvaluatePolicy = 1,
    SkipUnselected = 2,
    DenyEnded = 3,
    DenyLocationMismatch = 4,
    DenyCrossTree = 5,
    DenySubagent = 6,
    DenyUnbound = 7,
    DenyCorruptBinding = 8,
}

impl SessionAdmission {
    pub fn from_tag(tag: u8) -> Option<Self> {
        const ALL: [SessionAdmission; 9] = [
            SessionAdmission::AllowUnrestricted,
            SessionAdmission::EvaluatePolicy,
            SessionAdmission::SkipUnselected,
            SessionAdmission::DenyEnded,
            SessionAdmission::DenyLocationMismatch,
            SessionAdmission::DenyCrossTree,
            SessionAdmission::DenySubagent,
            SessionAdmission::DenyUnbound,
            SessionAdmission::DenyCorruptBinding,
        ];
        ALL.get(usize::from(tag)).copied()
    }
}

fn push_non_nul(out: &mut Vec<u8>, byte: u8) -> Result<(), AnsiDecodeError> {
    if byte == 0 {
        return Err(AnsiDecodeError::NulForbidden);
    }
    out.push(byte);
    Ok(())
}

fn push_utf8_scalar(out: &mut Vec<u8>, cp: u32) -> Result<(), AnsiDecodeError> {
    if cp == 0 {
        return Err(AnsiDecodeError::NulForbidden);
    }
    let ch = char::from_u32(cp).ok_or(AnsiDecodeError::NonUtf8)?;
    let mut buf = [0u8; 4];
    let slice = ch.encode_utf8(&mut buf).as_bytes();
    out.extend_from_slice(slice);
    Ok(())
}

fn hex_val(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some(u32::from(b - b'0')),
        b'a'..=b'f' => Some(u32::from(b - b'a' + 10)),
        b'A'..=b'F' => Some(u32::from(b - b'A' + 10)),
        _ => None,
    }
}

fn oct_val(b: u8) -> Option<u32> {
    if b.is_ascii() && (b'0'..=b'7').contains(&b) {
        return Some(u32::from(b - b'0'));
    }
    None
}

fn simple_escape(ch: u8) -> Option<u8> {
    const TABLE: [(u8, u8); 13] = [
        (b'a', 7),
        (b'b', 8),
        (b'e', 27),
        (b'E', 27),
        (b'f', 12),
        (b'n', 10),
        (b'r', 13),
        (b't', 9),
        (b'v', 11),
        (b'\\', b'\\'),
        (b'\'', b'\''),
        (b'"', b'"'),
        (b'?', b'?'),
    ];
    TABLE.iter().find(|&&(k, _)| k == ch).map(|&(_, v)| v)
}

fn decode_hex_digits(
    src: &[u8],
    start: usize,
    end: usize,
    max_digits: usize,
) -> Option<(u32, usize)> {
    let mut pos = start;
    let mut count = 0usize;
    let mut val = 0u32;
    while pos < end && count < max_digits {
        let Some(d) = hex_val(src[pos]) else {
            break;
        };
        val = (val << 4) | d;
        pos += 1;
        count += 1;
    }
    (count > 0).then_some((val, pos))
}

fn decode_oct_digits(src: &[u8], start: usize, end: usize, first: u32) -> (u32, usize) {
    let mut pos = start;
    let mut count = 1usize;
    let mut val = first;
    while pos < end && count < 3 {
        let Some(d) = oct_val(src[pos]) else {
            break;
        };
        val = (val << 3) | d;
        pos += 1;
        count += 1;
    }
    (val, pos)
}

fn decode_ctrl_escape(
    input: &[u8],
    after: usize,
    end: usize,
    out: &mut Vec<u8>,
) -> Result<usize, AnsiDecodeError> {
    if after >= end {
        return Err(AnsiDecodeError::InvalidSyntax);
    }
    let ch = input[after];
    if ch > 0x7F {
        return Err(AnsiDecodeError::UnsupportedEscape);
    }
    let ctrl = if ch == b'?' { 127 } else { ch & 31 };
    push_non_nul(out, ctrl)?;
    Ok(after + 1)
}

fn decode_hex_escape(
    esc: u8,
    input: &[u8],
    after: usize,
    end: usize,
    out: &mut Vec<u8>,
) -> Result<usize, AnsiDecodeError> {
    let (width, unicode) = hex_escape_kind(esc)?;
    let (val, next) =
        decode_hex_digits(input, after, end, width).ok_or(AnsiDecodeError::InvalidSyntax)?;
    push_hex_value(out, val, unicode)?;
    Ok(next)
}

fn hex_escape_kind(esc: u8) -> Result<(usize, bool), AnsiDecodeError> {
    match esc {
        b'x' => Ok((2, false)),
        b'u' => Ok((4, true)),
        b'U' => Ok((8, true)),
        _ => Err(AnsiDecodeError::UnsupportedEscape),
    }
}

fn push_hex_value(out: &mut Vec<u8>, val: u32, unicode: bool) -> Result<(), AnsiDecodeError> {
    if unicode {
        push_utf8_scalar(out, val)
    } else {
        push_non_nul(out, (val & 0xFF) as u8)
    }
}

fn decode_escape_step(
    input: &[u8],
    i: usize,
    end: usize,
    out: &mut Vec<u8>,
) -> Result<usize, AnsiDecodeError> {
    let esc = input[i];
    let after = i + 1;
    if let Some(simple) = simple_escape(esc) {
        push_non_nul(out, simple)?;
        return Ok(after);
    }
    decode_complex_escape(esc, input, after, end, out)
}

fn decode_complex_escape(
    esc: u8,
    input: &[u8],
    after: usize,
    end: usize,
    out: &mut Vec<u8>,
) -> Result<usize, AnsiDecodeError> {
    if esc == b'c' {
        return decode_ctrl_escape(input, after, end, out);
    }
    if let Some(first_oct) = oct_val(esc) {
        let (val, next) = decode_oct_digits(input, after, end, first_oct);
        push_non_nul(out, (val & 0xFF) as u8)?;
        return Ok(next);
    }
    decode_hex_escape(esc, input, after, end, out)
}

pub fn decode_ansi_c(input: &[u8]) -> Result<Vec<u8>, AnsiDecodeError> {
    if !has_ansi_delims(input) {
        return Err(AnsiDecodeError::InvalidSyntax);
    }
    let end = input.len() - 1;
    let mut i = 2usize;
    let mut out = Vec::new();
    while i < end {
        i = decode_ansi_step(input, i, end, &mut out)?;
    }
    std::str::from_utf8(&out).map_err(|_| AnsiDecodeError::NonUtf8)?;
    Ok(out)
}

fn has_ansi_delims(input: &[u8]) -> bool {
    input.len() >= 3 && input[0] == b'$' && input[1] == b'\'' && input[input.len() - 1] == b'\''
}

fn decode_ansi_step(
    input: &[u8],
    i: usize,
    end: usize,
    out: &mut Vec<u8>,
) -> Result<usize, AnsiDecodeError> {
    if input[i] == b'\\' {
        if i + 1 >= end {
            return Err(AnsiDecodeError::InvalidSyntax);
        }
        return decode_escape_step(input, i + 1, end, out);
    }
    push_non_nul(out, input[i])?;
    Ok(i + 1)
}

pub fn normalize_path_segments(segs: &[PathSeg]) -> Vec<u32> {
    let mut stack = Vec::new();
    for &seg in segs {
        match seg {
            PathSeg::Empty | PathSeg::Dot => {}
            PathSeg::DotDot => {
                let _ = stack.pop();
            }
            PathSeg::Name(id) => stack.push(id),
        }
    }
    stack
}

pub fn normalize_lexical_path(input: &[u8]) -> Result<Vec<u8>, PathNormError> {
    if input.first() != Some(&b'/') {
        return Err(PathNormError::NotAbsolute);
    }
    if input.contains(&0) {
        return Err(PathNormError::ContainsNul);
    }
    let ranges = collect_lexical_ranges(input);
    Ok(render_lexical_ranges(input, &ranges))
}

fn collect_lexical_ranges(input: &[u8]) -> Vec<(usize, usize)> {
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < input.len() {
        if input[i] == b'/' {
            i += 1;
            continue;
        }
        let start = i;
        while i < input.len() && input[i] != b'/' {
            i += 1;
        }
        apply_lexical_segment(&mut stack, input, start, i);
    }
    stack
}

fn apply_lexical_segment(stack: &mut Vec<(usize, usize)>, input: &[u8], start: usize, end: usize) {
    let seg = &input[start..end];
    if seg == b"." {
        return;
    }
    if seg == b".." {
        let _ = stack.pop();
        return;
    }
    stack.push((start, end));
}

fn render_lexical_ranges(input: &[u8], ranges: &[(usize, usize)]) -> Vec<u8> {
    if ranges.is_empty() {
        return vec![b'/'];
    }
    let mut out = Vec::new();
    for &(s, e) in ranges {
        out.push(b'/');
        out.extend_from_slice(&input[s..e]);
    }
    out
}

pub fn classify_managed_tool(name: &[u8]) -> ManagedTool {
    const TABLE: [(&[u8], ManagedTool); 22] = [
        (b"env", ManagedTool::Env),
        (b"command", ManagedTool::Command),
        (b"exec", ManagedTool::Exec),
        (b"nohup", ManagedTool::Nohup),
        (b"timeout", ManagedTool::Timeout),
        (b"nice", ManagedTool::Nice),
        (b"stdbuf", ManagedTool::Stdbuf),
        (b"setsid", ManagedTool::Setsid),
        (b"sh", ManagedTool::Shell),
        (b"bash", ManagedTool::Shell),
        (b"dash", ManagedTool::Shell),
        (b"zsh", ManagedTool::Shell),
        (b"npm", ManagedTool::Npm),
        (b"cargo", ManagedTool::Cargo),
        (b"cd", ManagedTool::Cd),
        (b"pushd", ManagedTool::Pushd),
        (b"popd", ManagedTool::Popd),
        (b"eval", ManagedTool::Eval),
        (b"builtin", ManagedTool::Builtin),
        (b"trap", ManagedTool::Trap),
        (b"source", ManagedTool::Source),
        (b".", ManagedTool::Source),
    ];
    if let Some(&(_, tool)) = TABLE.iter().find(|&&(k, _)| k == name) {
        return tool;
    }
    if is_python_program(name) {
        return ManagedTool::Python;
    }
    ManagedTool::Unknown
}

fn is_python_program(name: &[u8]) -> bool {
    name == b"python"
        || name == b"python3"
        || name
            .strip_prefix(b"python3.")
            .is_some_and(|rest| !rest.is_empty() && rest.iter().all(u8::is_ascii_digit))
}

fn classify_env_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    if let Some(opt) = env_long_option(arg) {
        return opt;
    }
    if arg.len() >= 2 && arg[0] == b'-' && arg[1] != b'-' {
        return classify_env_short_cluster(arg);
    }
    classify_env_tail(arg)
}

fn env_long_option(arg: &[u8]) -> Option<WrapperOption> {
    const EXACT: [(&[u8], WrapperOption); 13] = [
        (b"-", WrapperOption::Flag1),
        (b"-i", WrapperOption::Flag1),
        (b"--ignore-environment", WrapperOption::Flag1),
        (b"-0", WrapperOption::Flag1),
        (b"--null", WrapperOption::Flag1),
        (b"-v", WrapperOption::Flag1),
        (b"--debug", WrapperOption::Flag1),
        (b"-u", WrapperOption::Flag2),
        (b"--unset", WrapperOption::Flag2),
        (b"-C", WrapperOption::EnvChdir2),
        (b"--chdir", WrapperOption::EnvChdir2),
        (b"-S", WrapperOption::EnvSplit2),
        (b"--split-string", WrapperOption::EnvSplit2),
    ];
    if let Some(&(_, opt)) = EXACT.iter().find(|&&(k, _)| k == arg) {
        return Some(opt);
    }
    const PREFIXES: [(&[u8], WrapperOption); 3] = [
        (b"--unset=", WrapperOption::Flag1),
        (b"--chdir=", WrapperOption::EnvChdir1),
        (b"--split-string=", WrapperOption::EnvSplit1),
    ];
    PREFIXES
        .iter()
        .find(|&&(p, _)| arg.starts_with(p))
        .map(|&(_, opt)| opt)
}

fn classify_env_tail(arg: &[u8]) -> WrapperOption {
    if arg.first() == Some(&b'-') {
        return WrapperOption::UnknownFlag;
    }
    if arg.contains(&b'=') {
        WrapperOption::EnvAssign
    } else {
        WrapperOption::Positional
    }
}

fn classify_env_short_cluster(arg: &[u8]) -> WrapperOption {
    for (idx, &ch) in arg.iter().enumerate().skip(1) {
        if matches!(ch, b'i' | b'0' | b'v') {
            continue;
        }
        return env_operand_flag(ch, idx + 1 < arg.len());
    }
    WrapperOption::Flag1
}

fn env_operand_flag(ch: u8, has_inline: bool) -> WrapperOption {
    match (ch, has_inline) {
        (b'u', true) => WrapperOption::Flag1,
        (b'u', false) => WrapperOption::Flag2,
        (b'C', true) => WrapperOption::EnvChdir1,
        (b'C', false) => WrapperOption::EnvChdir2,
        (b'S', true) => WrapperOption::EnvSplit1,
        (b'S', false) => WrapperOption::EnvSplit2,
        _ => WrapperOption::UnknownFlag,
    }
}

fn classify_shell_option(arg: &[u8]) -> WrapperOption {
    if let Some(opt) = shell_exact_option(arg) {
        return opt;
    }
    if is_short_shell_cluster(arg) {
        return classify_shell_short_cluster(arg);
    }
    if matches!(arg.first(), Some(b'-' | b'+')) {
        return WrapperOption::UnknownFlag;
    }
    WrapperOption::Positional
}

fn shell_exact_option(arg: &[u8]) -> Option<WrapperOption> {
    const EXACT: [(&[u8], WrapperOption); 18] = [
        (b"--", WrapperOption::EndOfOptions),
        (b"-", WrapperOption::EndOfOptions),
        (b"-o", WrapperOption::ShellOptWithOperand),
        (b"+o", WrapperOption::ShellOptWithOperand),
        (b"-O", WrapperOption::ShellOptWithOperand),
        (b"+O", WrapperOption::ShellOptWithOperand),
        (b"--rcfile", WrapperOption::Flag2),
        (b"--init-file", WrapperOption::Flag2),
        (b"--norc", WrapperOption::Flag1),
        (b"--noprofile", WrapperOption::Flag1),
        (b"--login", WrapperOption::Flag1),
        (b"--posix", WrapperOption::Flag1),
        (b"--restricted", WrapperOption::Flag1),
        (b"--interactive", WrapperOption::Flag1),
        (b"--verbose", WrapperOption::Flag1),
        (b"--noediting", WrapperOption::Flag1),
        (b"--debugger", WrapperOption::Flag1),
        (b"--no-rcs", WrapperOption::Flag1),
    ];
    EXACT.iter().find(|&&(k, _)| k == arg).map(|&(_, opt)| opt)
}

fn is_short_shell_cluster(arg: &[u8]) -> bool {
    arg.len() >= 2 && matches!(arg[0], b'-' | b'+') && arg[1] != b'-'
}

fn classify_shell_short_cluster(arg: &[u8]) -> WrapperOption {
    const FLAGS: &[u8] = b"cslexuvirfhmnpa bktBCHPTE";
    let is_plus = arg[0] == b'+';
    let (mut has_c, mut has_s) = (false, false);
    for &ch in &arg[1..] {
        if ch == b' ' || !FLAGS.contains(&ch) {
            return WrapperOption::UnknownFlag;
        }
        has_c |= !is_plus && ch == b'c';
        has_s |= !is_plus && ch == b's';
    }
    shell_cluster_result(has_c, has_s)
}

fn shell_cluster_result(has_c: bool, has_s: bool) -> WrapperOption {
    match (has_c, has_s) {
        (true, true) => WrapperOption::ShellCommandAndStdinFlag,
        (true, false) => WrapperOption::ShellCommandFlag,
        (false, true) => WrapperOption::ShellStdinFlag,
        (false, false) => WrapperOption::Flag1,
    }
}

fn classify_python_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    if arg == b"-" || arg.first() != Some(&b'-') {
        return WrapperOption::Positional;
    }
    if arg.get(1) == Some(&b'-') {
        return WrapperOption::UnknownFlag;
    }
    classify_python_short_cluster(arg)
}

fn classify_python_short_cluster(arg: &[u8]) -> WrapperOption {
    const BOOL_FLAGS: &[u8] = b"uBIEsSOqbvdPixR";
    for (idx, &ch) in arg.iter().enumerate().skip(1) {
        if BOOL_FLAGS.contains(&ch) {
            continue;
        }
        return python_operand_flag(ch, idx + 1 < arg.len());
    }
    WrapperOption::Flag1
}

fn python_operand_flag(ch: u8, has_inline: bool) -> WrapperOption {
    match (ch, has_inline) {
        (b'W' | b'X', true) => WrapperOption::Flag1,
        (b'W' | b'X', false) => WrapperOption::Flag2,
        (b'c', true) => WrapperOption::PythonCommandInline,
        (b'c', false) => WrapperOption::PythonCommandNext,
        (b'm', true) => WrapperOption::PythonModuleInline,
        (b'm', false) => WrapperOption::PythonModuleNext,
        _ => WrapperOption::UnknownFlag,
    }
}

fn classify_npm_option(arg: &[u8]) -> WrapperOption {
    if let Some(opt) = npm_exact_option(arg) {
        return opt;
    }
    if let Some(opt) = npm_prefix_option(arg) {
        return opt;
    }
    if arg.first() == Some(&b'-') {
        WrapperOption::UnknownFlag
    } else {
        WrapperOption::Positional
    }
}

fn npm_exact_option(arg: &[u8]) -> Option<WrapperOption> {
    const EXACT: [(&[u8], WrapperOption); 17] = [
        (b"--", WrapperOption::EndOfOptions),
        (b"--prefix", WrapperOption::NpmPrefixNext),
        (b"-C", WrapperOption::NpmPrefixNext),
        (b"--silent", WrapperOption::Flag1),
        (b"-s", WrapperOption::Flag1),
        (b"--quiet", WrapperOption::Flag1),
        (b"-q", WrapperOption::Flag1),
        (b"--verbose", WrapperOption::Flag1),
        (b"--no-audit", WrapperOption::Flag1),
        (b"--no-fund", WrapperOption::Flag1),
        (b"--if-present", WrapperOption::Flag1),
        (b"--workspaces", WrapperOption::Flag1),
        (b"-ws", WrapperOption::Flag1),
        (b"--workspace", WrapperOption::Flag2),
        (b"-w", WrapperOption::Flag2),
        (b"--loglevel", WrapperOption::Flag2),
        (b"--registry", WrapperOption::Flag2),
    ];
    EXACT.iter().find(|&&(k, _)| k == arg).map(|&(_, opt)| opt)
}

fn npm_prefix_option(arg: &[u8]) -> Option<WrapperOption> {
    const PREFIXES: [(&[u8], WrapperOption); 5] = [
        (b"--prefix=", WrapperOption::NpmPrefixInline),
        (b"-C=", WrapperOption::NpmPrefixInline),
        (b"--loglevel=", WrapperOption::Flag1),
        (b"--workspace=", WrapperOption::Flag1),
        (b"--registry=", WrapperOption::Flag1),
    ];
    PREFIXES
        .iter()
        .find(|&&(p, _)| arg.starts_with(p))
        .map(|&(_, opt)| opt)
}

fn classify_timeout_option(arg: &[u8]) -> WrapperOption {
    if let Some(opt) = timeout_long_option(arg) {
        return opt;
    }
    if arg.len() >= 2 && arg[0] == b'-' && arg[1] != b'-' {
        return classify_timeout_short_cluster(arg);
    }
    flag_or_positional(arg)
}

fn timeout_long_option(arg: &[u8]) -> Option<WrapperOption> {
    const EXACT: [(&[u8], WrapperOption); 6] = [
        (b"--", WrapperOption::EndOfOptions),
        (b"--preserve-status", WrapperOption::Flag1),
        (b"--foreground", WrapperOption::Flag1),
        (b"--verbose", WrapperOption::Flag1),
        (b"--kill-after", WrapperOption::Flag2),
        (b"--signal", WrapperOption::Flag2),
    ];
    if let Some(&(_, opt)) = EXACT.iter().find(|&&(k, _)| k == arg) {
        return Some(opt);
    }
    if arg.starts_with(b"--kill-after=") || arg.starts_with(b"--signal=") {
        return Some(WrapperOption::Flag1);
    }
    None
}

fn classify_timeout_short_cluster(arg: &[u8]) -> WrapperOption {
    for (idx, &ch) in arg.iter().enumerate().skip(1) {
        if ch == b'v' {
            continue;
        }
        return match (ch, idx + 1 < arg.len()) {
            (b'k' | b's', true) => WrapperOption::Flag1,
            (b'k' | b's', false) => WrapperOption::Flag2,
            _ => WrapperOption::UnknownFlag,
        };
    }
    WrapperOption::Flag1
}

fn classify_nice_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    if arg == b"-n" || arg == b"--adjustment" {
        return WrapperOption::Flag2;
    }
    if is_nice_inline_flag(arg) {
        return WrapperOption::Flag1;
    }
    flag_or_positional(arg)
}

fn is_nice_inline_flag(arg: &[u8]) -> bool {
    arg.starts_with(b"--adjustment=")
        || (arg.len() >= 3 && arg[0] == b'-' && arg[1] == b'n')
        || (arg.len() >= 2 && arg[0] == b'-' && arg[1..].iter().all(u8::is_ascii_digit))
}

fn classify_exec_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    if arg.len() >= 2 && arg[0] == b'-' && arg[1] != b'-' {
        return classify_exec_short_cluster(arg);
    }
    flag_or_positional(arg)
}

fn classify_exec_short_cluster(arg: &[u8]) -> WrapperOption {
    for (idx, &ch) in arg.iter().enumerate().skip(1) {
        if matches!(ch, b'c' | b'l') {
            continue;
        }
        return match (ch, idx + 1 < arg.len()) {
            (b'a', true) => WrapperOption::Flag1,
            (b'a', false) => WrapperOption::Flag2,
            _ => WrapperOption::UnknownFlag,
        };
    }
    WrapperOption::Flag1
}

fn classify_setsid_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    if matches!(arg, b"--ctty" | b"--fork" | b"--wait") {
        return WrapperOption::Flag1;
    }
    if arg.len() >= 2 && arg[0] == b'-' && arg[1] != b'-' {
        return if arg[1..].iter().all(|b| matches!(b, b'c' | b'f' | b'w')) {
            WrapperOption::Flag1
        } else {
            WrapperOption::UnknownFlag
        };
    }
    flag_or_positional(arg)
}

fn classify_stdbuf_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    const TWO: [&[u8]; 6] = [b"-i", b"-o", b"-e", b"--input", b"--output", b"--error"];
    if TWO.contains(&arg) {
        return WrapperOption::Flag2;
    }
    if is_stdbuf_inline(arg) {
        return WrapperOption::Flag1;
    }
    flag_or_positional(arg)
}

fn is_stdbuf_inline(arg: &[u8]) -> bool {
    const PREFIXES: [&[u8]; 3] = [b"--input=", b"--output=", b"--error="];
    PREFIXES.iter().any(|p| arg.starts_with(p))
        || (arg.len() >= 3 && arg[0] == b'-' && matches!(arg[1], b'i' | b'o' | b'e'))
}

fn classify_command_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    if arg.len() >= 2 && arg[0] == b'-' && arg[1] != b'-' {
        return classify_command_short_cluster(arg);
    }
    flag_or_positional(arg)
}

fn classify_command_short_cluster(arg: &[u8]) -> WrapperOption {
    let mut is_query = false;
    for &ch in &arg[1..] {
        match ch {
            b'p' => {}
            b'v' | b'V' => is_query = true,
            _ => return WrapperOption::UnknownFlag,
        }
    }
    if is_query {
        WrapperOption::CommandQuery
    } else {
        WrapperOption::Flag1
    }
}

fn flag_or_positional(arg: &[u8]) -> WrapperOption {
    if arg.first() == Some(&b'-') {
        WrapperOption::UnknownFlag
    } else {
        WrapperOption::Positional
    }
}

fn classify_nohup_option(arg: &[u8]) -> WrapperOption {
    if arg == b"--" {
        return WrapperOption::EndOfOptions;
    }
    flag_or_positional(arg)
}

pub fn classify_wrapper_option(tool: ManagedTool, arg: &[u8]) -> WrapperOption {
    if let Some(opt) = classify_exec_wrapper_option(tool, arg) {
        return opt;
    }
    classify_interp_wrapper_option(tool, arg)
}

fn classify_exec_wrapper_option(tool: ManagedTool, arg: &[u8]) -> Option<WrapperOption> {
    match tool {
        ManagedTool::Env => Some(classify_env_option(arg)),
        ManagedTool::Command => Some(classify_command_option(arg)),
        ManagedTool::Exec => Some(classify_exec_option(arg)),
        ManagedTool::Nohup => Some(classify_nohup_option(arg)),
        ManagedTool::Timeout => Some(classify_timeout_option(arg)),
        ManagedTool::Nice => Some(classify_nice_option(arg)),
        _ => None,
    }
}

fn classify_interp_wrapper_option(tool: ManagedTool, arg: &[u8]) -> WrapperOption {
    match tool {
        ManagedTool::Stdbuf => classify_stdbuf_option(arg),
        ManagedTool::Setsid => classify_setsid_option(arg),
        ManagedTool::Shell => classify_shell_option(arg),
        ManagedTool::Python => classify_python_option(arg),
        ManagedTool::Npm => classify_npm_option(arg),
        _ => WrapperOption::Positional,
    }
}

pub fn classify_cargo_arg(arg: &[u8]) -> CargoArgClass {
    if let Some(cls) = cargo_disqualifying_class(arg) {
        return cls;
    }
    if let Some(cls) = cargo_safe_global_class(arg) {
        return cls;
    }
    cargo_alias_class(arg)
}

fn cargo_disqualifying_class(arg: &[u8]) -> Option<CargoArgClass> {
    const TWO: [&[u8]; 4] = [b"--config", b"--manifest-path", b"-C", b"-Z"];
    if TWO.contains(&arg) {
        return Some(CargoArgClass::DisqualifyingFlag2);
    }
    let inline = arg.starts_with(b"--config=")
        || arg.starts_with(b"--manifest-path=")
        || (arg.len() >= 3 && arg[0] == b'-' && matches!(arg[1], b'C' | b'Z'));
    inline.then_some(CargoArgClass::DisqualifyingFlag1)
}

fn cargo_safe_global_class(arg: &[u8]) -> Option<CargoArgClass> {
    if matches!(arg, b"--color" | b"--target-dir") {
        return Some(CargoArgClass::SafeGlobalFlag2);
    }
    if is_cargo_safe_flag1(arg) {
        return Some(CargoArgClass::SafeGlobalFlag1);
    }
    None
}

fn is_cargo_safe_flag1(arg: &[u8]) -> bool {
    const EXACT: [&[u8]; 5] = [
        b"--locked",
        b"--offline",
        b"--frozen",
        b"--quiet",
        b"--verbose",
    ];
    EXACT.contains(&arg)
        || (arg.len() >= 2 && arg[0] == b'+')
        || arg.starts_with(b"--color=")
        || arg.starts_with(b"--target-dir=")
        || is_repeated_short_flag(arg, b'v')
        || is_repeated_short_flag(arg, b'q')
}

fn is_repeated_short_flag(arg: &[u8], ch: u8) -> bool {
    arg.len() >= 2 && arg[0] == b'-' && arg[1..].iter().all(|&b| b == ch)
}

fn cargo_alias_class(arg: &[u8]) -> CargoArgClass {
    match arg {
        b"t" => CargoArgClass::AliasTest,
        b"b" => CargoArgClass::AliasBuild,
        b"c" => CargoArgClass::AliasCheck,
        b"r" => CargoArgClass::AliasRun,
        _ => CargoArgClass::Positional,
    }
}

pub fn classify_env_assignment(arg: &[u8]) -> EnvAssignClass {
    if !arg.contains(&b'=') {
        return EnvAssignClass::NotAssign;
    }
    if arg.starts_with(b"CARGO_ALIAS_") {
        return EnvAssignClass::CargoAlias;
    }
    if arg.starts_with(b"BASH_ENV=") || arg.starts_with(b"ENV=") {
        return EnvAssignClass::ShellHookEnv;
    }
    EnvAssignClass::NormalAssign
}

pub fn classify_npm_subcommand(arg: &[u8]) -> NpmSubcommand {
    if matches!(arg, b"test" | b"t" | b"tst") {
        return NpmSubcommand::Test;
    }
    if matches!(arg, b"run" | b"run-script" | b"rum" | b"urn") {
        return NpmSubcommand::Run;
    }
    NpmSubcommand::Other
}

pub fn decide_command_verdict(facts: CommandEvalFacts) -> CommandVerdict {
    let allow_blocked = facts.has_cargo_disqualifying_flag || facts.has_cargo_alias_env;
    let unresolved = has_unresolved_trigger(facts);
    let effective_allow = facts.raw_matches_allow && !allow_blocked && !unresolved;
    if facts.normalized_matches_entry && !effective_allow {
        return CommandVerdict::DenyEntry;
    }
    if effective_allow {
        return allow_verdict(facts.raw_matches_skip_source);
    }
    if unresolved {
        return unresolved_verdict(facts.strict_unresolved);
    }
    CommandVerdict::NoMatch
}

fn has_unresolved_trigger(f: CommandEvalFacts) -> bool {
    f.has_unknown_flag
        || f.has_dynamic_expansion
        || f.has_multiple_stdin_redirects
        || f.has_non_stdin_fd_decoy
        || f.has_shell_control_bypass
}

fn allow_verdict(skip_source: bool) -> CommandVerdict {
    if skip_source {
        CommandVerdict::AllowSkipSource
    } else {
        CommandVerdict::Allow
    }
}

fn unresolved_verdict(strict: bool) -> CommandVerdict {
    if strict {
        CommandVerdict::DenyUnresolved
    } else {
        CommandVerdict::Unresolved
    }
}

pub fn decide_session_admission(facts: SessionAdmissionFacts) -> SessionAdmission {
    if let Some(denied) = check_session_preconditions(facts) {
        return denied;
    }
    check_bound_session_state(facts)
}

fn check_session_preconditions(facts: SessionAdmissionFacts) -> Option<SessionAdmission> {
    if facts.has_agent_id {
        return Some(SessionAdmission::DenySubagent);
    }
    if facts.cross_tree_or_inherited {
        return Some(SessionAdmission::DenyCrossTree);
    }
    if !facts.binding_found {
        return Some(unbound_session_result(facts.host));
    }
    None
}

fn unbound_session_result(host: SessionHost) -> SessionAdmission {
    match host {
        SessionHost::Codex => SessionAdmission::SkipUnselected,
        SessionHost::OpenCode => SessionAdmission::DenyUnbound,
    }
}

fn check_bound_session_state(facts: SessionAdmissionFacts) -> SessionAdmission {
    if facts.binding_ended {
        return SessionAdmission::DenyEnded;
    }
    if facts.has_unsupported_workspace || (facts.has_rules != facts.has_policy) {
        return SessionAdmission::DenyCorruptBinding;
    }
    if !facts.directory_matches || !facts.workspace_matches {
        return SessionAdmission::DenyLocationMismatch;
    }
    if facts.has_policy {
        SessionAdmission::EvaluatePolicy
    } else {
        SessionAdmission::AllowUnrestricted
    }
}
