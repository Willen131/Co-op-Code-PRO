//! Read bounded memory documents and replace them atomically within allowed roots.
use super::{GatewayError, Result, entries, filename, invalid};
use crate::{
    auth_schema::format_unix_secs_rfc3339,
    mobile_files_fs::{is_reparse_or_symlink, open_regular_nofollow},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Memory<'a> {
    project: Option<&'a str>,
    path: PathBuf,
    pub(super) max: usize,
}

fn io_error(error: io::Error) -> GatewayError {
    GatewayError::Internal {
        reason: format!("Memory storage failed: {}", error.kind()),
    }
}

fn unsafe_path() -> GatewayError {
    GatewayError::Forbidden {
        reason: "Memory storage requires real directories and regular files without links.".into(),
    }
}

fn checked_file(path: &Path) -> Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(e)),
        Ok(_) => {
            let (file, _) = open_regular_nofollow(path).map_err(|_| unsafe_path())?;
            if path.canonicalize().map_err(io_error)?.parent() != path.parent() {
                return Err(unsafe_path());
            }
            Ok(Some(file))
        }
    }
}

fn directory(path: &Path, create: bool) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if !create {
                return Ok(());
            }
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path).map_err(io_error)?;
            fs::symlink_metadata(path).map_err(io_error)?
        }
        Err(e) => return Err(io_error(e)),
    };
    if !meta.is_dir()
        || is_reparse_or_symlink(&meta)
        || path.canonicalize().map_err(io_error)? != path
    {
        return Err(unsafe_path());
    }
    Ok(())
}

fn timestamp(time: SystemTime) -> Option<String> {
    let d = time.duration_since(UNIX_EPOCH).ok()?;
    let mut iso = format_unix_secs_rfc3339(i64::try_from(d.as_secs()).ok()?);
    iso.pop();
    Some(format!("{iso}.{:03}Z", d.subsec_millis()))
}

impl<'a> Memory<'a> {
    pub(super) fn new(home: &Path, project: Option<&'a str>) -> Result<Self> {
        let name = project
            .map(filename)
            .transpose()?
            .unwrap_or_else(|| "_global.md".into());
        let data = home.canonicalize().map_err(io_error)?.join("userdata");
        directory(&data, false)?;
        let max = checked_file(&data.join("settings.json"))?
            .and_then(|file| serde_json::from_reader::<_, Value>(BufReader::new(file)).ok())
            .and_then(|settings| settings["memoryMaxBytes"].as_u64())
            .filter(|v| (1024..=65536).contains(v))
            .unwrap_or(4096) as usize;
        Ok(Self {
            project,
            path: data.join("memories").join(name),
            max,
        })
    }

    fn result(&self, content: &str, updated: Option<String>) -> Value {
        let scope = match self.project {
            Some(id) => json!({"kind":"project","projectId":id}),
            None => json!({"kind":"global"}),
        };
        json!({"scope":scope,"projectId":self.project,"content":content,"entries":entries(content),
            "byteLength":content.len(),"maxBytes":self.max,"nearLimit":content.len()>=self.max*7/8,
            "overLimit":content.len()>self.max,"updatedAt":updated})
    }

    pub(super) fn get(&self) -> Result<Value> {
        directory(self.path.parent().ok_or_else(unsafe_path)?, false)?;
        let Some(mut file) = checked_file(&self.path)? else {
            return Ok(self.result("", None));
        };
        let mut content = String::new();
        file.read_to_string(&mut content).map_err(io_error)?;
        let updated = file
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(timestamp);
        Ok(self.result(&content, updated))
    }

    pub(super) fn save(&self, content: &str) -> Result<Value> {
        if content.len() > self.max {
            return Err(invalid(format!(
                "Memory exceeds the {}-byte limit ({} bytes). Merge and condense existing entries before saving.",
                self.max,
                content.len()
            )));
        }
        let dir = self.path.parent().ok_or_else(unsafe_path)?;
        directory(dir.parent().ok_or_else(unsafe_path)?, true)?;
        directory(dir, true)?;
        drop(checked_file(&self.path)?);
        let temp = dir.join(format!(".{:032x}.tmp", rand::random::<u128>()));
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io_error)?;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(io_error)?;
        let result = file
            .write_all(content.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = result.and_then(|_| fs::rename(&temp, &self.path)) {
            let _ = fs::remove_file(&temp);
            return Err(io_error(e));
        }
        Ok(self.result(content, timestamp(SystemTime::now())))
    }
}
