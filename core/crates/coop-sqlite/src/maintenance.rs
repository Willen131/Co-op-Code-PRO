//! Whole-file maintenance runs between write batches while the owner lock is held.
use crate::{SqliteError,backup,migrations::Schema};
use rusqlite::Connection;
use std::path::Path;

fn refuse(reason:&str)->SqliteError{
    SqliteError::WriteRejected{reason:reason.into()}
}

pub(crate) fn compact(db:&mut Connection)->Result<u32,SqliteError>{
    let mode:u32=db.query_row("PRAGMA auto_vacuum",[],|r|r.get(0))?;
    if mode!=0{return Err(refuse("database already shrinks automatically"));}
    let size:u64=db.query_row("PRAGMA page_size",[],|r|r.get(0))?;
    let count:u64=db.query_row("PRAGMA page_count",[],|r|r.get(0))?;
    let free:u32=db.query_row("PRAGMA freelist_count",[],|r|r.get(0))?;
    let path=Path::new(db.path().ok_or_else(||refuse("missing database path"))?).canonicalize()?;
    let parent=path.parent().ok_or_else(||refuse("missing database directory"))?;
    let needed=count.saturating_sub(u64::from(free)).saturating_mul(size).saturating_mul(22).div_ceil(10);
    if backup::available_space(parent)? < needed {return Err(refuse("not enough free space for VACUUM"));}
    let search=db.table_exists("orchestration_v2_message_search")?;
    db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM")?;
    if search {
        let tx=db.transaction()?;
        tx.execute_batch("INSERT INTO orchestration_v2_message_search(orchestration_v2_message_search) VALUES ('delete-all')")?;
        tx.execute_batch(include_str!("migrations/refill.sql"))?;
        tx.commit()?;
    }
    let busy:bool=db.query_row("PRAGMA wal_checkpoint(TRUNCATE)",[],|r|r.get(0))?;
    if busy {return Err(SqliteError::Busy);}
    Ok(free)
}
