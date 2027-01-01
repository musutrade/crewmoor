use super::{Guard, Policy};
use crate::{Result, config::Config};
use serde_json::{Value, json};

pub(super) fn prepare(guard: &mut Guard, policy: &Policy) -> Result<()> {
    guard.plugin = Some(
        policy
            .opencode_plugin
            .clone()
            .ok_or("OpenCode role requires shared exported opencode_plugin")?,
    );
    guard
        .session_store
        .as_ref()
        .ok_or("OpenCode role requires a trusted session_store")?;
    guard
        .session_scope
        .as_ref()
        .ok_or("OpenCode role requires a trusted session_scope realm")?;
    Ok(())
}

impl Guard {
    pub(crate) fn bind_opencode(&self, config: &Config, info: &Value) -> Result<()> {
        let store = self.session_store.as_ref().ok_or("session store missing")?;
        let scope = self
            .session_scope
            .as_deref()
            .ok_or("session scope missing")?;
        let session = crate::native::text(info, "/id")?;
        let directory = crate::native::text(info, "/location/directory")?;
        if !crate::core::same_cwd(Some(&directory), &config.cwd) {
            return Err("native session location differs from launch context".into());
        }
        let verifier = self.verifier.as_ref().ok_or("context verifier missing")?;
        let mut command = std::process::Command::new(&self.checker);
        command.arg("session-bind").arg(store);
        let result = super::hook::forward(
            command,
            &json!({"scope":scope,"session":session,"directory":directory,"rules":self.rules,"verifier":{"argv":[verifier,"tool-policy","verify"],"context":self.snapshot,"env":{"CREWMOOR_FEEDBACK_INSTANCE":config.feedback_instance}}}),
        )?;
        if result["revision"] != 1 {
            return Err("independent hook binding was not confirmed; do not retry".into());
        }
        Ok(())
    }

    pub(crate) fn opencode_content(&self, existing: Option<&str>) -> Result<String> {
        let mut content: Value = serde_json::from_str(existing.unwrap_or("{}"))?;
        let object = content
            .as_object_mut()
            .ok_or("OPENCODE_CONFIG_CONTENT must be an object")?;
        let plugins = object
            .entry("plugins")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("OpenCode plugins must be an array")?;
        let plugin = self.plugin.as_ref().ok_or("OpenCode bridge missing")?;
        let options =
            json!({"checker":self.checker,"store":self.session_store,"scope":self.session_scope});
        plugins.push(json!({"package":plugin,"options":options}));
        Ok(content.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_overlay_preserves_existing_configuration_and_requires_a_plugin_list() {
        let guard = Guard {
            snapshot: "/owned/policy.json".into(),
            checker: "/owned/checker".into(),
            rules: Some("/owned/rules".into()),
            verifier: Some("/owned/crewmoor".into()),
            codex_args: None,
            session_store: Some("/owned/state".into()),
            session_scope: Some("owned-realm".into()),
            settings: None,
            plugin: Some("/owned/plugin".into()),
        };
        let merged: Value = serde_json::from_str(
            &guard
                .opencode_content(Some(
                    "{\"plugins\":[\"existing\"],\"example\":\"preserved\"}",
                ))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(merged["plugins"][0], "existing");
        assert_eq!(merged["plugins"][1]["package"], "/owned/plugin");
        assert_eq!(merged["example"], "preserved");
        assert!(merged["plugins"][1]["options"].get("snapshot").is_none());
        let mut unrestricted = guard.clone();
        unrestricted.rules = None;
        let unrestricted_doc: Value =
            serde_json::from_str(&unrestricted.opencode_content(None).unwrap()).unwrap();
        assert!(
            unrestricted_doc["plugins"][0]["options"]
                .get("snapshot")
                .is_none()
        );
        assert!(guard.opencode_content(Some("{\"plugins\":false}")).is_err());
        assert!(guard.opencode_content(Some("invalid")).is_err());
    }
}
