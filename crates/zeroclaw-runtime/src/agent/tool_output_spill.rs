//! Spill writer for over-budget tool output: when the runtime cuts a tool
//! result to `max_tool_result_chars`, the full (already credential-scrubbed)
//! output lands in a file the agent can read back with `file_read`.

use crate::security::SecurityPolicy;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Spill files older than this are removed whenever a new one is written.
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(crate) struct ToolOutputSpill<'a> {
    pub(crate) agent_alias: Option<&'a str>,
    pub(crate) security: &'a SecurityPolicy,
}

impl ToolOutputSpill<'_> {
    /// Write `output` to a fresh file and return its absolute path as a string.
    /// `None` when no candidate directory is usable or the write fails.
    pub(crate) fn write(&self, tool_name: &str, output: &str) -> Option<String> {
        match self.try_write(tool_name, output) {
            Ok(path) => Some(path.display().to_string()),
            Err(error) => {
                ::zeroclaw_log::record!(
                    WARN,
                    ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Fail)
                        .with_category(::zeroclaw_log::EventCategory::Tool)
                        .with_outcome(::zeroclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({
                            "tool": tool_name,
                            "error": error.to_string(),
                        })),
                    "tool_output_spill_failed"
                );
                None
            }
        }
    }

    fn try_write(&self, tool_name: &str, output: &str) -> std::io::Result<PathBuf> {
        // A relative workspace (e.g. a default policy's ".") would resolve
        // against the process cwd and hand the model a relative path, so it is
        // never a spill target.
        let workspace_fallback = self
            .security
            .workspace_dir
            .is_absolute()
            .then(|| self.security.workspace_dir.join("tool-output"));
        let dir = self
            .agent_alias
            .and_then(zeroclaw_config::policy::tool_output_spill_dir)
            .into_iter()
            .chain(workspace_fallback.clone())
            .find(|dir| self.prepare_dir(dir))
            .ok_or_else(|| std::io::Error::other("no usable tool-output spill directory"))?;

        if workspace_fallback.as_ref() == Some(&dir) {
            let gitignore = dir.join(".gitignore");
            if !gitignore.exists() {
                std::fs::write(&gitignore, "*\n")?;
            }
        }

        sweep_expired(&dir);

        let path = dir.join(format!(
            "{}-{}.txt",
            sanitize(tool_name),
            uuid::Uuid::new_v4().simple()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options.open(&path)?.write_all(output.as_bytes())?;
        Ok(path)
    }

    /// Create `dir` and check it is safe and readable for the agent: on unix a
    /// real directory (not a symlink) owned by this process's effective uid,
    /// tightened to 0700; on every platform readable under the policy, so the
    /// marker never points the model at a path `file_read` would refuse.
    fn prepare_dir(&self, dir: &Path) -> bool {
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            let Ok(meta) = std::fs::symlink_metadata(dir) else {
                return false;
            };
            // SAFETY: geteuid has no preconditions and cannot fail.
            let euid = unsafe { libc::geteuid() };
            if !meta.file_type().is_dir() || meta.uid() != euid {
                return false;
            }
            if std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_err() {
                return false;
            }
        }
        self.security.is_resolved_path_readable(dir)
    }
}

/// Remove spill files older than [`RETENTION`]. Best effort: every error is
/// ignored so a sweep never blocks the write that follows it.
fn sweep_expired(dir: &Path) {
    let Some(cutoff) = SystemTime::now().checked_sub(RETENTION) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "txt") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() && meta.modified().is_ok_and(|modified| modified < cutoff) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroclaw_config::policy::tool_output_spill_dir;

    fn policy(workspace: &Path) -> SecurityPolicy {
        SecurityPolicy {
            workspace_dir: workspace.to_path_buf(),
            ..SecurityPolicy::default()
        }
    }

    #[test]
    fn alias_none_spills_into_the_workspace_fallback() {
        let ws = tempfile::TempDir::new().unwrap();
        let security = policy(ws.path());
        let spill = ToolOutputSpill {
            agent_alias: None,
            security: &security,
        };

        let path = PathBuf::from(spill.write("shell", "full output\n").unwrap());

        let dir = ws.path().join("tool-output");
        assert_eq!(path.parent(), Some(dir.as_path()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "full output\n");
        assert_eq!(
            std::fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "*\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }
    }

    #[test]
    fn unreadable_primary_falls_back_to_the_workspace() {
        let ws = tempfile::TempDir::new().unwrap();
        let security = policy(ws.path());
        let alias = format!("cr1-test-{}", uuid::Uuid::new_v4().simple());
        let spill = ToolOutputSpill {
            agent_alias: Some(&alias),
            security: &security,
        };

        let path = PathBuf::from(spill.write("shell", "x").unwrap());

        assert_eq!(path.parent(), Some(ws.path().join("tool-output").as_path()));
        assert!(!path.starts_with(std::env::temp_dir().join("zeroclaw").join("tool-output")));
        let _ = std::fs::remove_dir_all(tool_output_spill_dir(&alias).unwrap());
    }

    #[test]
    fn relative_workspace_is_never_a_spill_target() {
        let security = SecurityPolicy::default();
        assert!(security.workspace_dir.is_relative());
        let spill = ToolOutputSpill {
            agent_alias: None,
            security: &security,
        };

        assert_eq!(spill.write("shell", "x"), None);
        assert!(!Path::new("tool-output").exists());
    }

    #[test]
    fn readable_primary_is_used() {
        let ws = tempfile::TempDir::new().unwrap();
        let alias = format!("cr1-test-{}", uuid::Uuid::new_v4().simple());
        let primary = tool_output_spill_dir(&alias).unwrap();
        let mut security = policy(ws.path());
        security.allowed_roots_read_only.push(primary.clone());
        let spill = ToolOutputSpill {
            agent_alias: Some(&alias),
            security: &security,
        };

        let path = PathBuf::from(spill.write("web_fetch", "page").unwrap());

        assert_eq!(path.parent(), Some(primary.as_path()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "page");
        assert!(!ws.path().join("tool-output").exists());
        std::fs::remove_dir_all(&primary).unwrap();
    }

    #[test]
    fn old_spills_are_swept_on_write() {
        let ws = tempfile::TempDir::new().unwrap();
        let security = policy(ws.path());
        let spill = ToolOutputSpill {
            agent_alias: None,
            security: &security,
        };
        let dir = ws.path().join("tool-output");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".gitignore"), "*\n").unwrap();
        let old = dir.join("old.txt");
        std::fs::write(&old, "old").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60))
            .unwrap();
        let fresh = dir.join("fresh.txt");
        std::fs::write(&fresh, "fresh").unwrap();

        spill.write("shell", "new").unwrap();

        assert!(!old.exists());
        assert!(fresh.exists());
        assert!(dir.join(".gitignore").exists());
    }
}
