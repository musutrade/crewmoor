//! Decode a Bash AST ANSI-C quoted word via the verified `policy_kernel`.
use crate::Result;

pub(super) fn decode(source: &str) -> Result<String> {
    let bytes = crate::authority::decode_ansi_c(source.as_bytes())?.map_err(|err| err.message())?;
    String::from_utf8(bytes).map_err(|_| "non-UTF8 ANSI-C byte escape is unsupported".into())
}
