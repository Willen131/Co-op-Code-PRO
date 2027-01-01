use super::*;

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn stale_second_write_restores_original_entry_and_keeps_concurrent_change()
-> Result<(), Box<dyn std::error::Error>> {
    let dir =
        Dir(std::env::temp_dir().join(format!("direct-edit-{}", crate::auth::random_hex(12))));
    fs::create_dir(&dir.0)?;
    let root = dir.0.canonicalize()?;
    let a = root.join("a");
    let b = root.join("b");
    fs::write(&a, b"before")?;
    fs::write(&b, b"changed")?;
    {
        let mut tx = EditTransaction::default();
        let op = |abs| DiskOp::Write {
            abs,
            new_bytes: b"new".to_vec(),
            prev: Some(b"before".to_vec()),
        };
        tx.apply(&root, op(a.clone()))?;
        assert_eq!(fs::read(&a)?, b"new");
        assert!(tx.apply(&root, op(b.clone())).is_err());
    }
    assert_eq!(fs::read(&a)?, b"before");
    assert_eq!(fs::read(&b)?, b"changed");
    assert_eq!(fs::read_dir(root)?.count(), 2);
    Ok(())
}

#[test]
fn readonly_replacements_follow_moves_and_leave_no_backups()
-> Result<(), Box<dyn std::error::Error>> {
    let dir =
        Dir(std::env::temp_dir().join(format!("direct-edit-{}", crate::auth::random_hex(12))));
    fs::create_dir(&dir.0)?;
    let root = dir.0.canonicalize()?;
    let a = root.join("a");
    let b = root.join("b");
    fs::write(&a, b"original")?;
    let mut permissions = a.metadata()?.permissions();
    permissions.set_readonly(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o500);
    }
    fs::set_permissions(&a, permissions)?;
    let permissions = a.metadata()?.permissions();
    let write = |abs, prev: &[u8], next: &[u8]| DiskOp::Write {
        abs,
        new_bytes: next.to_vec(),
        prev: Some(prev.to_vec()),
    };
    for commit in [false, true] {
        let mut tx = EditTransaction::default();
        tx.apply(&root, write(a.clone(), b"original", b"first"))?;
        #[cfg(windows)]
        assert!(!a.metadata()?.permissions().readonly());
        #[cfg(unix)]
        assert_eq!(a.metadata()?.permissions(), permissions);
        tx.apply(
            &root,
            DiskOp::Move {
                from: a.clone(),
                to: b.clone(),
            },
        )?;
        tx.apply(&root, write(b.clone(), b"first", b"last"))?;
        if commit {
            tx.commit();
            assert_eq!(fs::read(&b)?, b"last");
            assert_eq!(b.metadata()?.permissions(), permissions);
        } else {
            drop(tx);
            assert_eq!(fs::read(&a)?, b"original");
            assert_eq!(a.metadata()?.permissions(), permissions);
        }
        assert_eq!(fs::read_dir(&root)?.count(), 1);
    }
    let mut tx = EditTransaction::default();
    tx.apply(
        &root,
        DiskOp::Delete {
            abs: b,
            prev: b"last".to_vec(),
        },
    )?;
    tx.commit();
    assert_eq!(fs::read_dir(&root)?.count(), 0);
    Ok(())
}

#[cfg(windows)]
#[test]
fn readonly_cleanup_restores_attributes_on_failure_and_rejects_hardlinks() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir =
        Dir(std::env::temp_dir().join(format!("direct-edit-{}", crate::auth::random_hex(12))));
    fs::create_dir(&dir.0)?;
    let path = dir.0.join("backup");
    fs::write(&path, b"protected")?;
    let mut permissions = path.metadata()?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions)?;
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&path)?;
    let cleanup = || remove_readonly(&path, io::ErrorKind::PermissionDenied.into());
    assert!(cleanup().is_err());
    assert!(path.metadata()?.permissions().readonly());
    drop(locked);

    let link = dir.0.join("other");
    fs::hard_link(&path, &link)?;
    assert!(cleanup().is_err());
    assert!(link.metadata()?.permissions().readonly());
    assert_eq!(fs::read(&path)?, b"protected");
    Ok(())
}
