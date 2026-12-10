//! "Always allow": kinds of PC action the user allowed for good. Kept in
//! `$XDG_CONFIG_HOME/weaver-overlay/always-allow` (default `~/.config`), one
//! tool name per line, so it survives restarts and can be read or edited by
//! hand. `weaver-overlay permissions --reset` forgets them all.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::actions::PcAction;

#[derive(Clone, Debug, Default)]
pub struct Permissions {
    path: Option<PathBuf>,
    kinds: BTreeSet<String>,
}

/// Where the list lives, or `None` with no home directory.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("weaver-overlay").join("always-allow"))
}

impl Permissions {
    /// Nothing allowed and nothing saved (tests, `--canned-reply`).
    pub fn in_memory() -> Permissions {
        Permissions::default()
    }

    /// Reads the list; a missing file means nothing is allowed yet.
    pub fn load(path: &Path) -> Permissions {
        let kinds = std::fs::read_to_string(path)
            .map(|s| {
                s.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .filter(|l| crate::actions::TOOLS.contains(l))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Permissions { path: Some(path.to_owned()), kinds }
    }

    pub fn allows(&self, action: &PcAction) -> bool {
        self.kinds.contains(action.tool())
    }

    pub fn kinds(&self) -> impl Iterator<Item = &str> {
        self.kinds.iter().map(String::as_str)
    }

    /// Allows this kind of action from now on, and saves the list.
    pub fn allow(&mut self, action: &PcAction) -> Result<(), String> {
        self.kinds.insert(action.tool().to_owned());
        self.save()
    }

    /// Forgets one kind (`None`: all of them), and saves the list.
    pub fn revoke(&mut self, tool: Option<&str>) -> Result<(), String> {
        match tool {
            Some(t) => {
                self.kinds.remove(t);
            }
            None => self.kinds.clear(),
        }
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let mut text = String::from("# PC actions weaver-overlay runs without asking. Delete a line to be asked again.\n");
        for k in &self.kinds {
            text.push_str(k);
            text.push('\n');
        }
        std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_is_saved_and_survives_a_reload() {
        let dir = std::env::temp_dir().join(format!("wo-perm-{}", std::process::id()));
        let path = dir.join("always-allow");
        let _ = std::fs::remove_dir_all(&dir);
        let run = PcAction::Run { cmd: "ls".into(), cwd: None, why: None };
        let click = PcAction::OpenUrl("https://example.com".into());
        let mut p = Permissions::load(&path);
        assert!(!p.allows(&run));
        p.allow(&run).unwrap();
        let p2 = Permissions::load(&path);
        assert!(p2.allows(&run), "kept across restarts");
        assert!(!p2.allows(&click), "only that kind of action");
        let mut p3 = p2.clone();
        p3.revoke(None).unwrap();
        assert!(!Permissions::load(&path).allows(&run));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_lines_are_ignored() {
        let dir = std::env::temp_dir().join(format!("wo-perm2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("always-allow");
        std::fs::write(&path, "# c\nrm_everything\nrun_command\n").unwrap();
        let p = Permissions::load(&path);
        assert_eq!(p.kinds().collect::<Vec<_>>(), vec!["run_command"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
