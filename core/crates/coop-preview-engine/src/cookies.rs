//! Import an explicitly selected, offline profile snapshot into the chosen preview store.
use rusqlite::{Connection, OpenFlags, Row};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("profile import requires consent and a stopped source browser")]
    Consent,
    #[error("app-bound encryption is unsupported")]
    AppBound,
    #[error("cookie snapshot is unavailable or incompatible")]
    Database(#[from] rusqlite::Error),
    #[error("the preview store could not persist the import")]
    Flush,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    Firefox,
    Helium,
    Chromium,
}

pub struct ProfileSnapshot<'a> {
    pub database: &'a Path,
    pub browser: Browser,
    pub app_bound: bool,
    pub approved: bool,
    pub browser_running: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Unspecified,
    None,
    Lax,
    Strict,
}

// Deliberately omit Debug and serialization for cookie values.
pub struct Cookie {
    pub host: String,
    pub host_only: bool,
    pub path: String,
    pub name: String,
    pub value: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<i64>,
    pub same_site: SameSite,
}

pub trait CookieStore {
    fn insert(&mut self, cookie: Cookie) -> bool;
    fn flush(&mut self) -> Result<(), ImportError>;
}

/// The approved desktop helper retains the key and validates the domain binding.
/// Refused unlocks must return Consent. Missing support can skip individual rows.
pub trait ProfileUnlock {
    fn lookup_libsecret(&mut self, browser: Browser) -> Result<bool, ImportError>;
    fn legacy_value(
        &mut self,
        host: &str,
        schema: i64,
        encrypted: &[u8],
    ) -> Result<Option<String>, ImportError>;
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub imported: usize,
    pub skipped: usize,
    pub app_bound_rows: usize,
    pub skipped_domains: Vec<String>,
}

impl ImportReport {
    fn skip(&mut self, host: String) {
        self.skipped += 1;
        if self.skipped_domains.len() < 20 && !self.skipped_domains.contains(&host) {
            self.skipped_domains.push(host);
        }
    }
}

pub fn import_snapshot(
    snapshot: &ProfileSnapshot<'_>,
    store: &mut dyn CookieStore,
    unlock: Option<&mut dyn ProfileUnlock>,
) -> Result<ImportReport, ImportError> {
    if !snapshot.approved || snapshot.browser_running {
        return Err(ImportError::Consent);
    }
    if snapshot.app_bound && snapshot.browser != Browser::Firefox {
        return Err(ImportError::AppBound);
    }
    let db = Connection::open_with_flags(
        snapshot.database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
    import(&db, snapshot.browser, store, unlock)
}

fn column(db: &Connection, table: &str, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name=?2 COLLATE NOCASE)",
        [table, name],
        |r| r.get(0),
    )
}

fn query(db: &Connection, firefox: bool) -> rusqlite::Result<(i64, String)> {
    if firefox {
        let version = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let raw = if (10..=14).contains(&version) {
            "rawSameSite"
        } else {
            "NULL"
        };
        return Ok((
            version,
            format!(
                "SELECT host,name,value,path,expiry,isSecure,isHttpOnly,sameSite,{raw},
            originAttributes,X'' FROM moz_cookies"
            ),
        ));
    }
    let version = if column(db, "meta", "key")? {
        db.query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key='version'",
            [],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let partition = if column(db, "cookies", "top_frame_site_key")? {
        "top_frame_site_key"
    } else {
        "''"
    };
    Ok((
        version,
        format!(
            "SELECT host_key,name,value,path,expires_utc,is_secure,is_httponly,samesite,
        NULL,{partition},encrypted_value FROM cookies"
        ),
    ))
}

fn read_cookie(row: &Row<'_>, host: &str, version: i64, firefox: bool) -> rusqlite::Result<Cookie> {
    let expiry: i64 = row.get(4)?;
    let same_site = match (row.get::<_, Option<i32>>(7)?, row.get::<_, Option<i32>>(8)?) {
        (Some(1), Some(0)) => SameSite::Unspecified,
        (Some(0), _) => SameSite::None,
        (Some(1), _) => SameSite::Lax,
        (Some(2), _) => SameSite::Strict,
        _ => SameSite::Unspecified,
    };
    let expires = if expiry <= 0 {
        None
    } else if !firefox {
        Some(expiry / 1_000_000 - 11_644_473_600)
    } else if version >= 16 {
        Some(expiry / 1000)
    } else {
        Some(expiry)
    };
    Ok(Cookie {
        host: host.trim_start_matches('.').into(),
        host_only: !host.starts_with('.'),
        name: row.get(1)?,
        value: row.get(2)?,
        path: row.get(3)?,
        secure: row.get(5)?,
        http_only: row.get(6)?,
        same_site,
        expires,
    })
}

fn import(
    db: &Connection,
    browser: Browser,
    store: &mut dyn CookieStore,
    mut unlock: Option<&mut dyn ProfileUnlock>,
) -> Result<ImportReport, ImportError> {
    let firefox = browser == Browser::Firefox;
    let (version, sql) = query(db, firefox)?;
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut report = ImportReport::default();
    let mut libsecret = None;
    while let Some(row) = rows.next()? {
        let host: String = row.get(0)?;
        if !row
            .get::<_, Option<String>>(9)?
            .is_some_and(|s| s.is_empty())
            || host.is_empty()
            || host.starts_with("..")
            || host.contains(['/', '@', '\\', '\0'])
        {
            report.skip(host);
            continue;
        }
        let mut cookie = read_cookie(row, &host, version, firefox)?;
        let encrypted: Vec<u8> = row.get(10)?;
        if encrypted.starts_with(b"v20") {
            report.app_bound_rows += 1;
            report.skip(host);
            continue;
        }
        if !encrypted.is_empty() {
            let Some(helper) = unlock.as_deref_mut() else {
                report.skip(host);
                continue;
            };
            if encrypted.starts_with(b"v11") {
                if libsecret.is_none() {
                    libsecret = Some(helper.lookup_libsecret(browser)?);
                }
                if libsecret != Some(true) {
                    report.skip(host);
                    continue;
                }
            }
            let Some(value) = helper.legacy_value(&host, version, &encrypted)? else {
                report.skip(host);
                continue;
            };
            cookie.value = value;
        }
        if !cookie.host.is_empty() && cookie.path.starts_with('/') && store.insert(cookie) {
            report.imported += 1;
        } else {
            report.skip(host);
        }
    }
    store.flush()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Store(Vec<Cookie>);
    impl CookieStore for Store {
        fn insert(&mut self, cookie: Cookie) -> bool {
            self.0.push(cookie);
            true
        }
        fn flush(&mut self) -> Result<(), ImportError> {
            Ok(())
        }
    }

    #[test]
    fn chromium_skips_partitions_and_app_bound_rows() -> Result<(), ImportError> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE cookies(host_key,name,value,path,expires_utc,is_secure,is_httponly,samesite,top_frame_site_key,encrypted_value);
            INSERT INTO cookies VALUES('.example.test','a','test','/',11644473601000000,1,1,2,'',X''),
            ('example.test','b','test','/',0,0,0,1,'partition',X''),
            ('example.test','c','','/',0,0,0,1,'',X'76323001');")?;
        let mut store = Store::default();
        let report = import(&db, Browser::Helium, &mut store, None)?;
        assert_eq!(
            (report.imported, report.skipped, report.app_bound_rows),
            (1, 2, 1)
        );
        let row = &store.0[0];
        assert!(!row.host_only && row.secure && row.http_only);
        assert_eq!(row.expires, Some(1));
        assert_eq!(row.same_site, SameSite::Strict);
        Ok(())
    }

    #[test]
    fn firefox_keeps_host_scope_and_declared_same_site() -> Result<(), ImportError> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("PRAGMA user_version=12;
            CREATE TABLE moz_cookies(host,name,value,path,expiry,isSecure,isHttpOnly,sameSite,rawSameSite,originAttributes);
            INSERT INTO moz_cookies VALUES('example.test','a','test','/',123000,1,1,1,0,''),
            ('example.test','b','test','/',123000,1,1,1,0,'private');")?;
        let mut store = Store::default();
        let report = import(&db, Browser::Firefox, &mut store, None)?;
        assert_eq!((report.imported, report.skipped), (1, 1));
        assert!(store.0[0].host_only);
        assert_eq!(store.0[0].same_site, SameSite::Unspecified);
        assert_eq!(store.0[0].expires, Some(123000));
        db.execute_batch("PRAGMA user_version=16;")?;
        import(&db, Browser::Firefox, &mut store, None)?;
        assert_eq!(store.0[1].expires, Some(123));
        assert_eq!(store.0[1].same_site, SameSite::Lax);
        Ok(())
    }
}
