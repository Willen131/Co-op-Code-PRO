//! Resolve trusted checkpoint workspaces from live project and thread records.
use super::{Context, GatewayError, RpcResult};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

fn denied() -> GatewayError {
    GatewayError::Forbidden {
        reason: "Checkpoint workspace is not a verified project checkout".into(),
    }
}

fn local(path: &Path) -> RpcResult<()> {
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(Component::Prefix(p))
        if matches!(p.kind(),std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(denied());
    }
    if !path.is_absolute()
        || path.components().any(|c| {
            matches!(c, Component::ParentDir) || c.as_os_str().eq_ignore_ascii_case(".git")
        })
    {
        return Err(denied());
    }
    Ok(())
}

fn directory(path: &Path) -> RpcResult<PathBuf> {
    local(path)?;
    let real = path.canonicalize().map_err(|_| denied())?;
    local(&real)?;
    if real.parent().is_none() || !real.is_dir() {
        return Err(denied());
    }
    Ok(real)
}

fn pointer(file: &Path, prefix: &str) -> RpcResult<PathBuf> {
    let meta = file.symlink_metadata().map_err(|_| denied())?;
    if !meta.is_file() || crate::mobile_files_fs::is_reparse_or_symlink(&meta) || meta.len() > 8192
    {
        return Err(denied());
    }
    let text = fs::read_to_string(file).map_err(|_| denied())?;
    let path = text
        .trim_end_matches(['\r', '\n'])
        .strip_prefix(prefix)
        .ok_or_else(denied)?;
    let target = file.parent().ok_or_else(denied)?.join(path);
    #[cfg(windows)]
    if !matches!(target.components().next(),Some(Component::Prefix(p))
        if matches!(p.kind(),std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(denied());
    }
    target.canonicalize().map_err(|_| denied())
}

fn owned_git_dir(root: &Path) -> RpcResult<PathBuf> {
    let git = root.join(".git");
    if !git.is_dir()
        || git.canonicalize().ok().as_ref() != Some(&git)
        || git.join("commondir").exists()
    {
        return Err(denied());
    }
    Ok(git)
}

fn verify_linked(repo: &Path, project: &Path) -> RpcResult<()> {
    let marker = repo.join(".git");
    let admin = pointer(&marker, "gitdir: ")?;
    let registry = admin.parent().ok_or_else(denied)?;
    // Only a directly registered checkout can identify its own main repository.
    // A thread checkout must still belong to the registered project.
    let common = if repo == project {
        let main = registry
            .parent()
            .and_then(Path::parent)
            .ok_or_else(denied)?;
        owned_git_dir(&directory(main)?)?
    } else {
        owned_git_dir(project)?
    };
    if registry != common.join("worktrees")
        || pointer(&admin.join("gitdir"), "")? != marker
        || pointer(&admin.join("commondir"), "")? != common
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn repository(ctx: &Context) -> RpcResult<PathBuf> {
    let cwd = directory(&ctx.cwd)?;
    let project = directory(&ctx.project)?;
    if let Some(repo) = cwd
        .ancestors()
        .take_while(|p| p.starts_with(&project))
        .find(|p| p.join(".git").exists())
    {
        if repo.join(".git").is_dir() {
            owned_git_dir(repo)?;
            return Ok(repo.to_owned());
        }
        if repo == project {
            verify_linked(repo, &project)?;
            return Ok(project);
        }
    }
    let repo = directory(ctx.worktree.as_deref().ok_or_else(denied)?)?;
    if !cwd.starts_with(&repo)
        || project.starts_with(&repo)
        || cwd
            .ancestors()
            .take_while(|p| *p != repo)
            .any(|p| p.join(".git").exists())
    {
        return Err(denied());
    }
    verify_linked(&repo, &project)?;
    Ok(repo)
}
