//! Thin team entries over existing launch (#2), feedback registration (#4) and
//! message binding (#9). One team directory per start; never reused or overwritten.
mod allow_rule;
mod bind;
mod cli;
mod compact;
mod constraint;
mod generate;
mod model;
pub(crate) mod prompt;
mod rotate;
mod start;
mod status;
mod status_checks;
mod status_context;
mod status_liveness;
mod stop;
mod tabs;

use crate::{Result, feedback::Context};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub use allow_rule::{
    AllowRuleScope, allow_rule, allow_rule_scoped_with_trusted_checker,
    allow_rule_with_trusted_checker, prune_expired_allow_rules,
};
pub use bind::{bind, bind_all};
use cli::USAGE;
pub use cli::cli;
pub use compact::compact;
pub use constraint::update_constraint;
pub use generate::validate_template;
pub(crate) use model::Shared;
pub use model::{ANTIGRAVITY_START_STAGGER_ENV, AntigravityPacing, Clock, Role, Team};
pub use prompt::ANTIGRAVITY_PROMPT_DELAY_ENV;
pub use rotate::{format_compact as format_rotate_compact, rotate, rotate_with_pacing};
pub use start::{
    ObservedVersions, observe_agent_versions, preflight, start, start_with_pacing,
    start_with_stagger,
};
pub use status::{
    RoleStatus, TeamStatus, format_compact, status, status_with_clock, status_with_trusted_checker,
};
pub use status_liveness::LivenessSummary;
pub use stop::stop;
pub use tabs::rename_tabs;

pub fn read(path: &Path) -> Result<Team> {
    Ok(toml::from_str(&fs::read_to_string(path)?)?)
}
pub(super) fn role_dir(dir: &Path, role: &str) -> PathBuf {
    dir.join("roles").join(role)
}
pub fn launch_root(dir: &Path, role: &str) -> PathBuf {
    role_dir(dir, role).join("launch")
}
pub(super) fn load(dir: &Path) -> Result<Team> {
    let team: Team = serde_json::from_slice(&fs::read(dir.join("team.json"))?)?;
    team.validate_schema()?;
    Ok(team)
}
pub(super) fn context(dir: &Path, role: &str) -> Result<Context> {
    Ok(serde_json::from_slice(&fs::read(
        role_dir(dir, role).join("context.json"),
    )?)?)
}
pub(super) fn new_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}
pub(super) fn parse_ms(raw: Option<&str>, default_ms: u64) -> Duration {
    let ms = raw
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(default_ms);
    Duration::from_millis(ms)
}
