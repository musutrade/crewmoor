use crate::{
    Result, absolute, authority,
    policy_kernel::{ManagedTool, NpmSubcommand, WrapperOption},
};
use std::path::Path;

pub(crate) fn path(cwd: Option<&Path>, value: &str) -> Result<String> {
    let full = if Path::new(value).is_absolute() {
        value.to_owned()
    } else {
        let base = cwd.ok_or("relative entry requires a known working directory")?;
        absolute(base)?;
        let base_str = base.to_str().ok_or("entry path is not UTF-8")?;
        format!("{base_str}/{value}")
    };
    let bytes = authority::normalize_lexical_path(full.as_bytes())?.map_err(|err| err.message())?;
    Ok(String::from_utf8(bytes).map_err(|_| "entry path is not UTF-8")?)
}

pub(crate) fn program_name(program: &str) -> String {
    Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.to_owned())
}

pub(crate) fn argv(input: &[String], cwd: Option<&Path>) -> Result<Vec<String>> {
    let mut argv = input.to_vec();
    let Some(program) = argv.first_mut() else {
        return Ok(argv);
    };
    *program = program_name(program);
    match authority::classify_managed_tool(argv[0].as_bytes())? {
        ManagedTool::Cargo => crate::cargo_global(&mut argv)?,
        ManagedTool::Npm => return npm(&argv, cwd),
        ManagedTool::Python => return python_argv(&argv, cwd),
        _ => {}
    }
    Ok(argv)
}

/// Normalize argv for exact `allow` matching: NEVER strips Cargo global flags
/// (`--config`, `--manifest-path`, `-C`, `-Z`, `--target-dir`, etc.). Only strips
/// a leading rustup `+toolchain` selector for Cargo.
pub(crate) fn argv_for_allow(input: &[String], cwd: Option<&Path>) -> Result<Vec<String>> {
    let mut argv = input.to_vec();
    let Some(program) = argv.first_mut() else {
        return Ok(argv);
    };
    *program = program_name(program);
    match authority::classify_managed_tool(argv[0].as_bytes())? {
        ManagedTool::Cargo => {
            if argv.get(1).is_some_and(|arg| arg.starts_with('+')) {
                argv.remove(1);
            }
            Ok(argv)
        }
        ManagedTool::Npm => npm(&argv, cwd),
        ManagedTool::Python => python_argv(&argv, cwd),
        _ => Ok(argv),
    }
}

pub(crate) fn python(program: &str) -> Result<bool> {
    Ok(authority::classify_managed_tool(program.as_bytes())? == ManagedTool::Python)
}

/// Index of the source selector; unknown flags remain explicit unknowns.
pub(crate) fn python_index(args: &[String]) -> Result<Option<usize>> {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let opt = authority::classify_wrapper_option(ManagedTool::Python, arg.as_bytes())?;
        if let Some(done) = python_index_step(args, index, opt)? {
            return Ok(done);
        }
        index += usize::from(opt == WrapperOption::Flag2) + 1;
    }
    Ok(Some(index))
}

fn python_index_step(
    args: &[String],
    index: usize,
    opt: WrapperOption,
) -> Result<Option<Option<usize>>> {
    match opt {
        WrapperOption::EndOfOptions => Ok(Some(Some(index + 1))),
        WrapperOption::Flag1 => Ok(None),
        WrapperOption::Flag2 => {
            args.get(index + 1)
                .ok_or("Python interpreter option operand missing")?;
            Ok(None)
        }
        WrapperOption::UnknownFlag => Ok(Some(None)),
        _ => Ok(Some(Some(index))),
    }
}

fn python_argv(argv: &[String], cwd: Option<&Path>) -> Result<Vec<String>> {
    let Some(index) = python_index(&argv[1..])? else {
        return Ok(argv.to_vec());
    };
    let args = &argv[index + 1..];
    let mut result = vec![argv[0].clone()];
    result.extend_from_slice(args);
    let after_separator = index > 0 && argv[index] == "--";
    if let Some(script) = result
        .get_mut(1)
        .filter(|script| script.as_str() != "-" && (after_separator || !script.starts_with('-')))
    {
        *script = path(cwd, script)?;
    }
    Ok(result)
}

pub(crate) fn python_script(argv: &[String]) -> Result<bool> {
    let Some(program) = argv.first() else {
        return Ok(false);
    };
    if !python(program)? {
        return Ok(false);
    }
    Ok(argv.get(1).is_some_and(|script| !script.starts_with('-')))
}

fn npm_prefix(argv: &[String]) -> Result<(Vec<String>, Option<String>)> {
    let mut args = Vec::new();
    let mut project = None;
    let mut index = 1;
    while let Some(arg) = argv.get(index) {
        let opt = authority::classify_wrapper_option(ManagedTool::Npm, arg.as_bytes())?;
        if opt == WrapperOption::EndOfOptions {
            args.extend_from_slice(&argv[index..]);
            break;
        }
        index += npm_prefix_step(argv, index, opt, &mut args, &mut project)?;
    }
    if project.as_deref() == Some("") {
        return Err("npm --prefix directory missing".into());
    }
    Ok((args, project))
}

fn npm_prefix_step(
    argv: &[String],
    index: usize,
    opt: WrapperOption,
    args: &mut Vec<String>,
    project: &mut Option<String>,
) -> Result<usize> {
    let arg = &argv[index];
    match opt {
        WrapperOption::NpmPrefixNext => {
            let val = argv
                .get(index + 1)
                .ok_or("npm --prefix directory missing")?;
            *project = Some(val.clone());
            Ok(2)
        }
        WrapperOption::NpmPrefixInline => {
            *project = Some(extract_npm_inline_prefix(arg)?);
            Ok(1)
        }
        WrapperOption::Flag1 => Ok(1),
        WrapperOption::Flag2 => {
            argv.get(index + 1).ok_or("npm option operand missing")?;
            Ok(2)
        }
        _ => {
            args.push(arg.clone());
            Ok(1)
        }
    }
}

fn extract_npm_inline_prefix(arg: &str) -> Result<String> {
    let value = arg
        .strip_prefix("--prefix=")
        .or_else(|| arg.strip_prefix("-C"))
        .unwrap_or("");
    if value.is_empty() {
        return Err("npm --prefix directory missing".into());
    }
    Ok(value.to_owned())
}

fn npm_task(args: &[String]) -> Result<Option<(String, &[String])>> {
    let Some(first) = args.first() else {
        return Ok(None);
    };
    let (task, remaining) = match authority::classify_npm_subcommand(first.as_bytes())? {
        NpmSubcommand::Test => ("test", &args[1..]),
        NpmSubcommand::Run if args.get(1).is_some_and(|task| !task.starts_with('-')) => {
            (args[1].as_str(), &args[2..])
        }
        _ => return Ok(None),
    };
    if !remaining.is_empty() && remaining[0] != "--" {
        return Ok(None);
    }
    Ok(Some((task.to_owned(), remaining)))
}

fn npm(argv: &[String], cwd: Option<&Path>) -> Result<Vec<String>> {
    let (args, project) = npm_prefix(argv)?;
    let Some((task, remaining)) = npm_task(&args)? else {
        return Ok(argv.to_vec());
    };
    let project_path = path(cwd, project.as_deref().unwrap_or("."))?;
    let mut result = vec![
        "npm".into(),
        "--prefix".into(),
        project_path,
        "run".into(),
        task,
    ];
    if remaining.len() > 1 {
        result.extend_from_slice(remaining);
    }
    Ok(result)
}
