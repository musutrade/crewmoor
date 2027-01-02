//! Static peer/binding authorization whitelist, pure-Rust HMAC-SHA256, and constant-time verify.

use super::{RemoteIntakeRequest, address::validate_host_id};
use crate::{
    Result,
    authority::sha256::{Sha256, to_lower_hex},
    config::{self, CURRENT_SCHEMA_VERSION},
    feedback::model,
    fs_util, message,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_POLICY_BYTES: u64 = 1_048_576;
const MAX_SECRET_BYTES: u64 = 4096;

/// Static receiver-side authorization policy loaded by `crewmoor receive --config POLICY`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivePolicy {
    pub schema_version: u32,
    pub host_id: String,
    pub peers: Vec<AuthorizedPeer>,
}

/// One statically pre-registered authorized remote peer/binding entry.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizedPeer {
    pub binding_id: String,
    pub sender_host_id: String,
    pub sender_role: String,
    pub target_host_id: String,
    pub target_role: String,
    pub target_binding: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_target_session_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sender_session_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret_file: Option<PathBuf>,
}

impl ReceivePolicy {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported receive policy schema_version {} (expected {CURRENT_SCHEMA_VERSION})",
                self.schema_version
            )
            .into());
        }
        validate_host_id(&self.host_id)?;
        for peer in &self.peers {
            peer.validate(&self.host_id)?;
        }
        Ok(())
    }
}

impl AuthorizedPeer {
    pub fn validate(&self, policy_host_id: &str) -> Result<()> {
        self.validate_sender_and_binding()?;
        self.validate_target(policy_host_id)?;
        self.validate_optional_fields()
    }

    fn validate_sender_and_binding(&self) -> Result<()> {
        model::identifier(&self.binding_id)?;
        validate_host_id(&self.sender_host_id)?;
        config::name(&self.sender_role)
    }

    fn validate_target(&self, policy_host_id: &str) -> Result<()> {
        validate_host_id(&self.target_host_id)?;
        config::name(&self.target_role)?;
        if self.target_host_id != policy_host_id {
            return Err("authorized peer target_host_id must match policy host_id".into());
        }
        config::absolute(&self.target_binding)
    }

    fn validate_optional_fields(&self) -> Result<()> {
        if let Some(ref s) = self.expected_target_session_ref {
            model::identifier(s)?;
        }
        if let Some(ref s) = self.expected_sender_session_ref {
            model::identifier(s)?;
        }
        validate_secret_source(
            self.auth_secret.as_deref(),
            self.auth_secret_file.as_deref(),
        )
    }

    pub fn load_secret(&self) -> Result<Option<Vec<u8>>> {
        resolve_secret(
            self.auth_secret.as_deref(),
            self.auth_secret_file.as_deref(),
        )
    }
}

/// Load and validate a `ReceivePolicy` strictly read-only (nofollow regular file, bounded size).
pub fn load_receive_policy(path: &Path) -> Result<ReceivePolicy> {
    let file = fs_util::open_regular_nofollow(path)?;
    let bytes = fs_util::read_bounded(file, MAX_POLICY_BYTES, "receive policy")?;
    let policy: ReceivePolicy = serde_json::from_slice(&bytes)?;
    policy.validate()?;
    Ok(policy)
}

/// Validate static auth secret configuration (at most one of inline secret or secret file).
pub fn validate_secret_source(inline: Option<&str>, file: Option<&Path>) -> Result<()> {
    if inline.is_some() && file.is_some() {
        return Err("specify either auth_secret or auth_secret_file, not both".into());
    }
    validate_opt_inline_secret(inline)?;
    validate_opt_secret_file(file)
}

fn validate_opt_inline_secret(inline: Option<&str>) -> Result<()> {
    if inline.is_some_and(|raw| raw.trim().is_empty()) {
        return Err("auth_secret must not be empty".into());
    }
    Ok(())
}

fn validate_opt_secret_file(file: Option<&Path>) -> Result<()> {
    match file {
        Some(path) => config::absolute(path),
        None => Ok(()),
    }
}

/// Load the static pre-shared secret bytes if configured.
pub fn resolve_secret(inline: Option<&str>, file: Option<&Path>) -> Result<Option<Vec<u8>>> {
    validate_secret_source(inline, file)?;
    if let Some(raw) = inline {
        return Ok(Some(raw.as_bytes().to_vec()));
    }
    let Some(path) = file else {
        return Ok(None);
    };
    let opened = fs_util::open_regular_nofollow(path)?;
    let raw = fs_util::read_bounded(opened, MAX_SECRET_BYTES, "auth secret file")?;
    let trimmed = trim_line_endings(&raw);
    if trimmed.is_empty() {
        return Err("auth_secret_file is empty".into());
    }
    Ok(Some(trimmed.to_vec()))
}

fn trim_line_endings(mut bytes: &[u8]) -> &[u8] {
    while let Some((&last, rest)) = bytes.split_last() {
        if last == b'\n' || last == b'\r' {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Pure-Rust RFC 2104 HMAC-SHA256 returning lowercase 64-char hex digest.
pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    let block_key = normalize_hmac_key(key);
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= block_key[i];
        opad[i] ^= block_key[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    to_lower_hex(&outer.finalize())
}

fn normalize_hmac_key(key: &[u8]) -> [u8; 64] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let mut hasher = Sha256::new();
        hasher.update(key);
        block[..32].copy_from_slice(&hasher.finalize());
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    block
}

/// Constant-time byte-slice equality (safe for fixed-length hex digests).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Compute canonical HMAC-SHA256 over all security-critical fields of [`RemoteIntakeRequest`].
pub fn compute_intake_mac(secret: &[u8], req: &RemoteIntakeRequest) -> Result<String> {
    let canonical = serde_json::json!({
        "domain": "crewmoor-remote-intake-v1",
        "schema_version": req.schema_version,
        "binding_id": req.binding_id,
        "team": req.team,
        "sender": req.sender,
        "target": req.target,
        "expected_session_ref": req.expected_session_ref,
        "message_id": req.message.id,
        "message_from": req.message.from,
        "message_to": req.message.to,
        "message_from_host": req.message.from_host,
        "message_to_host": req.message.to_host,
        "message_from_session_ref": req.message.from_session_ref,
        "message_to_session_ref": req.message.to_session_ref,
        "message_reply_to": req.message.reply_to,
        "reply_by": req.message.reply_by,
        "sla_hint": req.message.sla_hint,
        "payload_sha256": req.payload_sha256,
    });
    let bytes = serde_json::to_vec(&canonical)?;
    Ok(hmac_sha256_hex(secret, &bytes))
}

/// Fail-closed pre-touch authorization, binding match, digest, and HMAC verification.
pub fn verify_intake_authorization<'a>(
    policy: &'a ReceivePolicy,
    req: &RemoteIntakeRequest,
) -> std::result::Result<&'a AuthorizedPeer, (&'static str, String)> {
    validate_request_envelope(policy, req)?;
    let peer = find_authorized_peer(policy, req)?;
    verify_payload_digest(req)?;
    verify_peer_mac(peer, req)?;
    verify_pinned_sender_session(peer, req)?;
    Ok(peer)
}

fn validate_request_envelope(
    policy: &ReceivePolicy,
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    if req.schema_version != CURRENT_SCHEMA_VERSION {
        return Err((
            "message_invalid",
            format!("unsupported intake schema_version {}", req.schema_version),
        ));
    }
    req.validate_structure()
        .map_err(|e| ("message_invalid", e.to_string()))?;
    if req.target.host_id != policy.host_id {
        return Err((
            "binding_mismatch",
            format!(
                "target host_id {} does not match local host {}",
                req.target.host_id, policy.host_id
            ),
        ));
    }
    verify_message_address_consistency(req)
}

fn verify_message_address_consistency(
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    if req.message.from != req.sender.role || req.message.to != req.target.role {
        return Err((
            "binding_mismatch",
            "message from/to roles disagree with intake sender/target addresses".into(),
        ));
    }
    if req
        .message
        .from_host
        .as_deref()
        .is_some_and(|h| h != req.sender.host_id)
        || req
            .message
            .to_host
            .as_deref()
            .is_some_and(|h| h != req.target.host_id)
    {
        return Err((
            "binding_mismatch",
            "message from_host/to_host disagree with intake sender/target host_id".into(),
        ));
    }
    verify_message_session_consistency(req)
}

fn verify_message_session_consistency(
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    if let Some(msg_from_sess) = req.message.from_session_ref.as_deref()
        && req.sender.session_ref.as_deref() != Some(msg_from_sess)
    {
        return Err((
            "binding_mismatch",
            "message from_session_ref disagrees with intake sender.session_ref".into(),
        ));
    }
    if let Some(msg_to_sess) = req.message.to_session_ref.as_deref() {
        let expected = req
            .expected_session_ref
            .as_deref()
            .or(req.target.session_ref.as_deref());
        if expected != Some(msg_to_sess) {
            return Err((
                "binding_mismatch",
                "message to_session_ref disagrees with intake target/expected session_ref".into(),
            ));
        }
    }
    Ok(())
}

fn find_authorized_peer<'a>(
    policy: &'a ReceivePolicy,
    req: &RemoteIntakeRequest,
) -> std::result::Result<&'a AuthorizedPeer, (&'static str, String)> {
    let sender_known = policy
        .peers
        .iter()
        .any(|p| p.sender_host_id == req.sender.host_id && p.sender_role == req.sender.role);
    if !sender_known {
        return Err((
            "unauthorized_sender",
            format!("sender {} is not authorized", req.sender.display_short()),
        ));
    }
    policy
        .peers
        .iter()
        .find(|p| peer_matches_request(p, req))
        .ok_or_else(|| {
            (
                "binding_mismatch",
                format!(
                    "binding/target mismatch for sender {} -> {} (binding_id={})",
                    req.sender.display_short(),
                    req.target.display_short(),
                    req.binding_id
                ),
            )
        })
}

fn peer_matches_request(peer: &AuthorizedPeer, req: &RemoteIntakeRequest) -> bool {
    peer.sender_host_id == req.sender.host_id
        && peer.sender_role == req.sender.role
        && peer.target_host_id == req.target.host_id
        && peer.target_role == req.target.role
        && peer.binding_id == req.binding_id
}

fn verify_payload_digest(
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    let computed = message::payload_sha256(&req.message).map_err(|e| {
        (
            "message_invalid",
            format!("failed computing payload digest: {e}"),
        )
    })?;
    if !ct_eq(computed.as_bytes(), req.payload_sha256.as_bytes()) {
        return Err((
            "payload_tampered",
            "payload_sha256 does not match message payload digest".into(),
        ));
    }
    Ok(())
}

fn verify_peer_mac(
    peer: &AuthorizedPeer,
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    let secret = peer
        .load_secret()
        .map_err(|e| ("auth_failed", format!("failed loading auth secret: {e}")))?;
    match (secret, req.auth_mac.as_deref()) {
        (Some(key), Some(provided)) => check_mac_equal(&key, provided, req),
        (Some(_), None) => Err(("auth_failed", "missing required auth_mac".into())),
        (None, Some(_)) => Err((
            "auth_failed",
            "unexpected auth_mac provided for peer without configured auth secret".into(),
        )),
        (None, None) => Ok(()),
    }
}

fn check_mac_equal(
    key: &[u8],
    provided: &str,
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    let expected = compute_intake_mac(key, req)
        .map_err(|e| ("auth_failed", format!("failed computing intake MAC: {e}")))?;
    if !ct_eq(expected.as_bytes(), provided.as_bytes()) {
        return Err(("auth_failed", "auth_mac verification failed".into()));
    }
    Ok(())
}

fn verify_pinned_sender_session(
    peer: &AuthorizedPeer,
    req: &RemoteIntakeRequest,
) -> std::result::Result<(), (&'static str, String)> {
    let Some(expected) = peer.expected_sender_session_ref.as_deref() else {
        return Ok(());
    };
    if req.sender.session_ref.as_deref() != Some(expected) {
        return Err((
            "session_changed",
            format!("sender session_ref does not match pinned {expected}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_vectors_and_ct_eq() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            mac,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Long key (> 64 bytes) hashes key first per RFC 2104.
        let long_key = vec![0xaa; 131];
        let mac_long = hmac_sha256_hex(
            &long_key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            mac_long,
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn resolve_secret_handles_inline_file_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let secret_file = dir.path().join("secret.key");
        std::fs::write(&secret_file, b"top-secret-key\r\n").unwrap();
        assert_eq!(
            resolve_secret(None, Some(&secret_file)).unwrap().unwrap(),
            b"top-secret-key"
        );
        assert_eq!(
            resolve_secret(Some("inline"), None).unwrap().unwrap(),
            b"inline"
        );
        assert!(resolve_secret(None, None).unwrap().is_none());
        assert!(resolve_secret(Some("a"), Some(&secret_file)).is_err());
        assert!(resolve_secret(Some("   "), None).is_err());

        let empty_file = dir.path().join("empty.key");
        std::fs::write(&empty_file, b"\n").unwrap();
        assert!(resolve_secret(None, Some(&empty_file)).is_err());
    }
}
