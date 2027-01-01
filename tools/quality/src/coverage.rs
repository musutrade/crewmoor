use crate::{Result, source::Function};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub struct Report {
    #[serde(rename = "type")]
    kind: String,
    data: Vec<Data>,
}
#[derive(Deserialize)]
struct Data {
    files: Vec<File>,
}
#[derive(Deserialize)]
struct File {
    filename: PathBuf,
    segments: Vec<Segment>,
}
// LLVM segment: line, column, execution count, has_count, region_entry, gap.
#[derive(Deserialize)]
struct Segment(u64, u64, u64, bool, bool, bool);
pub type Lines = BTreeMap<usize, bool>;

pub fn score(cc: u64, coverage: f64) -> Result<f64> {
    if cc == 0 || !coverage.is_finite() || !(0.0..=1.0).contains(&coverage) {
        return Err("invalid CC or coverage".into());
    }
    let value = (cc as f64).powi(2) * (1.0 - coverage).powi(3) + cc as f64;
    Ok(value)
}
pub fn enforce(cc: u64, coverage: f64) -> Result<f64> {
    let value = score(cc, coverage)?;
    if value > 10.0 {
        return Err(format!("CRAP {value} > 10").into());
    }
    Ok(value)
}
pub fn parse(text: &str) -> Result<BTreeMap<PathBuf, Lines>> {
    parse_for(text, &[])
}
pub fn parse_for(text: &str, wanted: &[PathBuf]) -> Result<BTreeMap<PathBuf, Lines>> {
    parse_scoped(text, wanted, &[])
}
pub fn parse_scoped(
    text: &str,
    wanted: &[PathBuf],
    excluded: &[PathBuf],
) -> Result<BTreeMap<PathBuf, Lines>> {
    let report: Report = serde_json::from_str(text)?;
    if report.kind != "llvm.coverage.json.export" || report.data.is_empty() {
        return Err("missing LLVM coverage data".into());
    }
    let mut files = BTreeMap::new();
    for data in report.data {
        merge_data(&mut files, data, wanted, excluded)?;
    }
    if files.is_empty() {
        return Err("empty coverage file inventory".into());
    }
    Ok(files)
}
fn merge_data(
    files: &mut BTreeMap<PathBuf, Lines>,
    data: Data,
    wanted: &[PathBuf],
    excluded: &[PathBuf],
) -> Result<()> {
    for file in data.files {
        if selected(&file.filename, wanted, excluded)? {
            merge_file(files, file)?;
        }
    }
    Ok(())
}
fn selected(path: &Path, wanted: &[PathBuf], excluded: &[PathBuf]) -> Result<bool> {
    let actual = if path.exists() {
        path.canonicalize()?
    } else {
        path.to_path_buf()
    };
    if wanted.is_empty() || wanted.contains(&actual) {
        return Ok(true);
    }
    if excluded.iter().any(|root| actual.starts_with(root)) {
        return Ok(false);
    }
    Err(format!(
        "coverage source missing from AST inventory: {}",
        path.display()
    )
    .into())
}
fn merge_file(files: &mut BTreeMap<PathBuf, Lines>, file: File) -> Result<()> {
    let path = file.filename.canonicalize()?;
    let skipped = non_code_lines(&path)?;
    let lines = files.entry(path).or_default();
    let mut active = None;
    for segment in file.segments {
        active = merge_segment(lines, active, segment, &skipped)?;
    }
    Ok(())
}
fn merge_segment(
    lines: &mut Lines,
    active: Option<(usize, bool)>,
    s: Segment,
    skipped: &[bool],
) -> Result<Option<(usize, bool)>> {
    let line = segment_line(&s)?;
    if let Some((prev_line, prev_hit)) = active {
        sweep_lines(lines, prev_line, line, s.1, prev_hit, skipped);
    }
    // Only has_count and non-gap segments contribute executable lines.
    let _region_entry = s.4;
    if s.3 && !s.5 {
        let hit = s.2 > 0;
        if !is_skipped_line(skipped, line) {
            mark_line(lines, line, hit);
        }
        return Ok(Some((line, hit)));
    }
    Ok(None)
}
fn segment_line(s: &Segment) -> Result<usize> {
    if s.0 == 0 || s.1 == 0 {
        return Err("invalid LLVM source coordinate".into());
    }
    Ok(usize::try_from(s.0)?)
}
fn sweep_lines(
    lines: &mut Lines,
    prev_line: usize,
    cur_line: usize,
    cur_col: u64,
    hit: bool,
    skipped: &[bool],
) {
    if cur_line <= prev_line {
        return;
    }
    let end = if cur_col > 1 { cur_line } else { cur_line - 1 };
    for line in (prev_line + 1)..=end {
        if !is_skipped_line(skipped, line) {
            mark_line(lines, line, hit);
        }
    }
}
fn is_skipped_line(skipped: &[bool], line: usize) -> bool {
    skipped
        .get(line.saturating_sub(1))
        .copied()
        .unwrap_or(false)
}
/// Identify blank and comment-only lines (1-indexed via `line - 1`) so sweeping multi-line
/// LLVM coverage segments never inflates executable line coverage with comments or whitespace.
fn non_code_lines(path: &Path) -> Result<Vec<bool>> {
    let text = std::fs::read_to_string(path)?;
    let mut depth = 0usize;
    Ok(text
        .lines()
        .map(|line| scan_comment_only(line, &mut depth))
        .collect())
}
fn scan_comment_only(line: &str, block_depth: &mut usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut has_code = false;
    while i < bytes.len() {
        i = step_comment_scan(bytes, i, block_depth, &mut has_code);
    }
    !has_code
}
fn step_comment_scan(bytes: &[u8], i: usize, depth: &mut usize, has_code: &mut bool) -> usize {
    if *depth > 0 {
        return advance_block_comment(bytes, i, depth);
    }
    if bytes[i].is_ascii_whitespace() {
        return i + 1;
    }
    if bytes[i..].starts_with(b"//") {
        return bytes.len();
    }
    if bytes[i..].starts_with(b"/*") {
        *depth += 1;
        return i + 2;
    }
    *has_code = true;
    skip_literal_or_byte(bytes, i)
}
fn skip_literal_or_byte(bytes: &[u8], i: usize) -> usize {
    match bytes[i] {
        b'"' => skip_quoted(bytes, i + 1),
        b'\'' => skip_char_literal(bytes, i),
        _ => i + 1,
    }
}
fn skip_quoted(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == b'"' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    bytes.len()
}
fn skip_char_literal(bytes: &[u8], i: usize) -> usize {
    if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') {
        return i + 4;
    }
    if bytes.get(i + 2) == Some(&b'\'') {
        return i + 3;
    }
    i + 1
}
fn advance_block_comment(bytes: &[u8], i: usize, depth: &mut usize) -> usize {
    if bytes[i..].starts_with(b"/*") {
        *depth += 1;
        return i + 2;
    }
    if bytes[i..].starts_with(b"*/") {
        *depth -= 1;
        return i + 2;
    }
    i + 1
}
fn mark_line(lines: &mut Lines, line: usize, hit: bool) {
    let entry = lines.entry(line).or_default();
    *entry |= hit;
}
pub fn fraction(lines: &Lines, function: &Function) -> Result<f64> {
    fraction_excluding(lines, function, &[])
}
pub fn fraction_excluding(
    lines: &Lines,
    function: &Function,
    nested: &[(usize, usize)],
) -> Result<f64> {
    let values: Vec<_> = lines
        .range(function.start..=function.end)
        .filter(|(line, _)| !nested.iter().any(|(s, e)| (*s..=*e).contains(*line)))
        .map(|(_, v)| *v)
        .collect();
    if values.is_empty() {
        return Err(format!("missing coverage for {}", function.name).into());
    }
    Ok(values.iter().filter(|v| **v).count() as f64 / values.len() as f64)
}
fn nested_ranges(function: &Function, functions: &[Function]) -> Vec<(usize, usize)> {
    functions
        .iter()
        .filter(|other| {
            other.start >= function.start
                && other.end <= function.end
                && (other.start > function.start || other.end < function.end)
        })
        .map(|other| (other.start, other.end))
        .collect()
}
pub fn check_file(
    path: &Path,
    functions: &[Function],
    files: &BTreeMap<PathBuf, Lines>,
) -> Result<usize> {
    if functions.is_empty() {
        return Ok(0);
    }
    let lines = files.get(path).ok_or("source file has no coverage")?;
    for function in functions {
        let nested = nested_ranges(function, functions);
        check_function(path, function, lines, &nested)?;
    }
    Ok(functions.len())
}
fn check_function(
    path: &Path,
    f: &Function,
    lines: &Lines,
    nested: &[(usize, usize)],
) -> Result<()> {
    if f.unsupported {
        return Err(format!("unsupported macro in {}:{}", path.display(), f.start).into());
    }
    let cov = fraction_excluding(lines, f, nested)?;
    let value = score(f.cc, cov)?;
    println!(
        "{}:{} {} CC={} coverage={cov:.6} CRAP={value:.6}",
        path.display(),
        f.start,
        f.name,
        f.cc
    );
    enforce(f.cc, cov)?;
    Ok(())
}
