use super::{ProviderExecution, VerifiedDispatch};
use crate::skill_roots::{self, Collection};
use std::path::{Path, PathBuf};

pub(super) fn collections(exec: &ProviderExecution, v: &VerifiedDispatch<'_>) -> Vec<Collection> {
    let (home, managed) = {
        let programs = exec.programs.read();
        let Some(program) = programs
            .get(v.run_instance)
            .filter(|p| p.driver == v.driver)
        else {
            return Vec::new();
        };
        let meta = exec.meta.read();
        let profile = meta.get(v.run_instance);
        if profile.is_some_and(|m| m.server_url.is_some()) {
            return Vec::new();
        }
        (
            skill_roots::program_home(program, profile),
            profile.and_then(|m| m.managed_skills),
        )
    };
    let user =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let user = user
        .as_deref()
        .filter(|_| home.is_some() || v.run_instance == v.driver);
    for_prompt(v.driver, home.as_deref(), user, v.cwd, managed)
}

fn for_prompt(
    driver: &str,
    home: Option<&Path>,
    user: Option<&Path>,
    cwd: &Path,
    managed: Option<coop_sandbox::ManagedSkills>,
) -> Vec<Collection> {
    // Only invoked for a parsed mention, after releasing the program locks.
    if let Some(managed) = managed {
        let (Some(host), Some(profile)) = (user, home) else {
            return Vec::new();
        };
        if managed.prepare_from(host, profile).is_err() {
            // Never project a stale snapshot. Launch retries and reports failures.
            return Vec::new();
        }
        return skill_roots::collections(driver, Some(profile), user, Some(cwd));
    }
    skill_roots::plain_collections(driver, home, user, Some(cwd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_execution::tests::{TestResult, fixture};
    use coop_sandbox::ManagedSkills;
    use std::fs;

    #[test]
    fn first_antigravity_mention_points_to_a_private_snapshot() -> TestResult {
        let (dir, _sink) = fixture()?;
        let host = dir.0.join("host");
        let profile = dir.0.join("profile");
        let source = host.join(".agents/skills");
        fs::create_dir_all(source.join("audit"))?;
        fs::write(source.join("audit/SKILL.md"), "review")?;
        let managed = ManagedSkills::Antigravity;
        let project = || {
            super::super::skill_prompt::project("$audit", "antigravity", || {
                for_prompt(
                    "antigravity",
                    Some(&profile),
                    Some(&host),
                    &dir.0,
                    Some(managed),
                )
            })
        };
        assert!(!profile.exists());
        let prompt = project();
        let snapshot = profile
            .join(".coop-managed-skills")
            .join("agents")
            .join("audit")
            .join("SKILL.md");
        assert_eq!(fs::read_to_string(&snapshot)?, "review");
        assert!(prompt.contains(snapshot.to_string_lossy().as_ref()));
        assert!(!prompt.contains(host.to_string_lossy().as_ref()));
        fs::remove_dir_all(source)?;
        assert_eq!(project(), "$audit");
        assert!(!snapshot.exists());
        Ok(())
    }
}
