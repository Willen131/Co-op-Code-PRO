//! @layer workspace tooling
//! @purpose Compare two offline SQLite snapshots after migrations.
//! @invariants Read only. Only named Rust performance indexes can extend the reference.
//! @public-surface cargo xtask schema <reference> <current>

use crate::{Error, Result};
use rusqlite::{Connection, OpenFlags};
use std::{collections::BTreeMap, path::Path};

type Catalog = BTreeMap<(String, String), String>;

fn catalog(db: &Connection) -> Result<Catalog> {
    let mut items = Catalog::new();
    let mut stmt = db.prepare(
        "SELECT type,name,sql FROM sqlite_schema
        WHERE name NOT GLOB 'sqlite_*' OR type='index' ORDER BY type,name",
    )?;
    let mut rows = stmt.query([])?;
    let spaces = regex::Regex::new(r#"'(?:[^']|'')*'|"(?:[^"]|"")*"|\s+"#)?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let name: String = row.get(1)?;
        let sql: Option<String> = row.get(2)?;
        let value = if kind == "table" {
            db.query_row("SELECT json_array(
                (SELECT json_group_array(json_array(cid,name,type,\"notnull\",dflt_value,pk,hidden) ORDER BY cid)
                    FROM pragma_table_xinfo(?1)),
                (SELECT json_group_array(json_array(id,seq,\"table\",\"from\",\"to\",on_update,on_delete,match) ORDER BY id,seq)
                    FROM pragma_foreign_key_list(?1)),
                (SELECT json_array(type,wr,strict) FROM pragma_table_list WHERE name=?1 AND schema='main'))",
                [&name], |r| r.get::<_,String>(0))?
        } else {
            let raw = sql.unwrap_or_default();
            let mut ddl = spaces
                .replace_all(&raw, |caps: &regex::Captures<'_>| {
                    if caps[0].trim().is_empty() {
                        String::new()
                    } else {
                        caps[0].to_owned()
                    }
                })
                .into_owned();
            if kind == "index" {
                let columns = db.query_row("SELECT json_group_array(json_array(seqno,cid,name,desc,coll,key) ORDER BY seqno)
                    FROM pragma_index_xinfo(?1)", [&name], |r| r.get::<_,String>(0))?;
                ddl.push_str(&columns);
            }
            ddl
        };
        items.insert((kind, name), value);
    }
    Ok(items)
}

fn compare(reference: Catalog, mut current: Catalog) -> Result<()> {
    let mut mismatch = Vec::new();
    for (key, old) in &reference {
        if current.remove(key).as_ref() != Some(old) {
            mismatch.push(format!("missing or changed {} {}", key.0, key.1));
        }
    }
    let additions = include_str!("../../crates/coop-sqlite/src/migrations/indexes_covering.sql");
    for (kind, name) in current.keys() {
        if kind != "index"
            || !additions.lines().any(|line| {
                line.strip_prefix("CREATE INDEX IF NOT EXISTS ")
                    .is_some_and(|rest| rest.trim() == name)
            })
        {
            mismatch.push(format!("unexpected {kind} {name}"));
        }
    }
    if !mismatch.is_empty() {
        return Err(Error::Check(mismatch.join("\n")));
    }
    let count = |ty: &str| {
        reference
            .keys()
            .filter(|(kind, name)| kind == ty && !name.starts_with("sqlite_"))
            .count()
    };
    println!(
        "schema: {} tables (columns, foreign keys, flags), {} named indexes, {} triggers, {} additional performance indexes",
        count("table"),
        count("index"),
        count("trigger"),
        current.len()
    );
    Ok(())
}

pub(super) fn check(reference: &Path, current: &Path) -> Result<()> {
    if reference.canonicalize()? == current.canonicalize()? {
        return Err(Error::Check("expected distinct snapshots".into()));
    }
    let open = |p: &Path| -> Result<Catalog> {
        let db = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.execute_batch("PRAGMA query_only=ON; BEGIN")?;
        let rows = catalog(&db)?;
        if rows.is_empty() {
            return Err(Error::Check("empty database".into()));
        }
        Ok(rows)
    };
    compare(open(reference)?, open(current)?)
}

#[cfg(test)]
#[test]
fn detects_column_foreign_key_index_and_trigger_drift() -> Result<()> {
    let create = "CREATE TABLE parent(id INTEGER PRIMARY KEY);
        CREATE TABLE child(id INTEGER PRIMARY KEY, p INTEGER REFERENCES parent(id) ON DELETE CASCADE, title TEXT NOT NULL);
        CREATE INDEX child_title ON child(title DESC);
        CREATE TRIGGER cleaned AFTER DELETE ON child BEGIN DELETE FROM parent WHERE id=old.p; END;";
    let base = Connection::open_in_memory()?;
    base.execute_batch(create)?;
    for (old, new) in [
        ("NOT NULL", ""),
        ("CASCADE", "SET NULL"),
        ("DESC", "ASC"),
        ("old.p", "old.id"),
    ] {
        let changed = Connection::open_in_memory()?;
        changed.execute_batch(&create.replace(old, new))?;
        assert!(compare(catalog(&base)?, catalog(&changed)?).is_err());
    }
    Ok(())
}
