//! Pure zero-I/O single-pass `O(N)` feedback journal boundary and
//! `session-rejected` fragment scanner, mirrored 1:1 in
//! `rattle-authority/journal_repair/` (`CMRA` v3).

/// Half-open byte span `[start, end)` within a physical journal line.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// Summary facts for the verified repair verdict decision kernel.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RepairDecisionFacts {
    pub has_corrupt_fragments: bool,
    pub has_rejection_flag: bool,
    pub has_recovered_hook_rejection: bool,
    pub any_unrecovered_has_rejection_fragment: bool,
}

/// Outcome of the verified journal repair verdict kernel.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RepairVerdict {
    CleanNoOp = 0,
    CommitRepair = 1,
    BlockedRejectionFragment = 2,
}

impl RepairVerdict {
    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::CleanNoOp),
            1 => Some(Self::CommitRepair),
            2 => Some(Self::BlockedRejectionFragment),
            _ => None,
        }
    }
}

/// Deduplication decision for blocked quarantine artifacts.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BlockedQuarantineAction {
    WriteOnce = 0,
    ReuseExisting = 1,
}

impl BlockedQuarantineAction {
    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::WriteOnce),
            1 => Some(Self::ReuseExisting),
            _ => None,
        }
    }
}

const REJECTED_BYTES: &[u8] = b"session-rejected";
const SOURCE_KEY: &[u8] = b"source";
const RECEIVED_MS_KEY: &[u8] = b"received_ms";

const F_ALLOW: u8 = 1;
const F_EXPECT_KEY: u8 = 2;
const F_KEY_SOURCE: u8 = 4;
const F_EXPECT_COLON: u8 = 8;

fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_post_string_delim(b: u8) -> bool {
    matches!(b, b',' | b'}' | b']' | b':')
}

fn skip_ws(buf: &[u8], mut pos: usize) -> usize {
    while pos < buf.len() && is_ascii_ws(buf[pos]) {
        pos += 1;
    }
    pos
}

fn is_valid_post_string(buf: &[u8], after_quote: usize) -> bool {
    let next = skip_ws(buf, after_quote);
    buf.get(next).is_none_or(|&b| is_post_string_delim(b))
}

fn insert_maximal_span(spans: &mut Vec<Span>, start: usize, end: usize) {
    while spans.last().is_some_and(|last| last.end > start) {
        spans.pop();
    }
    spans.push(Span { start, end });
}

struct ObjectScanState {
    opens: Vec<usize>,
    spans: Vec<Span>,
    in_string: bool,
    last_brace_in_str: Option<usize>,
}

impl ObjectScanState {
    fn new() -> Self {
        Self {
            opens: Vec::new(),
            spans: Vec::new(),
            in_string: false,
            last_brace_in_str: None,
        }
    }

    fn step_in_string(&mut self, buf: &[u8], pos: usize) -> usize {
        match buf[pos] {
            b'\\' => (pos + 2).min(buf.len()),
            b'{' => {
                self.last_brace_in_str = Some(pos);
                pos + 1
            }
            b'"' => {
                self.handle_string_quote(buf, pos + 1);
                pos + 1
            }
            _ => pos + 1,
        }
    }

    fn handle_string_quote(&mut self, buf: &[u8], after: usize) {
        if is_valid_post_string(buf, after) {
            self.in_string = false;
            self.last_brace_in_str = None;
        } else if let Some(brace) = self.last_brace_in_str.take() {
            self.opens.push(brace);
        } else {
            self.in_string = false;
        }
    }

    fn step_outside(&mut self, b: u8, pos: usize) -> usize {
        match b {
            b'"' => {
                self.in_string = true;
                self.last_brace_in_str = None;
            }
            b'{' => self.opens.push(pos),
            b'}' => {
                if let Some(start) = self.opens.pop() {
                    insert_maximal_span(&mut self.spans, start, pos + 1);
                }
            }
            _ => {}
        }
        pos + 1
    }
}

/// Single-pass `O(N)` balanced JSON object boundary scanner with torn-string splice recovery.
pub fn scan_object_spans(buf: &[u8]) -> Vec<Span> {
    let mut state = ObjectScanState::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        pos = if state.in_string {
            state.step_in_string(buf, pos)
        } else {
            state.step_outside(buf[pos], pos)
        };
    }
    state.spans
}

/// Computes all non-empty complementary unrecovered byte spans in `0..total_len`.
/// Returns `None` if `recovered` is not strictly valid, sorted, and non-overlapping.
pub fn compute_unrecovered_gaps(total_len: usize, recovered: &[Span]) -> Option<Vec<Span>> {
    let mut gaps = Vec::new();
    let mut cursor = 0usize;
    for &s in recovered {
        if s.start >= s.end || s.end > total_len || s.start < cursor {
            return None;
        }
        if cursor < s.start {
            gaps.push(Span {
                start: cursor,
                end: s.start,
            });
        }
        cursor = s.end;
    }
    if cursor < total_len {
        gaps.push(Span {
            start: cursor,
            end: total_len,
        });
    }
    Some(gaps)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_u00_escape(buf: &[u8], u_pos: usize) -> Option<u8> {
    let tail = buf.get(u_pos..u_pos.checked_add(5)?)?;
    if tail[1] != b'0' || tail[2] != b'0' {
        return None;
    }
    Some((hex_nibble(tail[3])? << 4) | hex_nibble(tail[4])?)
}

fn skip_json_string(buf: &[u8], start: usize) -> (usize, Option<usize>) {
    let mut i = start + 1;
    let mut last_brace = None;
    while i < buf.len() {
        match buf[i] {
            b'\\' => i = (i + 2).min(buf.len()),
            b'{' => {
                last_brace = Some(i);
                i += 1;
            }
            b'"' => return finish_skip_quote(buf, i, last_brace),
            _ => i += 1,
        }
    }
    (i, None)
}

fn finish_skip_quote(buf: &[u8], i: usize, last_brace: Option<usize>) -> (usize, Option<usize>) {
    if is_valid_post_string(buf, i + 1) {
        return (i + 1, None);
    }
    match last_brace {
        Some(brace) => (i, Some(brace)),
        None => (i + 1, None),
    }
}

struct MatchState {
    matched_len: usize,
    ok: bool,
    last_brace: Option<usize>,
}

impl MatchState {
    fn new() -> Self {
        Self {
            matched_len: 0,
            ok: true,
            last_brace: None,
        }
    }

    fn feed_byte(&mut self, b: u8) {
        if REJECTED_BYTES.get(self.matched_len) == Some(&b) {
            self.matched_len += 1;
        } else {
            self.ok = false;
        }
    }

    fn step_escape(&mut self, buf: &[u8], i: usize) -> usize {
        if buf.get(i + 1) == Some(&b'u')
            && let Some(decoded) = decode_u00_escape(buf, i + 1)
        {
            self.feed_byte(decoded);
            return i + 6;
        }
        self.ok = false;
        (i + 2).min(buf.len())
    }

    fn finish_quote(&self, buf: &[u8], i: usize) -> (bool, usize, Option<usize>) {
        let exact = self.ok && self.matched_len == REJECTED_BYTES.len();
        if is_valid_post_string(buf, i + 1) {
            return (exact, i + 1, None);
        }
        match self.last_brace {
            Some(brace) => (false, i, Some(brace)),
            None => (exact, i + 1, None),
        }
    }
}

fn match_json_string(buf: &[u8], start: usize) -> (bool, usize, Option<usize>) {
    let mut i = start + 1;
    let mut st = MatchState::new();
    while i < buf.len() {
        match buf[i] {
            b'\\' => i = st.step_escape(buf, i),
            b'{' => {
                st.last_brace = Some(i);
                st.ok = false;
                i += 1;
            }
            b'"' => return st.finish_quote(buf, i),
            b => {
                st.feed_byte(b);
                i += 1;
            }
        }
    }
    (st.ok, i, None)
}

struct RejectionScan {
    root: usize,
    stack: Vec<u8>,
}

impl RejectionScan {
    fn new(buf: &[u8]) -> Self {
        Self {
            root: skip_ws(buf, 0),
            stack: Vec::new(),
        }
    }

    fn step(&mut self, buf: &[u8], pos: usize) -> (bool, usize) {
        match buf[pos] {
            b'{' => self.on_open_brace(pos),
            b'}' => self.on_close_brace(pos),
            b',' => self.on_comma(pos),
            b':' => self.on_colon(pos),
            b'"' => self.on_quote(buf, pos),
            _ => (false, pos + 1),
        }
    }

    fn on_open_brace(&mut self, pos: usize) -> (bool, usize) {
        let allow = if pos == self.root { F_ALLOW } else { 0 };
        self.stack.push(allow | F_EXPECT_KEY);
        (false, pos + 1)
    }

    fn on_close_brace(&mut self, pos: usize) -> (bool, usize) {
        self.stack.pop();
        if let Some(top) = self.stack.last_mut() {
            *top &= F_ALLOW;
        }
        (false, pos + 1)
    }

    fn on_comma(&mut self, pos: usize) -> (bool, usize) {
        if let Some(top) = self.stack.last_mut() {
            *top = (*top & F_ALLOW) | F_EXPECT_KEY;
        }
        (false, pos + 1)
    }

    fn on_colon(&mut self, pos: usize) -> (bool, usize) {
        if let Some(top) = self.stack.last_mut() {
            *top &= F_ALLOW | F_KEY_SOURCE;
        }
        (false, pos + 1)
    }

    fn on_quote(&mut self, buf: &[u8], pos: usize) -> (bool, usize) {
        let Some(&cur) = self.stack.last() else {
            return self.skip_unstacked_string(buf, pos);
        };
        if (cur & F_EXPECT_KEY) != 0 {
            return self.on_key_string(buf, pos, cur);
        }
        if (cur & F_KEY_SOURCE) != 0 && (cur & F_EXPECT_COLON) == 0 {
            return self.on_source_value(buf, pos, cur);
        }
        self.on_other_value(buf, pos, cur)
    }

    fn skip_unstacked_string(&mut self, buf: &[u8], pos: usize) -> (bool, usize) {
        let (next, torn) = skip_json_string(buf, pos);
        if torn.is_some() {
            self.stack.push(F_EXPECT_KEY);
        }
        (false, next)
    }

    fn on_key_string(&mut self, buf: &[u8], pos: usize, cur: u8) -> (bool, usize) {
        let (next, torn) = skip_json_string(buf, pos);
        if torn.is_some() {
            self.stack.push(F_EXPECT_KEY);
            return (false, next);
        }
        let content = key_content(buf, pos, next);
        let next_flags = classify_key_flags(cur, content);
        if let Some(top) = self.stack.last_mut() {
            *top = next_flags;
        }
        (false, next)
    }

    fn on_source_value(&mut self, buf: &[u8], pos: usize, cur: u8) -> (bool, usize) {
        let (matched, next, torn) = match_json_string(buf, pos);
        if matched {
            return (true, next);
        }
        self.finish_value_string(cur, torn);
        (false, next)
    }

    fn on_other_value(&mut self, buf: &[u8], pos: usize, cur: u8) -> (bool, usize) {
        let (next, torn) = skip_json_string(buf, pos);
        self.finish_value_string(cur, torn);
        (false, next)
    }

    fn finish_value_string(&mut self, cur: u8, torn: Option<usize>) {
        if torn.is_some() {
            self.stack.push(F_EXPECT_KEY);
        } else if let Some(top) = self.stack.last_mut() {
            *top = cur & F_ALLOW;
        }
    }
}

fn key_content(buf: &[u8], pos: usize, next: usize) -> &[u8] {
    let start = pos + 1;
    let end = next.saturating_sub(1).max(start);
    &buf[start..end]
}

fn classify_key_flags(cur: u8, content: &[u8]) -> u8 {
    if content == RECEIVED_MS_KEY {
        F_ALLOW | F_EXPECT_COLON
    } else if (cur & F_ALLOW) != 0 && content == SOURCE_KEY {
        F_ALLOW | F_KEY_SOURCE | F_EXPECT_COLON
    } else {
        (cur & F_ALLOW) | F_EXPECT_COLON
    }
}

/// Single-pass `O(N)` scanner returning `true` iff `buf` contains any top-level (or
/// `received_ms`-bearing) `"source":"session-rejected"` (or EOF-truncated prefix) feature.
pub fn has_rejection_fragment(buf: &[u8]) -> bool {
    let mut scanner = RejectionScan::new(buf);
    let mut pos = 0usize;
    while pos < buf.len() {
        let (found, next) = scanner.step(buf, pos);
        if found {
            return true;
        }
        pos = next;
    }
    false
}

/// Verified repair verdict enforcing the zero-loss `BlockedRejectionFragment` invariant.
pub fn decide_repair_verdict(facts: RepairDecisionFacts) -> RepairVerdict {
    if !facts.has_corrupt_fragments {
        return RepairVerdict::CleanNoOp;
    }
    if facts.any_unrecovered_has_rejection_fragment
        && !facts.has_rejection_flag
        && !facts.has_recovered_hook_rejection
    {
        return RepairVerdict::BlockedRejectionFragment;
    }
    RepairVerdict::CommitRepair
}

/// Deduplicates repeated blocked quarantine snapshots by content hash.
pub fn decide_blocked_quarantine_action(
    existing_same_hash_quarantine: bool,
) -> BlockedQuarantineAction {
    if existing_same_hash_quarantine {
        BlockedQuarantineAction::ReuseExisting
    } else {
        BlockedQuarantineAction::WriteOnce
    }
}
