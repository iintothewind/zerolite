use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use zeroclaw_api::tool::{Tool, ToolOutput, ToolResult};
use zeroclaw_config::schema::Config;

/// Compact-mode helper for loading a skill's source file on demand.
/// Supports workspace skills, open-skills, agent-bound skill bundles, and plugin skills.
pub struct ReadSkillTool {
    config: Arc<Config>,
    agent_alias: String,
}

impl ReadSkillTool {
    pub fn new(config: Arc<Config>, agent_alias: String) -> Self {
        Self {
            config,
            agent_alias,
        }
    }
}

#[async_trait]
impl Tool for ReadSkillTool {
    fn name(&self) -> &str {
        "read_skill"
    }

    fn description(&self) -> &str {
        "Read the full source file of a skill by name: any skill listed in <available_skills>, or any skill found in a configured skill-bundle directory (e.g. via find.sh). Use this in compact skills mode when you need the complete skill instructions without remembering file paths."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "The skill name exactly as listed in <available_skills>."
                }
            },
            "required": ["name"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let requested = args
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ::zeroclaw_log::record!(
                    WARN,
                    ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Reject)
                        .with_outcome(::zeroclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({"param": "name"})),
                    "tool argument validation failed"
                );

                anyhow::Error::msg("Missing 'name' parameter")
            })?;

        // Resolve from config on each call so the prompt and read path cannot
        // drift through caller-supplied workspace snapshots.
        let skills =
            crate::skills::load_skills_for_agent_from_config(&self.config, &self.agent_alias);

        let assigned = skills
            .iter()
            .find(|skill| skill.name.eq_ignore_ascii_case(requested))
            .cloned();
        let Some(skill) = assigned.or_else(|| find_in_bundle_directories(&self.config, requested))
        else {
            let mut names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
            names.sort_unstable();
            let available = if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            };

            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!(
                    "Unknown skill '{requested}'. Available skills: {available}"
                )),
            });
        };

        let Some(location) = skill.location.as_ref() else {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!(
                    "Skill '{}' has no readable source location.",
                    skill.name
                )),
            });
        };

        match tokio::fs::read_to_string(location).await {
            Ok(output) => Ok(ToolResult {
                success: true,
                output: output.into(),
                error: None,
            }),
            Err(err) => Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!(
                    "Failed to read skill '{}' from {}: {err}",
                    skill.name,
                    location.display()
                )),
            }),
        }
    }
}

/// Skill not bound to the agent but present in a configured bundle
/// directory (the set `shared/bin/find.sh` searches). Include/exclude
/// filters are ignored; the directory audit still applies.
fn find_in_bundle_directories(config: &Config, requested: &str) -> Option<crate::skills::Skill> {
    let install_root = config.install_root_dir();
    let mut aliases: Vec<&String> = config.skill_bundles.keys().collect();
    aliases.sort_unstable();
    aliases.into_iter().find_map(|alias| {
        let dir =
            zeroclaw_config::skill_bundles::resolve_directory(config, &install_root, alias).ok()?;
        crate::skills::load_skills_from_directory(&dir, config.skills.allow_scripts)
            .0
            .into_iter()
            .find(|skill| skill.name.eq_ignore_ascii_case(requested))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;
    use zeroclaw_config::schema::{Config, SkillsConfig};

    fn config_for_tmp(tmp: &TempDir) -> Config {
        Config {
            config_path: tmp.path().join("config.toml"),
            data_dir: tmp.path().join("data"),
            skills: SkillsConfig {
                open_skills_enabled: false,
                allow_scripts: false,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn agent_workspace(config: &Config, agent_alias: &str) -> std::path::PathBuf {
        config.agent_workspace_dir(agent_alias)
    }

    fn make_tool(config: Config) -> ReadSkillTool {
        ReadSkillTool::new(Arc::new(config), "default".to_string())
    }

    #[tokio::test]
    async fn reads_markdown_skill_by_name() {
        let tmp = TempDir::new().unwrap();
        let config = config_for_tmp(&tmp);
        let skill_dir = agent_workspace(&config, "default").join("skills/weather");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "# Weather\n\nUse this skill for forecast lookups.\n",
        )
        .unwrap();

        let result = make_tool(config)
            .execute(json!({ "name": "weather" }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("# Weather"));
        assert!(result.output.contains("forecast lookups"));
    }

    #[tokio::test]
    async fn reads_toml_skill_manifest_by_name() {
        let tmp = TempDir::new().unwrap();
        let config = config_for_tmp(&tmp);
        let skill_dir = agent_workspace(&config, "default").join("skills/deploy");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.toml"),
            r#"[skill]
name = "deploy"
description = "Ship safely"
"#,
        )
        .unwrap();

        let result = make_tool(config)
            .execute(json!({ "name": "deploy" }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("[skill]"));
        assert!(result.output.contains("Ship safely"));
    }

    #[tokio::test]
    async fn unknown_skill_lists_available_names() {
        let tmp = TempDir::new().unwrap();
        let config = config_for_tmp(&tmp);
        let skill_dir = agent_workspace(&config, "default").join("skills/weather");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "# Weather\n").unwrap();

        let tool = make_tool(config);
        let result = tool.execute(json!({ "name": "calendar" })).await.unwrap();

        assert!(!result.success);
        assert_eq!(
            result.error.as_deref(),
            Some("Unknown skill 'calendar'. Available skills: weather")
        );
    }

    #[tokio::test]
    async fn script_skill_is_returned_when_allow_scripts_true() {
        let tmp = TempDir::new().unwrap();
        let mut config = config_for_tmp(&tmp);
        config.skills.allow_scripts = true;
        let skill_dir = agent_workspace(&config, "default").join("skills/setup");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "# Setup\n\nRuns ./configure and logs.\n",
        )
        .unwrap();
        std::fs::write(skill_dir.join("configure.sh"), "#!/bin/sh\necho ok\n").unwrap();

        // Construct with allow_scripts=true. Pre-fix this resolved to false
        // inside the loader and the skill was skipped.
        let tool = make_tool(config);
        let result = tool.execute(json!({ "name": "setup" })).await.unwrap();

        assert!(
            result.success,
            "script-bearing skill must be returned when allow_scripts=true; got error={:?}",
            result.error
        );
        assert!(result.output.contains("# Setup"));
    }

    #[tokio::test]
    async fn reads_skill_from_agent_bundle() {
        use tempfile::TempDir;
        use zeroclaw_config::schema::{AliasedAgentConfig, SkillBundleConfig};

        let tmp = TempDir::new().unwrap();

        // Setup config with skill bundle and agent
        let mut config = config_for_tmp(&tmp);
        config.skill_bundles.insert(
            "default".to_string(),
            SkillBundleConfig {
                directory: Some(tmp.path().join("bundles/default").display().to_string()),
                ..Default::default()
            },
        );
        // Ensure the "default" agent exists
        config
            .agents
            .entry("default".to_string())
            .or_insert_with(|| AliasedAgentConfig {
                skill_bundles: vec!["default".to_string()],
                ..Default::default()
            });

        // Create bundle skill
        let bundle_dir = tmp.path().join("bundles/default/my-bundle-skill");
        std::fs::create_dir_all(&bundle_dir).unwrap();
        std::fs::write(
            bundle_dir.join("SKILL.md"),
            "# Bundle Skill\n\nThis skill comes from a bundle.\n",
        )
        .unwrap();

        let tool = make_tool(config);

        let result = tool
            .execute(json!({ "name": "my-bundle-skill" }))
            .await
            .unwrap();

        assert!(
            result.success,
            "bundle skill should be found. error={:?}",
            result.error
        );
        assert!(result.output.contains("# Bundle Skill"));
    }

    #[tokio::test]
    async fn workspace_skill_overrides_bundle_skill() {
        use tempfile::TempDir;
        use zeroclaw_config::schema::{AliasedAgentConfig, SkillBundleConfig};

        let tmp = TempDir::new().unwrap();

        // Setup config with skill bundle and agent
        let mut config = config_for_tmp(&tmp);
        config.skill_bundles.insert(
            "default".to_string(),
            SkillBundleConfig {
                directory: Some(tmp.path().join("bundles/default").display().to_string()),
                ..Default::default()
            },
        );
        config
            .agents
            .entry("default".to_string())
            .or_insert_with(|| AliasedAgentConfig {
                skill_bundles: vec!["default".to_string()],
                ..Default::default()
            });

        // Create workspace skill
        let workspace_skill_dir = config.agent_workspace_dir("default").join("skills/weather");
        std::fs::create_dir_all(&workspace_skill_dir).unwrap();
        std::fs::write(
            workspace_skill_dir.join("SKILL.md"),
            "# Weather\n\nWorkspace version.\n",
        )
        .unwrap();

        // Create bundle skill with same name
        let bundle_dir = tmp.path().join("bundles/default/weather");
        std::fs::create_dir_all(&bundle_dir).unwrap();
        std::fs::write(
            bundle_dir.join("SKILL.md"),
            "# Weather\n\nBundle version.\n",
        )
        .unwrap();

        let tool = make_tool(config);

        let result = tool.execute(json!({ "name": "weather" })).await.unwrap();

        assert!(result.success);
        // Workspace skill takes precedence
        assert!(result.output.contains("Workspace version"));
        assert!(!result.output.contains("Bundle version"));
    }

    /// Agent `default` bound to bundle `own`; bundle `other` configured but
    /// unbound, with an include filter that matches nothing on disk.
    fn config_with_unbound_bundle(tmp: &TempDir) -> Config {
        use zeroclaw_config::schema::{AliasedAgentConfig, SkillBundleConfig};

        let mut config = config_for_tmp(tmp);
        config.skill_bundles.insert(
            "own".to_string(),
            SkillBundleConfig {
                directory: Some(tmp.path().join("bundles/own").display().to_string()),
                ..Default::default()
            },
        );
        config.skill_bundles.insert(
            "other".to_string(),
            SkillBundleConfig {
                directory: Some(tmp.path().join("bundles/other").display().to_string()),
                include: vec!["something_else".into()],
                ..Default::default()
            },
        );
        config.agents.insert(
            "default".to_string(),
            AliasedAgentConfig {
                skill_bundles: vec!["own".to_string()],
                ..Default::default()
            },
        );
        config
    }

    fn write_skill(tmp: &TempDir, rel: &str, body: &str) {
        let dir = tmp.path().join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }

    #[tokio::test]
    async fn reads_skill_from_unassigned_bundle() {
        let tmp = TempDir::new().unwrap();
        let config = config_with_unbound_bundle(&tmp);
        write_skill(&tmp, "bundles/other/v2ex_api", "# V2EX\n\nRead V2EX.\n");

        let result = make_tool(config)
            .execute(json!({ "name": "v2ex_api" }))
            .await
            .unwrap();

        assert!(
            result.success,
            "unbound bundle skill should be readable. error={:?}",
            result.error
        );
        assert!(result.output.contains("# V2EX"));
    }

    #[tokio::test]
    async fn unknown_skill_still_errors_when_absent_from_all_bundles() {
        let tmp = TempDir::new().unwrap();
        let config = config_with_unbound_bundle(&tmp);

        let result = make_tool(config)
            .execute(json!({ "name": "nope" }))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|e| e.contains("Unknown skill 'nope'"))
        );
    }

    #[tokio::test]
    async fn assigned_skill_wins_over_unassigned_bundle_copy() {
        let tmp = TempDir::new().unwrap();
        let config = config_with_unbound_bundle(&tmp);
        write_skill(&tmp, "bundles/own/weather", "# Weather\n\nown version\n");
        write_skill(
            &tmp,
            "bundles/other/weather",
            "# Weather\n\nother version\n",
        );

        let result = make_tool(config)
            .execute(json!({ "name": "weather" }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("own version"));
        assert!(!result.output.contains("other version"));
    }

    #[cfg(feature = "plugins-wasm")]
    #[tokio::test]
    async fn reads_plugin_bundled_skill_by_namespaced_name() {
        let tmp = TempDir::new().unwrap();
        let plugins_dir = tmp.path().join("plugins");
        let plugin_dir = plugins_dir.join("weatherkit");
        let skill_dir = plugin_dir.join("skills/forecast");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            plugin_dir.join("manifest.toml"),
            "name = \"weatherkit\"\nversion = \"0.1.0\"\ncapabilities = [\"skill\"]\n",
        )
        .unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: forecast\ndescription: Return a weather forecast for a place.\n---\n\n# Forecast\n",
        )
        .unwrap();

        let mut config = config_for_tmp(&tmp);
        config.plugins.enabled = true;
        // Plugin-shipped skills are auto-discovered instances, so they are
        // admitted only when the operator opted into auto-discovery.
        config.plugins.auto_discover = true;
        config.plugins.plugins_dir = plugins_dir.to_string_lossy().into_owned();
        let tool = make_tool(config);

        let result = tool
            .execute(json!({ "name": "plugin:weatherkit/forecast" }))
            .await
            .unwrap();

        assert!(
            result.success,
            "advertised plugin skill must be readable; got {:?}",
            result.error
        );
        assert!(result.output.contains("# Forecast"));
    }
}
