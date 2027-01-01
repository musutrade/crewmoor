use super::{CommandFlags, Scanner, bounded_source};
use crate::{
    Result, authority,
    policy_kernel::{EnvAssignClass, ManagedTool, WrapperOption},
};
use std::{fs::File, io::Read, path::Path};
use tree_sitter::Node;

impl Scanner<'_> {
    pub(super) fn shell(&mut self, source: &str) -> Result<()> {
        bounded_source(source)?;
        if self.depth >= 16 {
            return Err("tool policy wrapper nesting exceeds 16".into());
        }
        let tree = self
            .parser
            .parse(source, None)
            .ok_or("shell parsing did not complete")?;
        if tree.root_node().has_error() {
            return Err("unsupported or malformed shell syntax".into());
        }
        self.depth += 1;
        let result = self.walk(tree.root_node(), source);
        self.depth -= 1;
        result
    }

    fn walk(&mut self, node: Node<'_>, source: &str) -> Result<()> {
        if node.kind() == "subshell" {
            return self.walk_subshell(node, source);
        }
        if node.kind() == "command" {
            self.command(node, source)?;
        } else if node.kind() == "variable_assignment" && !is_command_child(node) {
            self.handle_assignment(node, source)?;
        }
        self.walk_children(node, source)
    }

    fn walk_subshell(&mut self, node: Node<'_>, source: &str) -> Result<()> {
        let saved_cwd = (self.cwd.clone(), self.cwd_known);
        let saved_env = (self.cargo_aliases.clone(), self.has_cargo_alias_env);
        let result = self.walk_children(node, source);
        self.cwd = saved_cwd.0;
        self.cwd_known = saved_cwd.1;
        self.cargo_aliases = saved_env.0;
        self.has_cargo_alias_env = saved_env.1;
        result
    }

    fn walk_children(&mut self, node: Node<'_>, source: &str) -> Result<()> {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.walk(child, source)?;
        }
        Ok(())
    }

    fn command(&mut self, node: Node<'_>, source: &str) -> Result<()> {
        let saved_env = (self.cargo_aliases.clone(), self.has_cargo_alias_env);
        let result = self.command_inner(node, source);
        self.cargo_aliases = saved_env.0;
        self.has_cargo_alias_env = saved_env.1;
        result
    }

    fn command_inner(&mut self, node: Node<'_>, source: &str) -> Result<()> {
        let mut flags = CommandFlags::default();
        self.collect_command_assignments(node, source, &mut flags)?;
        let word_nodes = collect_command_words(node)?;
        let mut argv = Vec::with_capacity(word_nodes.len());
        for word_node in word_nodes {
            let (word, dynamic) = self.word(word_node, source)?;
            flags.has_dynamic |= dynamic;
            argv.push(word);
        }
        let stdin = self.resolve_command_stdin(node, source, &argv, &mut flags)?;
        self.argv_with_flags(&argv, stdin.as_deref(), flags)
    }

    fn collect_command_assignments(
        &mut self,
        node: Node<'_>,
        source: &str,
        flags: &mut CommandFlags,
    ) -> Result<()> {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "variable_assignment" && self.handle_assignment(child, source)? {
                flags.has_shell_control_bypass = true;
            }
        }
        Ok(())
    }

    fn handle_assignment(&mut self, node: Node<'_>, source: &str) -> Result<bool> {
        let Some(name_node) = node.child_by_field_name("name") else {
            return Ok(false);
        };
        let name = name_node.utf8_text(source.as_bytes())?;
        let val_node = node.child_by_field_name("value");
        let val = val_node.map(|v| literal(v, source)).transpose()?.flatten();
        let assign_str = format!("{name}={}", val.as_deref().unwrap_or(""));
        self.apply_env_assignment(&assign_str, val.as_deref())
    }

    pub(super) fn apply_env_assignment(
        &mut self,
        assign: &str,
        literal_val: Option<&str>,
    ) -> Result<bool> {
        match authority::classify_env_assignment(assign.as_bytes())? {
            EnvAssignClass::CargoAlias => {
                self.record_cargo_alias_env(assign, literal_val);
                Ok(false)
            }
            EnvAssignClass::ShellHookEnv => {
                self.scan_shell_hook_env(literal_val)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn scan_shell_hook_env(&mut self, literal_val: Option<&str>) -> Result<()> {
        let Some(path_str) = literal_val.filter(|s| !s.is_empty() && !s.contains('\0')) else {
            self.scan.unresolved = true;
            return Err("dynamic shell startup hook environment variable is unsupported".into());
        };
        let path = source_path(self.cwd_known.then_some(self.cwd.as_path()), path_str)?;
        self.shell(&read_source(&path)?)
    }

    fn resolve_command_stdin(
        &mut self,
        node: Node<'_>,
        source: &str,
        argv: &[String],
        flags: &mut CommandFlags,
    ) -> Result<Option<String>> {
        if !needs_stdin(argv)? {
            return Ok(None);
        }
        let info = stdin_source(node, source, self.cwd_known.then_some(self.cwd.as_path()))?;
        flags.has_non_stdin_fd_decoy |= info.non_stdin_decoy;
        Ok(info.content)
    }

    fn word(&mut self, node: Node<'_>, source: &str) -> Result<(String, bool)> {
        if let Some(word) = literal(node, source)? {
            return Ok((word, false));
        }
        self.scan.unresolved = true;
        Ok(("\0dynamic".into(), true))
    }
}

fn is_command_child(node: Node<'_>) -> bool {
    node.parent().is_some_and(|p| p.kind() == "command")
}

fn collect_command_words<'a>(node: Node<'a>) -> Result<Vec<Node<'a>>> {
    let mut words: Vec<(usize, Node<'a>)> = Vec::new();
    let name = node
        .child_by_field_name("name")
        .ok_or("shell command has no name")?;
    words.push((name.start_byte(), name));
    collect_direct_args(node, &mut words);
    collect_interleaved_redirect_words(node, &mut words);
    words.sort_by_key(|(start, _)| *start);
    words.dedup_by_key(|(start, _)| *start);
    Ok(words.into_iter().map(|(_, n)| n).collect())
}

fn collect_direct_args<'a>(node: Node<'a>, words: &mut Vec<(usize, Node<'a>)>) {
    let redirect_start = redirected_start(node);
    let mut cursor = node.walk();
    for argument in node.children_by_field_name("argument", &mut cursor) {
        if argument.kind() == "number" && redirect_start == Some(argument.end_byte()) {
            continue;
        }
        words.push((argument.start_byte(), argument));
    }
}

fn collect_interleaved_redirect_words<'a>(node: Node<'a>, words: &mut Vec<(usize, Node<'a>)>) {
    collect_redirects_in_scope(node, words);
    if let Some(parent) = enclosing_redirected_statement(node) {
        collect_redirects_in_scope(parent, words);
    }
}

fn enclosing_redirected_statement(node: Node<'_>) -> Option<Node<'_>> {
    let parent = node
        .parent()
        .filter(|p| p.kind() == "redirected_statement")?;
    (parent.child_by_field_name("body").map(|b| b.id()) == Some(node.id())).then_some(parent)
}

fn collect_redirects_in_scope<'a>(scope: Node<'a>, words: &mut Vec<(usize, Node<'a>)>) {
    let mut cursor = scope.walk();
    for child in scope.named_children(&mut cursor) {
        match child.kind() {
            "file_redirect" => collect_file_redirect_extra_words(child, words),
            "heredoc_redirect" => collect_heredoc_extra_words(child, words),
            _ => {}
        }
    }
}

fn collect_file_redirect_extra_words<'a>(redirect: Node<'a>, words: &mut Vec<(usize, Node<'a>)>) {
    let mut cursor = redirect.walk();
    let mut seen_dest = false;
    for child in redirect.named_children(&mut cursor) {
        if child.kind() == "file_descriptor" {
            continue;
        }
        if !seen_dest {
            seen_dest = true;
            continue;
        }
        words.push((child.start_byte(), child));
    }
}

fn collect_heredoc_extra_words<'a>(redirect: Node<'a>, words: &mut Vec<(usize, Node<'a>)>) {
    let mut cursor = redirect.walk();
    for child in redirect.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "file_descriptor" | "heredoc_start" | "heredoc_body" | "heredoc_end" | "comment"
        ) {
            continue;
        }
        words.push((child.start_byte(), child));
    }
}

fn needs_stdin(mut argv: &[String]) -> Result<bool> {
    for _ in 0..16 {
        let Some(program) = argv.first() else {
            return Ok(false);
        };
        let name = super::normalize::program_name(program);
        let tool = authority::classify_managed_tool(name.as_bytes())?;
        if super::is_wrapper_tool(tool) {
            let Some(next) = super::wrapper_args(tool, &argv[1..])? else {
                return Ok(false);
            };
            argv = next;
        } else {
            return interpreter_stdin(tool, &argv[1..]);
        }
    }
    Ok(false)
}

fn interpreter_stdin(tool: ManagedTool, args: &[String]) -> Result<bool> {
    match tool {
        ManagedTool::Shell => {
            let src = super::shell_source(args)?;
            Ok(matches!(src, super::ShellSource::Stdin))
        }
        ManagedTool::Python => python_stdin(args),
        _ => Ok(false),
    }
}

fn python_stdin(args: &[String]) -> Result<bool> {
    let Some(index) = super::normalize::python_index(args)? else {
        return Ok(false);
    };
    let Some(first) = args.get(index) else {
        return Ok(true);
    };
    if first == "-" {
        return Ok(true);
    }
    let opt = authority::classify_wrapper_option(ManagedTool::Python, first.as_bytes())?;
    Ok(!matches!(
        opt,
        WrapperOption::PythonCommandInline
            | WrapperOption::PythonCommandNext
            | WrapperOption::PythonModuleInline
            | WrapperOption::PythonModuleNext
    ) && first == "-")
}

fn literal(node: Node<'_>, source: &str) -> Result<Option<String>> {
    let mut ansi = Vec::new();
    let mut unquoted = String::new();
    if !collect_literal_parts(node, source, false, &mut ansi, &mut unquoted)? {
        return Ok(None);
    }
    if has_unescaped_glob(&unquoted) || has_unescaped_brace(&unquoted) {
        return Ok(None);
    }
    let decoded = ansi_words(node, ansi, source)?;
    let words = shlex::split(&decoded).ok_or("invalid literal shell word")?;
    if words.len() == 1 {
        Ok(words.into_iter().next())
    } else {
        Ok(None)
    }
}

fn collect_literal_parts<'a>(
    node: Node<'a>,
    source: &str,
    quoted: bool,
    ansi: &mut Vec<Node<'a>>,
    unquoted: &mut String,
) -> Result<bool> {
    if node.kind() == "ansi_c_string" {
        ansi.push(node);
        return Ok(true);
    }
    if is_dynamic_shell_node(node.kind()) {
        return Ok(false);
    }
    let now_quoted = quoted || matches!(node.kind(), "string" | "raw_string");
    if node.child_count() == 0 {
        return collect_leaf_text(node, source, now_quoted, unquoted);
    }
    collect_child_parts(node, source, now_quoted, ansi, unquoted)
}

fn collect_leaf_text(
    node: Node<'_>,
    source: &str,
    quoted: bool,
    unquoted: &mut String,
) -> Result<bool> {
    if !quoted {
        unquoted.push_str(node.utf8_text(source.as_bytes())?);
    }
    Ok(true)
}

fn collect_child_parts<'a>(
    node: Node<'a>,
    source: &str,
    quoted: bool,
    ansi: &mut Vec<Node<'a>>,
    unquoted: &mut String,
) -> Result<bool> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !collect_literal_parts(child, source, quoted, ansi, unquoted)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_dynamic_shell_node(kind: &str) -> bool {
    matches!(
        kind,
        "simple_expansion"
            | "expansion"
            | "command_substitution"
            | "process_substitution"
            | "arithmetic_expansion"
            | "translated_string"
            | "brace_expression"
            | "extglob_pattern"
    )
}

fn has_unescaped_glob(text: &str) -> bool {
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if matches!(ch, '*' | '?' | '[') {
            return true;
        }
    }
    false
}

fn has_unescaped_brace(text: &str) -> bool {
    let stripped = strip_escaped_chars(text);
    let Some(start) = stripped.find('{') else {
        return false;
    };
    let Some(end) = stripped[start + 1..].find('}') else {
        return false;
    };
    let inner = &stripped[start + 1..start + 1 + end];
    inner.contains(',') || inner.contains("..")
}

fn strip_escaped_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let _ = chars.next();
        } else {
            out.push(ch);
        }
    }
    out
}

fn ansi_words(node: Node<'_>, mut parts: Vec<Node<'_>>, source: &str) -> Result<String> {
    let mut text = node.utf8_text(source.as_bytes())?.to_owned();
    parts.sort_by_key(|part| std::cmp::Reverse(part.start_byte()));
    for part in parts {
        let value = super::ansi::decode(part.utf8_text(source.as_bytes())?)?;
        let quoted = shlex::try_quote(&value)?;
        let range = part.start_byte() - node.start_byte()..part.end_byte() - node.start_byte();
        text.replace_range(range, &quoted);
    }
    Ok(text)
}

struct StdinInfo {
    content: Option<String>,
    non_stdin_decoy: bool,
}

fn stdin_source(node: Node<'_>, source: &str, cwd: Option<&Path>) -> Result<StdinInfo> {
    let mut info = StdinInfo {
        content: None,
        non_stdin_decoy: false,
    };
    scan_scope_redirects(node, source, cwd, &mut info)?;
    if let Some(parent) = enclosing_redirected_statement(node) {
        scan_scope_redirects(parent, source, cwd, &mut info)?;
    }
    Ok(info)
}

fn scan_scope_redirects(
    scope: Node<'_>,
    source: &str,
    cwd: Option<&Path>,
    info: &mut StdinInfo,
) -> Result<()> {
    let mut cursor = scope.walk();
    for child in scope.named_children(&mut cursor) {
        if let Some(value) = redirect_source(child, source, cwd, &mut info.non_stdin_decoy)? {
            if info.content.is_some() {
                return Err("multiple stdin redirects are unsupported".into());
            }
            info.content = Some(value);
        }
    }
    Ok(())
}

fn redirect_source(
    node: Node<'_>,
    source: &str,
    cwd: Option<&Path>,
    non_stdin_decoy: &mut bool,
) -> Result<Option<String>> {
    match node.kind() {
        "heredoc_redirect" => heredoc_stdin(node, source, non_stdin_decoy),
        "herestring_redirect" => herestring_stdin(node, source, non_stdin_decoy),
        "file_redirect" => file_stdin(node, source, cwd, non_stdin_decoy),
        _ => Ok(None),
    }
}

fn heredoc_stdin(
    node: Node<'_>,
    source: &str,
    non_stdin_decoy: &mut bool,
) -> Result<Option<String>> {
    if !redirect_descriptor_is_stdin(node, source)? {
        *non_stdin_decoy = true;
        return Ok(None);
    }
    let mut cursor = node.walk();
    let body = node
        .named_children(&mut cursor)
        .find(|part| part.kind() == "heredoc_body")
        .ok_or("heredoc source missing")?;
    Ok(Some(body.utf8_text(source.as_bytes())?.into()))
}

fn herestring_stdin(
    node: Node<'_>,
    source: &str,
    non_stdin_decoy: &mut bool,
) -> Result<Option<String>> {
    if !redirect_descriptor_is_stdin(node, source)? {
        *non_stdin_decoy = true;
        return Ok(None);
    }
    let mut cursor = node.walk();
    let part = node
        .named_children(&mut cursor)
        .filter(|part| part.kind() != "file_descriptor")
        .last()
        .ok_or("here-string source missing")?;
    let value = literal(part, source)?.ok_or("dynamic here-string source unavailable")?;
    Ok(Some(value))
}

fn redirect_descriptor_is_stdin(node: Node<'_>, source: &str) -> Result<bool> {
    if let Some(desc) = node.child_by_field_name("descriptor") {
        return Ok(desc.utf8_text(source.as_bytes())?.trim() == "0");
    }
    let text = node.utf8_text(source.as_bytes())?.trim_start();
    let leading_digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    if !leading_digits.is_empty() {
        return Ok(leading_digits == "0");
    }
    Ok(preceding_fd_is_stdin(node, source))
}

fn preceding_fd_is_stdin(node: Node<'_>, source: &str) -> bool {
    let prefix = &source.as_bytes()[..node.start_byte()];
    let digits = prefix
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_digit())
        .count();
    digits == 0 || &prefix[prefix.len() - digits..] == b"0"
}

fn redirected_start(node: Node<'_>) -> Option<usize> {
    let parent = node
        .parent()
        .filter(|p| p.kind() == "redirected_statement")?;
    let mut cursor = parent.walk();
    parent
        .children_by_field_name("redirect", &mut cursor)
        .map(|child| child.start_byte())
        .next()
}

fn file_stdin(
    node: Node<'_>,
    source: &str,
    cwd: Option<&Path>,
    non_stdin_decoy: &mut bool,
) -> Result<Option<String>> {
    let text = node.utf8_text(source.as_bytes())?.trim_start();
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    if !rest.starts_with('<') || rest.starts_with("<&") {
        return Ok(None);
    }
    if !redirect_descriptor_is_stdin(node, source)? {
        *non_stdin_decoy = true;
        return Ok(None);
    }
    read_stdin_destination(node, source, cwd)
}

fn read_stdin_destination(
    node: Node<'_>,
    source: &str,
    cwd: Option<&Path>,
) -> Result<Option<String>> {
    let destination = node
        .child_by_field_name("destination")
        .ok_or("stdin file missing")?;
    let path = literal(destination, source)?.ok_or("dynamic stdin file unavailable")?;
    Ok(Some(read_source(&source_path(cwd, &path)?)?))
}

pub(super) fn source_path(cwd: Option<&Path>, path: &str) -> Result<std::path::PathBuf> {
    let path = Path::new(path);
    if path.is_absolute() {
        return Ok(path.into());
    }
    Ok(cwd
        .ok_or("relative source requires a known working directory")?
        .join(path))
}

pub(super) fn read_source(path: &Path) -> Result<String> {
    let mut source = String::new();
    File::open(path)
        .map_err(|_| "script/stdin source is unreadable")?
        .take(1_048_577)
        .read_to_string(&mut source)
        .map_err(|_| "script source is not readable UTF-8")?;
    bounded_source(&source)?;
    Ok(source)
}
