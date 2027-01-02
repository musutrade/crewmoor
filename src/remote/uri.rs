//! Static, hardened `EndpointUri` (`file://` and `ssh://`) without any plugin framework.
//!
//! Strictly rejects option injection (leading `-`), control characters, whitespace, NUL bytes,
//! shell metacharacters, and path traversal (`..`).

use crate::Result;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, path::PathBuf, str::FromStr};

const MAX_URI_LEN: usize = 1024;
const MAX_USER_LEN: usize = 64;
const MAX_HOST_LEN: usize = 253;
const DEFAULT_REMOTE_BIN: &str = "crewmoor";

/// Supported static endpoint descriptors for cross-host / heterogeneous message delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointUri {
    /// Same-machine zero-overhead local path (also supports same-machine heterogeneous handoff).
    File { path: PathBuf },
    /// Zero-daemon single-shot SSH invocation of remote `crewmoor receive`.
    Ssh {
        user: Option<String>,
        host: String,
        port: Option<u16>,
        remote_config: String,
        remote_bin: Option<String>,
    },
}

impl EndpointUri {
    /// Validate this endpoint descriptor against injection and malformed path rules.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::File { path } => validate_file_path(path),
            Self::Ssh {
                user,
                host,
                port,
                remote_config,
                remote_bin,
            } => validate_ssh_parts(
                user.as_deref(),
                host,
                *port,
                remote_config,
                remote_bin.as_deref(),
            ),
        }
    }

    /// Build hardened `ssh` argv (`-o BatchMode=yes`, `--`, POSIX-quoted remote receive command).
    pub fn ssh_argv(&self, connect_timeout_secs: u64) -> Result<Vec<String>> {
        let Self::Ssh {
            user,
            host,
            port,
            remote_config,
            remote_bin,
        } = self
        else {
            return Err("ssh_argv requires an ssh:// endpoint".into());
        };
        self.validate()?;
        let timeout_secs = connect_timeout_secs.clamp(1, 60);
        let mut args = vec![
            "-T".into(),
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ClearAllForwardings=yes".into(),
            "-o".into(),
            "ControlMaster=no".into(),
            "-o".into(),
            "ControlPersist=no".into(),
            "-o".into(),
            format!("ConnectTimeout={timeout_secs}"),
            "-o".into(),
            "ServerAliveInterval=5".into(),
            "-o".into(),
            "ServerAliveCountMax=2".into(),
        ];
        if let Some(p) = port {
            args.push("-p".into());
            args.push(p.to_string());
        }
        args.push("--".into());
        args.push(format_ssh_destination(user.as_deref(), host));
        args.push(build_remote_receive_command(
            remote_bin.as_deref().unwrap_or(DEFAULT_REMOTE_BIN),
            remote_config,
        ));
        Ok(args)
    }
}

fn format_ssh_destination(user: Option<&str>, host: &str) -> String {
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    match user {
        Some(u) => format!("{u}@{bare_host}"),
        None => bare_host.to_owned(),
    }
}

fn build_remote_receive_command(remote_bin: &str, remote_config: &str) -> String {
    format!(
        "{} receive --config {}",
        posix_quote(remote_bin),
        posix_quote(remote_config)
    )
}

/// POSIX single-quote escaping (`'` -> `'\''`) providing defense in depth on remote shell argv.
pub fn posix_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

impl fmt::Display for EndpointUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { path } => f.write_str(&format!("file://{}", path.display())),
            Self::Ssh {
                user,
                host,
                port,
                remote_config,
                remote_bin,
            } => fmt_ssh_uri(
                f,
                user.as_deref(),
                host,
                *port,
                remote_config,
                remote_bin.as_deref(),
            ),
        }
    }
}

fn fmt_ssh_uri(
    f: &mut fmt::Formatter<'_>,
    user: Option<&str>,
    host: &str,
    port: Option<u16>,
    remote_config: &str,
    remote_bin: Option<&str>,
) -> fmt::Result {
    f.write_str("ssh://")?;
    fmt_ssh_authority(f, user, host, port)?;
    fmt_ssh_path_query(f, remote_config, remote_bin)
}

fn fmt_ssh_authority(
    f: &mut fmt::Formatter<'_>,
    user: Option<&str>,
    host: &str,
    port: Option<u16>,
) -> fmt::Result {
    if let Some(u) = user {
        f.write_str(&format!("{u}@"))?;
    }
    f.write_str(host)?;
    if let Some(p) = port {
        f.write_str(&format!(":{p}"))?;
    }
    Ok(())
}

fn fmt_ssh_path_query(
    f: &mut fmt::Formatter<'_>,
    remote_config: &str,
    remote_bin: Option<&str>,
) -> fmt::Result {
    f.write_str(remote_config)?;
    if let Some(bin) = remote_bin {
        f.write_str(&format!("?bin={bin}"))?;
    }
    Ok(())
}

impl FromStr for EndpointUri {
    type Err = Box<dyn std::error::Error>;

    fn from_str(raw: &str) -> Result<Self> {
        check_raw_uri(raw)?;
        if let Some(rest) = raw.strip_prefix("file://") {
            return parse_file_uri(rest);
        }
        if let Some(rest) = raw.strip_prefix("ssh://") {
            return parse_ssh_uri(rest);
        }
        Err("unsupported endpoint URI scheme (supported: file://, ssh://)".into())
    }
}

impl Serialize for EndpointUri {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for EndpointUri {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

fn check_raw_uri(raw: &str) -> Result<()> {
    if raw.is_empty() || raw.len() > MAX_URI_LEN {
        return Err("endpoint URI must be 1..=1024 bytes".into());
    }
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '#')
    {
        return Err(
            "endpoint URI must not contain control characters, whitespace, or fragments".into(),
        );
    }
    Ok(())
}

fn parse_file_uri(rest: &str) -> Result<EndpointUri> {
    if !rest.starts_with('/') || rest.contains('?') {
        return Err("file:// endpoint must specify an absolute path without query".into());
    }
    let path = PathBuf::from(rest);
    validate_file_path(&path)?;
    Ok(EndpointUri::File { path })
}

fn validate_file_path(path: &std::path::Path) -> Result<()> {
    let text = path
        .to_str()
        .ok_or("file:// endpoint path must be valid UTF-8")?;
    if !path.is_absolute() || text.len() < 2 {
        return Err("file:// endpoint path must be absolute and non-root".into());
    }
    if text.chars().any(|c| c.is_control() || c == '\0') {
        return Err("file:// endpoint path must not contain control characters".into());
    }
    if path_has_parent_segment(text) {
        return Err("file:// endpoint path must not contain '..' segments".into());
    }
    Ok(())
}

fn parse_ssh_uri(rest: &str) -> Result<EndpointUri> {
    let slash = rest
        .find('/')
        .ok_or("ssh:// endpoint must include an absolute remote config path")?;
    let authority = &rest[..slash];
    let path_and_query = &rest[slash..];
    let (user, host, port) = parse_ssh_authority(authority)?;
    let (remote_config, remote_bin) = parse_ssh_path_query(path_and_query)?;
    validate_ssh_parts(
        user.as_deref(),
        &host,
        port,
        &remote_config,
        remote_bin.as_deref(),
    )?;
    Ok(EndpointUri::Ssh {
        user,
        host,
        port,
        remote_config,
        remote_bin,
    })
}

fn parse_ssh_authority(authority: &str) -> Result<(Option<String>, String, Option<u16>)> {
    if authority.is_empty() {
        return Err("ssh:// endpoint missing host".into());
    }
    let (user, host_port) = split_user(authority)?;
    let (host, port) = split_host_port(host_port)?;
    Ok((user, host, port))
}

fn split_user(authority: &str) -> Result<(Option<String>, &str)> {
    match authority.split_once('@') {
        Some((user, rest)) => {
            if rest.contains('@') {
                return Err("ssh:// endpoint authority contains multiple '@' characters".into());
            }
            Ok((Some(user.to_owned()), rest))
        }
        None => Ok((None, authority)),
    }
}

fn split_host_port(host_port: &str) -> Result<(String, Option<u16>)> {
    if let Some(rest) = host_port.strip_prefix('[') {
        return split_ipv6_port(rest);
    }
    match host_port.rsplit_once(':') {
        Some((host, raw_port)) => Ok((host.to_owned(), Some(parse_port(raw_port)?))),
        None => Ok((host_port.to_owned(), None)),
    }
}

fn split_ipv6_port(after_bracket: &str) -> Result<(String, Option<u16>)> {
    let (addr, tail) = after_bracket
        .split_once(']')
        .ok_or("ssh:// endpoint has unclosed IPv6 bracket")?;
    let bracketed = format!("[{addr}]");
    if tail.is_empty() {
        return Ok((bracketed, None));
    }
    let raw_port = tail
        .strip_prefix(':')
        .ok_or("ssh:// endpoint has unexpected characters after IPv6 host")?;
    Ok((bracketed, Some(parse_port(raw_port)?)))
}

fn parse_port(raw: &str) -> Result<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err("ssh:// endpoint port must be a positive integer".into());
    }
    let port: u16 = raw
        .parse()
        .map_err(|_| "ssh:// endpoint port out of range (1..=65535)")?;
    if port == 0 {
        return Err("ssh:// endpoint port must be >= 1".into());
    }
    Ok(port)
}

fn parse_ssh_path_query(path_and_query: &str) -> Result<(String, Option<String>)> {
    let Some((path, query)) = path_and_query.split_once('?') else {
        return Ok((path_and_query.to_owned(), None));
    };
    let bin = parse_bin_query(query)?;
    Ok((path.to_owned(), Some(bin)))
}

fn parse_bin_query(query: &str) -> Result<String> {
    if query.contains(['?', '&']) {
        return Err("ssh:// endpoint supports only optional ?bin=<path> query".into());
    }
    let bin = query
        .strip_prefix("bin=")
        .ok_or("ssh:// endpoint query supports only ?bin=<path>")?;
    Ok(bin.to_owned())
}

fn validate_ssh_parts(
    user: Option<&str>,
    host: &str,
    port: Option<u16>,
    remote_config: &str,
    remote_bin: Option<&str>,
) -> Result<()> {
    validate_ssh_endpoint_auth(user, host, port)?;
    validate_remote_path(remote_config, "remote config path")?;
    if let Some(bin) = remote_bin {
        validate_remote_bin(bin)?;
    }
    Ok(())
}

fn validate_ssh_endpoint_auth(user: Option<&str>, host: &str, port: Option<u16>) -> Result<()> {
    if let Some(u) = user {
        validate_ssh_user(u)?;
    }
    validate_ssh_host(host)?;
    if port == Some(0) {
        return Err("ssh:// endpoint port must be >= 1".into());
    }
    Ok(())
}

fn validate_ssh_user(user: &str) -> Result<()> {
    if user.is_empty() || user.len() > MAX_USER_LEN || user.starts_with('-') {
        return Err(
            "ssh:// user must be 1..=64 safe characters and must not start with '-'".into(),
        );
    }
    if !user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("ssh:// user contains disallowed characters".into());
    }
    Ok(())
}

fn validate_ssh_host(host: &str) -> Result<()> {
    if host.is_empty() || host.len() > MAX_HOST_LEN || host.starts_with('-') {
        return Err(
            "ssh:// host must be 1..=253 safe characters and must not start with '-'".into(),
        );
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return validate_ipv6_literal(inner);
    }
    validate_dns_or_ipv4(host)
}

fn validate_ipv6_literal(inner: &str) -> Result<()> {
    if inner.is_empty()
        || !inner.contains(':')
        || !inner.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
    {
        return Err("ssh:// IPv6 host literal is invalid".into());
    }
    Ok(())
}

fn validate_dns_or_ipv4(host: &str) -> Result<()> {
    if host.starts_with('.') || host.ends_with(['-', '.']) || host.contains("..") {
        return Err("ssh:// host format is invalid".into());
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err("ssh:// host contains disallowed characters".into());
    }
    Ok(())
}

fn validate_remote_path(path: &str, label: &str) -> Result<()> {
    if !path.starts_with('/') || path.len() < 2 || path_has_parent_segment(path) {
        return Err(format!("ssh:// {label} must be an absolute path without '..'").into());
    }
    if !path.bytes().all(is_safe_remote_path_byte) {
        return Err(format!("ssh:// {label} contains disallowed characters").into());
    }
    Ok(())
}

fn validate_remote_bin(bin: &str) -> Result<()> {
    if bin.is_empty() || bin == "." || bin.starts_with('-') || path_has_parent_segment(bin) {
        return Err("ssh:// bin must be a safe binary name or absolute path".into());
    }
    if bin.contains('/') && !bin.starts_with('/') {
        return Err("ssh:// bin with '/' must be an absolute path".into());
    }
    if !bin.bytes().all(is_safe_remote_path_byte) {
        return Err("ssh:// bin contains disallowed characters".into());
    }
    Ok(())
}

fn is_safe_remote_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-' | b'+' | b'@')
}

fn path_has_parent_segment(path: &str) -> bool {
    path.split('/').any(|seg| seg == "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_roundtrips_and_builds_hardened_ssh_argv() {
        let file_ep: EndpointUri = "file:///var/crewmoor/receive.json".parse().unwrap();
        assert_eq!(file_ep.to_string(), "file:///var/crewmoor/receive.json");
        assert!(file_ep.ssh_argv(10).is_err());

        let ssh_ep: EndpointUri =
            "ssh://ops@build-b.example.net:2222/srv/crewmoor/receive.json?bin=/usr/local/bin/crewmoor"
                .parse()
                .unwrap();
        assert_eq!(
            ssh_ep.to_string(),
            "ssh://ops@build-b.example.net:2222/srv/crewmoor/receive.json?bin=/usr/local/bin/crewmoor"
        );
        let argv = ssh_ep.ssh_argv(8).unwrap();
        assert!(argv.iter().any(|a| a == "-T"));
        assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(
            argv.windows(2)
                .any(|w| w == ["-o", "ClearAllForwardings=yes"])
        );
        assert!(argv.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
        assert!(argv.windows(2).any(|w| w == ["-o", "ControlPersist=no"]));
        assert!(argv.windows(2).any(|w| w == ["-p", "2222"]));
        let sep = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(argv[sep + 1], "ops@build-b.example.net");
        assert_eq!(
            argv[sep + 2],
            "'/usr/local/bin/crewmoor' receive --config '/srv/crewmoor/receive.json'"
        );

        let v6: EndpointUri = "ssh://[::1]/srv/receive.json".parse().unwrap();
        assert_eq!(v6.to_string(), "ssh://[::1]/srv/receive.json");
        let v6_argv = v6.ssh_argv(5).unwrap();
        let sep6 = v6_argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(v6_argv[sep6 + 1], "::1");
        assert_eq!(posix_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn rejects_option_injection_shell_metachars_traversal_and_bad_schemes() {
        for bad in [
            "",
            "http://example.com/a",
            "file://relative/path.json",
            "file:///a/../b.json",
            "file:///a/b?x=1",
            "ssh://-oProxyCommand=evil/srv/r.json",
            "ssh://-baduser@host/srv/r.json",
            "ssh://user@host/srv/r.json;rm -rf /",
            "ssh://user@host/srv/$(id)/r.json",
            "ssh://user@host/srv/../r.json",
            "ssh://user@host:0/srv/r.json",
            "ssh://user@host:abc/srv/r.json",
            "ssh://user@host/srv/r.json?bin=-evil",
            "ssh://user@host/srv/r.json?bin=.",
            "ssh://user@host/srv/r.json?bin=rel/crewmoor",
            "ssh://user@host/srv/r.json?other=1",
            "ssh://user@host/srv/r.json#frag",
            "ssh://u@h/srv/r.json\n",
            "ssh://[::1/srv/r.json",
            "ssh://[zz]/srv/r.json",
            "ssh://a@b@c/srv/r.json",
        ] {
            assert!(
                bad.parse::<EndpointUri>().is_err(),
                "expected URI rejection for {bad:?}"
            );
        }
    }
}
