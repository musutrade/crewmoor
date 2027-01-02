//! Logical addressing `(host_id, role, session_ref)` for cross-host and heterogeneous routing.

use crate::{Result, config, feedback::model};
use serde::{Deserialize, Serialize};

const MAX_HOST_ID_LEN: usize = 64;

/// Platform-agnostic logical endpoint address uniquely identifying one role instance on one Host.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogicalAddress {
    pub host_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
}

impl LogicalAddress {
    pub fn validate(&self) -> Result<()> {
        validate_host_id(&self.host_id)?;
        config::name(&self.role)?;
        if let Some(session) = &self.session_ref {
            model::identifier(session)?;
        }
        Ok(())
    }

    pub fn display_short(&self) -> String {
        format!("{}/{}", self.host_id, self.role)
    }

    pub fn display_full(&self) -> String {
        match &self.session_ref {
            Some(session) => format!("{}/{}@{session}", self.host_id, self.role),
            None => self.display_short(),
        }
    }

    pub fn same_role_endpoint(&self, other: &Self) -> bool {
        self.host_id == other.host_id && self.role == other.role
    }
}

/// Validates a logical `host_id`: 1..=64 ASCII `[a-z0-9._-]`, never starting/ending with `-` or `.`.
pub fn validate_host_id(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > MAX_HOST_ID_LEN {
        return Err("host_id must have 1..=64 ASCII characters".into());
    }
    check_host_id_boundaries(value)?;
    if !value.bytes().all(is_host_id_byte) {
        return Err("host_id must contain only lowercase ASCII letters, digits, ., _, or -".into());
    }
    Ok(())
}

fn check_host_id_boundaries(value: &str) -> Result<()> {
    if value.starts_with(['-', '.']) || value.ends_with(['-', '.']) || value.contains("..") {
        return Err("host_id must not start/end with - or . or contain ..".into());
    }
    Ok(())
}

fn is_host_id_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
}

/// Format an optional `(host_id, role)` pair consistently across receipts, queries, and traces.
pub fn format_endpoint(host_id: Option<&str>, role: &str) -> String {
    match host_id {
        Some(host) => format!("{host}/{role}"),
        None => role.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_address_validates_and_formats_distinct_hosts_with_same_role() {
        let a = LogicalAddress {
            host_id: "host-a.local".into(),
            role: "worker".into(),
            session_ref: Some("sess-a1".into()),
        };
        let b = LogicalAddress {
            host_id: "host-b_01".into(),
            role: "worker".into(),
            session_ref: None,
        };
        a.validate().unwrap();
        b.validate().unwrap();
        assert!(!a.same_role_endpoint(&b));
        assert_eq!(a.display_short(), "host-a.local/worker");
        assert_eq!(a.display_full(), "host-a.local/worker@sess-a1");
        assert_eq!(b.display_full(), "host-b_01/worker");
        assert_eq!(format_endpoint(Some("host-a"), "worker"), "host-a/worker");
        assert_eq!(format_endpoint(None, "worker"), "worker");
    }

    #[test]
    fn validate_host_id_rejects_invalid_shapes() {
        for bad in [
            "",
            "-bad",
            "bad-",
            ".bad",
            "bad.",
            "a..b",
            "BadUpper",
            "host/a",
            "host a",
            &"a".repeat(65),
        ] {
            assert!(validate_host_id(bad).is_err(), "should reject {bad:?}");
        }
        let bad_addr = LogicalAddress {
            host_id: "host-a".into(),
            role: "worker".into(),
            session_ref: Some("bad\nsess".into()),
        };
        assert!(bad_addr.validate().is_err());
    }
}
