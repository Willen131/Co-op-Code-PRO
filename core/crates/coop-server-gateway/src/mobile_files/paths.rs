use super::*;
use crate::mobile_files_fs::{is_reparse_or_symlink, matches_mobile_entry_type};
use crate::workspace_roots::{canonical_key, path_within, strip_verbatim};

// canonical_key follows links, even for missing paths. Only compare components
// until locate has selected a configured root and can walk from that root.
fn lexical_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(strip_verbatim(path).to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

// Keep both names. An exclusion can be created after configuration or
// redirected through a junction, including an alias of a shared root.
pub(crate) fn exclusion_keys(dirs: &[PathBuf]) -> Result<Vec<PathBuf>, GatewayError> {
    let mut keys = Vec::with_capacity(dirs.len() * 2);
    for dir in dirs {
        let lexical = lexical_key(dir);
        if let Some(key) = canonical_key(dir) {
            keys.push(PathBuf::from(key));
        } else if !lexical.is_absolute()
            || lexical.components().any(|c| c == Component::ParentDir)
            || !dir
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(not_found(BLOCKED_PRIVATE));
        }
        keys.push(lexical);
    }
    Ok(keys)
}

impl MobileFilesService {
    pub(crate) fn verify_asset_directory(&self, path: &Path) -> Result<(), GatewayError> {
        let cfg = self.config_snapshot();
        let (root, relative) = cfg.locate_root(path)?;
        if !cfg.verify(root, &relative)?.directory {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        cfg.check_read(Some(&root.name), self)
    }

    pub(crate) fn open_asset(&self, path: &Path) -> Result<(fs::File, PathBuf), GatewayError> {
        let cfg = self.config_snapshot();
        let (root, relative) = cfg.locate_root(path)?;
        let verified = cfg.verify(root, &relative)?;
        let (file, identity) = open_regular_nofollow(&verified.path)?;
        verify_post_read_toctou(&verified.root, &verified.path, &file, &identity)?;
        cfg.check_read(Some(&root.name), self)?;
        Ok((file, verified.path))
    }
}

impl CompiledMobileConfig {
    pub(super) fn locate_root(
        &self,
        path: &Path,
    ) -> Result<(&CompiledMobileRoot, String), GatewayError> {
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        let target = strip_verbatim(path);
        if !target.is_absolute() || target.components().any(|c| c == Component::ParentDir) {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        let target: PathBuf = target
            .components()
            .filter(|part| *part != Component::CurDir)
            .collect();
        let key = lexical_key(&target);
        let (root, depth) = self
            .roots
            .iter()
            .flat_map(|root| {
                std::iter::once(&root.path)
                    .chain(root.canonical.iter())
                    .map(move |base| (root, lexical_key(base)))
            })
            .filter(|(_, base)| base.is_absolute() && key.starts_with(base))
            .map(|(root, base)| (root, base.components().count()))
            .max_by_key(|(_, depth)| *depth)
            .ok_or_else(|| not_found(OUTSIDE_ROOTS))?;
        let relative = target
            .components()
            .skip(depth)
            .map(|c| match c {
                Component::Normal(name) => name.to_str().ok_or_else(|| not_found(BLOCKED_PRIVATE)),
                _ => Err(not_found(OUTSIDE_ROOTS)),
            })
            .collect::<Result<Vec<_>, _>>()?
            .join("/");
        Ok((root, relative))
    }

    pub(super) fn selected_root(
        &self,
        name: Option<&str>,
    ) -> Result<&CompiledMobileRoot, GatewayError> {
        match name {
            Some(name) if !name.is_empty() => self.roots.iter().find(|r| r.name == name),
            _ => self.roots.first(),
        }
        .ok_or_else(|| not_found(OUTSIDE_ROOTS))
    }

    pub(super) fn resolve(
        &self,
        name: Option<&str>,
        relative: Option<&str>,
    ) -> Result<VerifiedPath, GatewayError> {
        self.verify(self.selected_root(name)?, relative.unwrap_or_default())
    }

    pub(super) fn verify(
        &self,
        root: &CompiledMobileRoot,
        relative: &str,
    ) -> Result<VerifiedPath, GatewayError> {
        if relative.contains(['\0', '\\']) || relative.starts_with('/') {
            return Err(GatewayError::BadRequest {
                reason: "invalid relative file path".into(),
            });
        }
        let meta =
            fs::symlink_metadata(&root.path).map_err(|_| not_found("shared root missing"))?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(not_found(BLOCKED_PRIVATE));
        }
        let canonical =
            fs::canonicalize(&root.path).map_err(|_| not_found("shared root missing"))?;
        if root
            .canonical
            .as_ref()
            .is_some_and(|p| lexical_key(p) != lexical_key(&canonical))
        {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        // Recompute once per request, including paths created after configuration.
        let excluded = exclusion_keys(&self.excluded_dirs)?;
        self.check_grant(&root.path, &excluded)?;
        let mut verified = VerifiedPath {
            root: canonical.clone(),
            path: canonical,
            directory: true,
            excluded,
        };
        verified.check_excluded(&verified.path)?;
        if !relative.is_empty() {
            for segment in relative.split('/') {
                let (next, directory) = verified.child(segment)?;
                verified.path = next;
                verified.directory = directory;
            }
        }
        let actual = fs::canonicalize(&verified.path).map_err(|_| not_found("target missing"))?;
        if lexical_key(&actual) != lexical_key(&verified.path)
            || !path_within(&actual, &verified.root)
        {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        verified.check_excluded(&actual)?;
        verified.path = actual;
        Ok(verified)
    }
}

pub(super) struct VerifiedPath {
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
    pub(super) directory: bool,
    excluded: Vec<PathBuf>,
}

impl VerifiedPath {
    fn check_excluded(&self, path: &Path) -> Result<(), GatewayError> {
        let key = lexical_key(path);
        if self.excluded.iter().any(|base| key.starts_with(base)) {
            return Err(not_found(BLOCKED_PRIVATE));
        }
        Ok(())
    }

    fn child(&self, name: &str) -> Result<(PathBuf, bool), GatewayError> {
        if !self.directory || is_private_name(name) {
            return Err(not_found(BLOCKED_PRIVATE));
        }
        let path = self.path.join(name);
        self.check_excluded(&path)?;
        let meta = fs::symlink_metadata(&path).map_err(|_| not_found("path component missing"))?;
        if is_reparse_or_symlink(&meta)
            || !(meta.is_dir() || meta.is_file())
            || !matches_mobile_entry_type(name, meta.is_dir())
        {
            return Err(not_found(BLOCKED_PRIVATE));
        }
        Ok((path, meta.is_dir()))
    }

    pub(super) fn visible_child(&self, name: &str) -> Result<bool, GatewayError> {
        let (path, directory) = self.child(name)?;
        if !directory {
            open_regular_nofollow(&path)?;
        }
        Ok(directory)
    }
}
