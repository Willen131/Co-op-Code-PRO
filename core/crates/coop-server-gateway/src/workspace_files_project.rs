//! Translate filesystem failures to ProjectReadFileError and ProjectWriteFileError.
use super::{
    GatewayError, Result, Roots, boolean, denied, expand,
    guard::{Directory, Fault, Regular},
    invalid, normalized, portable, relative, string,
};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};

struct Request<'a> {
    cwd: &'a str,
    requested: &'a str,
    write: bool,
}

impl Request<'_> {
    fn error(&self, failure: &str, operation: &str, path: &Path) -> GatewayError {
        let Self {
            cwd,
            requested,
            write,
        } = self;
        let (tag, verb) = if *write {
            ("ProjectWriteFileError", "write")
        } else {
            ("ProjectReadFileError", "read")
        };
        let mut error = json!({
            "_tag":tag, "cwd":cwd, "relativePath":requested, "failure":failure,
            "message":format!("Failed to {verb} workspace file '{requested}' in '{cwd}'."),
            "operation":operation,"operationPath":path.to_string_lossy()
        });
        if path.is_absolute() && operation == "realpath-workspace-root" {
            error["resolvedWorkspaceRoot"] = json!(path.to_string_lossy());
        }
        GatewayError::RpcFailure { error }
    }

    fn fault(&self, fault: Fault, path: &Path) -> GatewayError {
        match fault {
            Fault::Protected => self.error("resolved_path_outside_root", "realpath-target", path),
            Fault::NotFile => self.error("path_not_file", "stat", path),
            Fault::Io("make-directory", _) => self.error(
                "operation_failed",
                "make-directory",
                path.parent().unwrap_or(path),
            ),
            Fault::Io(op, _) => self.error("operation_failed", op, path),
        }
    }

    fn absent(&self, name: &str) -> Value {
        json!({"relativePath":name,"contents":"","byteLength":0,"truncated":false,"exists":false})
    }

    fn read(&self, roots: &Roots, path: &Path, name: &str, optional: bool) -> Result<Value> {
        const MAX: u64 = 1024 * 1024;
        let mut opened = match Regular::open(roots, path, false) {
            Ok(opened) => opened,
            Err(e) if optional && e.missing() => return Ok(self.absent(name)),
            Err(e) => return Err(self.fault(e, path)),
        };
        let size = opened.id.size;
        let truncated = size > MAX;
        let mut bytes = Vec::new();
        (&mut opened.file)
            .take(MAX)
            .read_to_end(&mut bytes)
            .map_err(|_| self.error("operation_failed", "read", path))?;
        opened.verify().map_err(|e| self.fault(e, path))?;
        let binary = || self.error("binary_file", "read", path);
        if bytes.contains(&0) {
            return Err(binary());
        }
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(e) if truncated && e.error_len().is_none() => {
                std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| binary())?
            }
            Err(_) => return Err(binary()),
        };
        let contents = text.strip_prefix('\u{feff}').unwrap_or(text);
        Ok(json!({"relativePath":name,"contents":contents,"byteLength":size,"truncated":truncated}))
    }

    fn write(&self, roots: &Roots, path: &Path, name: &str, contents: &str) -> Result<Value> {
        let mut opened = Regular::open(roots, path, true).map_err(|e| self.fault(e, path))?;
        let mut bom = [0; 3];
        let keep_bom = if opened.id.size >= 3 && !contents.starts_with('\u{feff}') {
            opened
                .file
                .read_exact(&mut bom)
                .map_err(|_| self.error("operation_failed", "read", path))?;
            bom == [0xef, 0xbb, 0xbf]
        } else {
            false
        };
        opened.verify().map_err(|e| self.fault(e, path))?;
        let failed = |_| self.error("operation_failed", "write-file", path);
        opened.file.rewind().map_err(failed)?;
        opened.file.set_len(0).map_err(failed)?;
        if keep_bom {
            opened.file.write_all(&bom).map_err(failed)?;
        }
        opened.file.write_all(contents.as_bytes()).map_err(failed)?;
        Ok(json!({"relativePath":name}))
    }
}

fn allowed_relative(roots: &Roots, rel: &Path) -> bool {
    rel.iter()
        .all(|part| part.to_str().is_some_and(|name| !roots.excluded(name)))
}

pub(super) fn file(
    p: &Value,
    default_cwd: &str,
    db: &SqliteKernel,
    roots: &Roots,
    write: bool,
) -> Result<Value> {
    let raw = string(p, "cwd", usize::MAX)?.trim();
    let requested = string(p, "relativePath", 512)?;
    if raw.is_empty() || requested.is_empty() {
        return Err(invalid("file path"));
    }
    let req = Request {
        cwd: raw,
        requested,
        write,
    };
    let optional = !write && boolean(p, "allowMissing", Some(false))?;
    let lexical = |_| {
        req.error(
            "workspace_path_outside_root",
            "realpath-target",
            Path::new(requested),
        )
    };
    if !write && roots.trusted {
        let expanded = expand(requested).map_err(lexical)?;
        if expanded.is_absolute() {
            let absolute = normalized(&expanded);
            return req.read(roots, &absolute, requested, optional);
        }
    }
    let rel = super::relative_or_root(requested).map_err(lexical)?;
    let name = if rel.as_os_str().is_empty() {
        requested.to_owned()
    } else {
        portable(&rel)?
    };
    if !allowed_relative(roots, &rel) {
        return Err(req.fault(Fault::Protected, &rel));
    }
    let cwd = super::cwd(raw, default_cwd).map_err(|_| {
        req.error(
            "workspace_path_outside_root",
            "realpath-workspace-root",
            Path::new(raw),
        )
    })?;
    let directory = match Directory::open(&cwd) {
        Ok(dir) => dir,
        Err(e) if optional && e.missing() => return Ok(req.absent(&name)),
        Err(e) => {
            let failure = if matches!(e, Fault::Protected) {
                "resolved_path_outside_root"
            } else {
                "operation_failed"
            };
            return Err(req.error(failure, "realpath-workspace-root", &cwd));
        }
    };
    let root = &directory.path;
    if roots.protected(root)
        || ((write || !roots.trusted)
            && !roots
                .registered(root, db)
                .map_err(|_| req.error("operation_failed", "realpath-workspace-root", root))?)
    {
        return Err(req.error(
            "resolved_path_outside_root",
            "realpath-workspace-root",
            root,
        ));
    }
    if rel.as_os_str().is_empty() {
        return Err(req.fault(Fault::NotFile, root));
    }
    let path = root.join(rel);
    if write {
        let contents = p["contents"].as_str().ok_or_else(|| invalid("contents"))?;
        req.write(roots, &path, &name, contents)
    } else {
        req.read(roots, &path, &name, optional)
    }
}

/// The caller authenticates the asset request. Return the validated handle so
/// serving the response never requires a second, unguarded path lookup.
pub(crate) fn open_local_asset(
    db: &SqliteKernel,
    cwd: &str,
    path: &str,
) -> Result<(std::fs::File, PathBuf)> {
    let mut roots = Roots::load(db)?;
    roots.trusted = true;
    let expanded = expand(path)?;
    let target = if expanded.is_absolute() {
        normalized(&expanded)
    } else {
        let base = expand(cwd)?;
        if !base.is_absolute() {
            return Err(denied());
        }
        let dir = Directory::open(&normalized(&base)).map_err(Fault::gateway)?;
        roots.check(&dir.path)?;
        dir.path.join(relative(path)?)
    };
    let opened = Regular::open(&roots, &target, false).map_err(Fault::gateway)?;
    Ok((opened.file, opened.path))
}
