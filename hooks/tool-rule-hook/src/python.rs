use super::{
    Scanner, bounded_source,
    shell::{read_source, source_path},
};
use crate::{
    Result, authority,
    policy_kernel::{ManagedTool, WrapperOption},
};
use rustpython_ast::{self as ast, Visitor};
use rustpython_parser::Parse;
use std::collections::BTreeMap;

enum Command {
    Shell(String),
    Argv(Vec<String>),
    Python(String),
    PythonFile(String),
    Chdir(Directory),
    Dynamic,
}

enum Directory {
    Inherited,
    Literal(String),
    Dynamic,
}

struct Invocation {
    command: Command,
    directory: Directory,
}

struct Calls<'a> {
    names: &'a [String],
    aliases: BTreeMap<String, Vec<String>>,
    calls: Vec<Invocation>,
}

impl Calls<'_> {
    fn record_alias(&mut self, local: String, target: String) {
        let entry = self.aliases.entry(local).or_default();
        if !entry.contains(&target) {
            entry.push(target);
        }
    }
}

impl Visitor for Calls<'_> {
    fn visit_stmt_import(&mut self, node: ast::StmtImport) {
        for alias in &node.names {
            let local = alias.asname.as_ref().unwrap_or(&alias.name);
            self.record_alias(local.to_string(), alias.name.to_string());
        }
    }

    fn visit_stmt_import_from(&mut self, node: ast::StmtImportFrom) {
        let Some(module) = &node.module else {
            return;
        };
        for alias in &node.names {
            let local = alias.asname.as_ref().unwrap_or(&alias.name);
            self.record_alias(local.to_string(), format!("{module}.{}", alias.name));
        }
    }

    fn visit_expr_call(&mut self, call: ast::ExprCall) {
        if let Some(raw_name) = dotted(&call.func) {
            for candidate in resolve_candidates(&self.aliases, &raw_name) {
                self.dispatch_candidate(&candidate, &call);
            }
        }
        self.generic_visit_expr_call(call);
    }
}

impl Calls<'_> {
    fn dispatch_candidate(&mut self, candidate: &str, call: &ast::ExprCall) {
        if candidate == "os.chdir" {
            let target = call.args.first().or_else(|| kwarg(call, "path"));
            self.calls.push(Invocation {
                command: Command::Chdir(directory(target)),
                directory: Directory::Inherited,
            });
            return;
        }
        if candidate.starts_with("ctypes.") {
            self.calls.push(Invocation {
                command: Command::Dynamic,
                directory: Directory::Inherited,
            });
            return;
        }
        if self.names.iter().any(|n| n == candidate) {
            extract_api_invocations(candidate, call, &mut self.calls);
        }
    }
}

fn resolve_candidates(aliases: &BTreeMap<String, Vec<String>>, name: &str) -> Vec<String> {
    let mut out = vec![name.to_owned()];
    let (head, tail) = match name.split_once('.') {
        Some((head, tail)) => (head, Some(tail)),
        None => (name, None),
    };
    if let Some(targets) = aliases.get(head) {
        for target in targets {
            let resolved = match tail {
                Some(tail) => format!("{target}.{tail}"),
                None => target.clone(),
            };
            if !out.contains(&resolved) {
                out.push(resolved);
            }
        }
    }
    out
}

fn extract_api_invocations(name: &str, call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    match name {
        "os.system" => push_shell_call(call.args.first().or_else(|| kwarg(call, "command")), out),
        "os.popen" | "subprocess.getoutput" | "subprocess.getstatusoutput" => {
            push_shell_call(call.args.first().or_else(|| kwarg(call, "cmd")), out);
        }
        "os.execv" | "os.execve" | "os.execvp" | "os.execvpe" => {
            push_execv(call, 0, "args", out);
        }
        "os.posix_spawn" | "os.posix_spawnp" => {
            push_execv(call, 0, "argv", out);
        }
        "os.spawnv" | "os.spawnve" | "os.spawnvp" | "os.spawnvpe" => {
            push_execv(call, 1, "args", out);
        }
        _ => extract_extended_api(name, call, out),
    }
}

fn extract_extended_api(name: &str, call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    match name {
        "os.execl" | "os.execlp" => push_variadic(call, 0, false, out),
        "os.execle" | "os.execlpe" => push_variadic(call, 0, true, out),
        "os.spawnl" | "os.spawnlp" => push_variadic(call, 1, false, out),
        "os.spawnle" | "os.spawnlpe" => push_variadic(call, 1, true, out),
        _ => extract_async_and_dynamic_api(name, call, out),
    }
}

fn extract_async_and_dynamic_api(name: &str, call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    match name {
        "asyncio.create_subprocess_exec" => push_asyncio_exec(call, out),
        "asyncio.create_subprocess_shell" => push_asyncio_shell(call, out),
        "pty.spawn" => push_pty_spawn(call, out),
        "runpy.run_path" => push_runpy_path(call, out),
        "exec" | "eval" => push_dynamic_eval(call, out),
        "runpy.run_module" => out.push(Invocation {
            command: Command::Dynamic,
            directory: Directory::Inherited,
        }),
        _ => push_default_subprocess(call, out),
    }
}

fn push_shell_call(arg: Option<&ast::Expr>, out: &mut Vec<Invocation>) {
    let command = arg
        .and_then(eval_string)
        .map(Command::Shell)
        .unwrap_or(Command::Dynamic);
    out.push(Invocation {
        command,
        directory: Directory::Inherited,
    });
}

fn push_execv(call: &ast::ExprCall, path_idx: usize, argv_kw: &str, out: &mut Vec<Invocation>) {
    let path_expr = call
        .args
        .get(path_idx)
        .or_else(|| kwarg(call, "path"))
        .or_else(|| kwarg(call, "file"));
    let argv_expr = call.args.get(path_idx + 1).or_else(|| kwarg(call, argv_kw));
    let Some(argv_items) = seq_items(argv_expr) else {
        out.push(Invocation {
            command: Command::Dynamic,
            directory: Directory::Inherited,
        });
        return;
    };
    push_path_and_argv(path_expr.and_then(eval_string), argv_items, out);
}

fn push_variadic(
    call: &ast::ExprCall,
    path_idx: usize,
    has_trailing_env: bool,
    out: &mut Vec<Invocation>,
) {
    let end = call
        .args
        .len()
        .saturating_sub(usize::from(has_trailing_env));
    let argv_start = path_idx + 1;
    if argv_start >= end {
        out.push(Invocation {
            command: Command::Dynamic,
            directory: Directory::Inherited,
        });
        return;
    }
    let path = call.args.get(path_idx).and_then(eval_string);
    let items = eval_expr_slice(&call.args[argv_start..end]);
    push_path_and_argv(path, items, out);
}

fn push_path_and_argv(path: Option<String>, argv: Vec<String>, out: &mut Vec<Invocation>) {
    if let Some(program) = path
        && argv.first() != Some(&program)
    {
        let mut with_path = vec![program];
        if argv.len() > 1 {
            with_path.extend_from_slice(&argv[1..]);
        }
        out.push(Invocation {
            command: Command::Argv(with_path),
            directory: Directory::Inherited,
        });
    }
    out.push(Invocation {
        command: Command::Argv(argv),
        directory: Directory::Inherited,
    });
}

fn push_asyncio_exec(call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    let command = if call.args.is_empty() {
        Command::Dynamic
    } else {
        Command::Argv(eval_expr_slice(&call.args))
    };
    out.push(Invocation {
        command,
        directory: call_directory(call),
    });
}

fn push_asyncio_shell(call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    let arg = call.args.first().or_else(|| kwarg(call, "cmd"));
    let command = arg
        .and_then(eval_string)
        .map(Command::Shell)
        .unwrap_or(Command::Dynamic);
    out.push(Invocation {
        command,
        directory: call_directory(call),
    });
}

fn push_pty_spawn(call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    let arg = call.args.first().or_else(|| kwarg(call, "argv"));
    out.push(Invocation {
        command: invocation(arg),
        directory: Directory::Inherited,
    });
}

fn push_runpy_path(call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    let arg = call.args.first().or_else(|| kwarg(call, "path_name"));
    let command = arg
        .and_then(eval_string)
        .map(Command::PythonFile)
        .unwrap_or(Command::Dynamic);
    out.push(Invocation {
        command,
        directory: Directory::Inherited,
    });
}

fn push_dynamic_eval(call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    let command = call
        .args
        .first()
        .and_then(eval_string)
        .map(Command::Python)
        .unwrap_or(Command::Dynamic);
    out.push(Invocation {
        command,
        directory: Directory::Inherited,
    });
}

fn push_default_subprocess(call: &ast::ExprCall, out: &mut Vec<Invocation>) {
    let argument = call.args.first().or_else(|| kwarg(call, "args"));
    out.push(Invocation {
        command: invocation(argument),
        directory: call_directory(call),
    });
}

fn call_directory(call: &ast::ExprCall) -> Directory {
    if call.keywords.iter().any(|kw| kw.arg.is_none()) {
        return Directory::Dynamic;
    }
    directory(kwarg(call, "cwd"))
}

fn kwarg<'a>(call: &'a ast::ExprCall, name: &str) -> Option<&'a ast::Expr> {
    call.keywords
        .iter()
        .find(|kw| kw.arg.as_deref() == Some(name))
        .map(|kw| &kw.value)
}

fn dotted(expr: &ast::Expr) -> Option<String> {
    let mut parts = Vec::new();
    let mut current = expr;
    loop {
        match current {
            ast::Expr::Name(name) => {
                parts.push(name.id.to_string());
                break;
            }
            ast::Expr::Attribute(attr) => {
                parts.push(attr.attr.to_string());
                current = &attr.value;
            }
            _ => return None,
        }
    }
    parts.reverse();
    Some(parts.join("."))
}

fn eval_string(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Constant(constant) => eval_constant(&constant.value),
        ast::Expr::JoinedStr(joined) => eval_fstring(&joined.values),
        ast::Expr::BinOp(bin) if matches!(bin.op, ast::Operator::Add) => {
            let left = eval_string(&bin.left)?;
            let right = eval_string(&bin.right)?;
            Some(format!("{left}{right}"))
        }
        _ => None,
    }
}

fn eval_constant(value: &ast::Constant) -> Option<String> {
    match value {
        ast::Constant::Str(text) => Some(text.clone()),
        ast::Constant::Bytes(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        _ => None,
    }
}

fn eval_fstring(values: &[ast::Expr]) -> Option<String> {
    let mut out = String::new();
    for part in values {
        match part {
            ast::Expr::Constant(c) => out.push_str(&eval_constant(&c.value)?),
            ast::Expr::FormattedValue(fv)
                if fv.format_spec.is_none() && fv.conversion.is_none() =>
            {
                out.push_str(&eval_string(&fv.value)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn seq_items(expr: Option<&ast::Expr>) -> Option<Vec<String>> {
    let items = match expr? {
        ast::Expr::List(list) => &list.elts,
        ast::Expr::Tuple(tuple) => &tuple.elts,
        _ => return None,
    };
    Some(eval_expr_slice(items))
}

fn eval_expr_slice(items: &[ast::Expr]) -> Vec<String> {
    items
        .iter()
        .map(|expr| match expr {
            ast::Expr::Starred(_) => "\0dynamic".into(),
            other => eval_string(other).unwrap_or_else(|| "\0dynamic".into()),
        })
        .collect()
}

fn invocation(expr: Option<&ast::Expr>) -> Command {
    let Some(expr) = expr else {
        return Command::Dynamic;
    };
    if let Some(value) = eval_string(expr) {
        return Command::Shell(value);
    }
    seq_items(Some(expr))
        .map(Command::Argv)
        .unwrap_or(Command::Dynamic)
}

fn directory(expr: Option<&ast::Expr>) -> Directory {
    let Some(expr) = expr else {
        return Directory::Inherited;
    };
    match expr {
        ast::Expr::Constant(value) if value.value == ast::Constant::None => Directory::Inherited,
        expr => eval_string(expr)
            .map(Directory::Literal)
            .unwrap_or(Directory::Dynamic),
    }
}

impl Scanner<'_> {
    pub(super) fn python_entry(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        let Some(index) = super::normalize::python_index(args)? else {
            self.scan.unresolved = true;
            return Ok(());
        };
        self.python_target(&args[index..], stdin)
    }

    fn python_target(&mut self, args: &[String], stdin: Option<&str>) -> Result<()> {
        let Some(first) = args.first() else {
            return self.python(stdin.ok_or("Python stdin source unavailable")?);
        };
        if first == "-" {
            return self.python(stdin.ok_or("Python stdin source unavailable")?);
        }
        let opt = authority::classify_wrapper_option(ManagedTool::Python, first.as_bytes())?;
        self.python_dispatch(opt, first, args, stdin)
    }

    fn python_dispatch(
        &mut self,
        opt: WrapperOption,
        first: &str,
        args: &[String],
        _stdin: Option<&str>,
    ) -> Result<()> {
        match opt {
            WrapperOption::PythonCommandInline => {
                let source = inline_python_code(first).ok_or("Python -c source missing")?;
                self.python(source)
            }
            WrapperOption::PythonCommandNext => {
                self.python(args.get(1).ok_or("Python -c source missing")?)
            }
            WrapperOption::Positional => self.python_file(first),
            _ => {
                self.scan.unresolved = true;
                Ok(())
            }
        }
    }

    fn python_file(&mut self, path: &str) -> Result<()> {
        let path = source_path(self.cwd_known.then_some(self.cwd.as_path()), path)?;
        self.python(&read_source(&path)?)
    }

    fn python(&mut self, source: &str) -> Result<()> {
        bounded_source(source)?;
        if self.depth >= 16 {
            return Err("tool policy wrapper nesting exceeds 16".into());
        }
        let suite = ast::Suite::parse(source, "<tool-policy>")
            .map_err(|_| "Python source syntax is invalid or unsupported")?;
        let mut calls = Calls {
            names: &self.policy.python_calls,
            aliases: BTreeMap::new(),
            calls: Vec::new(),
        };
        for statement in suite {
            calls.visit_stmt(statement);
        }
        let saved_cwd = (self.cwd.clone(), self.cwd_known);
        self.depth += 1;
        let result = self.python_calls(calls.calls);
        self.depth -= 1;
        self.cwd = saved_cwd.0;
        self.cwd_known = saved_cwd.1;
        result
    }

    fn python_calls(&mut self, calls: Vec<Invocation>) -> Result<()> {
        for call in calls {
            self.python_call(call)?;
        }
        Ok(())
    }

    fn python_call(&mut self, call: Invocation) -> Result<()> {
        if let Command::Chdir(dir) = call.command {
            self.child_directory(dir);
            return Ok(());
        }
        let cwd = self.cwd.clone();
        let known = self.cwd_known;
        self.child_directory(call.directory);
        let result = self.run_python_command(call.command);
        self.cwd = cwd;
        self.cwd_known = known;
        result
    }

    fn run_python_command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Shell(command) => self.shell(&command),
            Command::Argv(argv) => self.argv(&argv, None),
            Command::Python(code) => self.python(&code),
            Command::PythonFile(path) => self.python_file(&path),
            Command::Chdir(_) => Ok(()),
            Command::Dynamic => {
                self.scan.unresolved = true;
                Ok(())
            }
        }
    }

    fn child_directory(&mut self, directory: Directory) {
        match directory {
            Directory::Inherited => {}
            Directory::Literal(path) => {
                if std::path::Path::new(&path).is_absolute() {
                    self.cwd_known = true;
                }
                self.cwd = self.cwd.join(path);
            }
            Directory::Dynamic => {
                self.cwd_known = false;
                self.scan.unresolved = true;
            }
        }
    }
}

fn inline_python_code(arg: &str) -> Option<&str> {
    let rest = arg.strip_prefix('-')?;
    let pos = rest.find('c')?;
    let code = &rest[pos + 1..];
    (!code.is_empty()).then_some(code)
}
