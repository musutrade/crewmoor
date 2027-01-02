use crate::Result;
use serde_json::Value;

#[derive(Debug)]
pub struct NativeFailure {
    pub code: String,
    pub message: String,
}
impl NativeFailure {
    pub fn decode(value: &Value) -> Self {
        let code = value
            .pointer("/error/kind")
            .or_else(|| value.pointer("/error/code"));
        Self {
            code: code.and_then(Value::as_str).unwrap_or("unknown").into(),
            message: value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("unstructured native error")
                .into(),
        }
    }
    /// Decode structured JSON stderr, or preserve truncated raw text diagnostics.
    pub fn decode_stderr(stderr: &[u8]) -> Self {
        if let Ok(value) = serde_json::from_slice::<Value>(stderr)
            && value.get("error").is_some()
        {
            return Self::decode(&value);
        }
        Self {
            code: "unknown".into(),
            message: truncate_stderr(stderr, 512),
        }
    }
}
fn truncate_stderr(stderr: &[u8], max_bytes: usize) -> String {
    let raw = String::from_utf8_lossy(stderr);
    let cleaned = sanitize_stderr(raw.trim());
    if cleaned.is_empty() {
        return "unstructured native error".into();
    }
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let end = floor_char_boundary(&cleaned, max_bytes);
    format!("{}...", &cleaned[..end])
}
fn sanitize_stderr(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}
fn floor_char_boundary(text: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}
impl std::fmt::Display for NativeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("native {}: {}", self.code, self.message))
    }
}
impl std::error::Error for NativeFailure {}
pub fn code<'a>(error: &'a (dyn std::error::Error + 'static)) -> &'a str {
    error
        .downcast_ref::<NativeFailure>()
        .map(|e| e.code.as_str())
        .unwrap_or("unknown")
}
pub fn require_absent(result: Result<Value>) -> Result<()> {
    match result {
        Ok(_) => Err("native target still exists after removal".into()),
        Err(error) if missing(error.as_ref()) => Ok(()),
        Err(error) => Err(error),
    }
}
fn missing(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<NativeFailure>().is_some_and(|error| {
        matches!(
            error.code.as_str(),
            "not_found" | "pane_not_found" | "terminal_not_found" | "terminal_handle_stale"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_stderr_preserves_structured_json_and_truncates_plain_text_diagnostics() {
        let structured = NativeFailure::decode_stderr(
            br#"{"error":{"kind":"not_found","message":"pane gone"}}"#,
        );
        assert_eq!(structured.code, "not_found");
        assert_eq!(structured.message, "pane gone");

        let plain = NativeFailure::decode_stderr(b"hc: connection refused\non socket\n");
        assert_eq!(plain.code, "unknown");
        assert_eq!(plain.message, "hc: connection refused on socket");

        let empty = NativeFailure::decode_stderr(b"  \n\t ");
        assert_eq!(empty.message, "unstructured native error");

        let long = "错".repeat(300);
        let truncated = NativeFailure::decode_stderr(long.as_bytes());
        assert!(truncated.message.ends_with("..."));
        assert!(truncated.message.len() <= 515);
    }
}
