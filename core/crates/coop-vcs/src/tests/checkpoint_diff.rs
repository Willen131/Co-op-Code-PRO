use super::{TempDir, TestResult, VcsEngine, fs, git_cmd, init_repo, parse_raw_numstat_z};
use crate::DiffFileKind::{Added, Deleted, Modified, Renamed};

#[tokio::test]
async fn checkpoint_diff_detects_renames_even_when_disabled_in_git_config() -> TestResult {
    let tmp = TempDir::new("diff-kinds")?;
    let repo = tmp.path();
    init_repo(repo)?;
    git_cmd(repo, &["config", "diff.renames", "false"])?;
    let old = " 原始 name.txt";
    let new = " 新 name.txt";
    fs::write(repo.join(old), "first line\nsecond line\nthird line\n")?;
    fs::write(repo.join("removed.txt"), "removed\n")?;
    fs::write(repo.join("gone.bin"), [0, 1, 2])?;
    let engine = VcsEngine::new();
    let before = engine.capture_checkpoint(repo, "diff", 0).await?;

    fs::rename(repo.join(old), repo.join(new))?;
    fs::write(
        repo.join(new),
        "first line\nsecond line\nthird line\nmore\n",
    )?;
    fs::remove_file(repo.join("removed.txt"))?;
    fs::remove_file(repo.join("gone.bin"))?;
    fs::write(repo.join("README.md"), "hello\nappended\n")?;
    fs::write(repo.join("added.txt"), "new\n")?;
    fs::write(repo.join("empty.txt"), "")?;
    fs::write(repo.join("new.bin"), [0, 3, 4])?;
    let after = engine.capture_checkpoint(repo, "diff", 1).await?;

    let diff = engine
        .diff_checkpoints(repo, &before.checkpoint_ref, &after.checkpoint_ref)
        .await?;
    let expected = [
        (new, Renamed, Some(old), Some(1), Some(0)),
        ("README.md", Modified, None, Some(1), Some(0)),
        ("removed.txt", Deleted, None, Some(0), Some(1)),
        ("added.txt", Added, None, Some(1), Some(0)),
        ("empty.txt", Added, None, Some(0), Some(0)),
        ("gone.bin", Deleted, None, None, None),
        ("new.bin", Added, None, None, None),
    ];
    assert_eq!(diff.files.len(), expected.len());
    for (path, kind, old_path, ins, del) in expected {
        let file = diff.files.iter().find(|f| f.path == path).ok_or(path)?;
        assert_eq!(file.kind, kind, "{path}");
        assert_eq!(file.old_path.as_deref(), old_path, "{path}");
        assert_eq!((file.insertions, file.deletions), (ins, del), "{path}");
        assert_eq!(file.binary, ins.is_none(), "{path}");
    }
    assert_eq!((diff.total_insertions, diff.total_deletions), (3, 1));
    assert!(diff.raw_numstat.is_empty());
    Ok(())
}

#[test]
fn checkpoint_diff_preserves_control_characters_and_binary_rename() -> TestResult {
    let output = concat!(
        ":100644 100644 abc abc R100\0:old\tname \0 new\nname\0",
        ":100644 120000 abc def T\0 a\tb\n \0",
        "1\t2\t a\tb\n \0",
        "-\t-\t\0:old\tname \0 new\nname\0",
    );
    let (files, ins, del) = parse_raw_numstat_z(output)?;
    assert_eq!((ins, del), (1, 2));
    assert_eq!(files[0].path, " a\tb\n ");
    assert_eq!(files[0].kind, Modified);
    assert_eq!(files[1].path, " new\nname");
    assert_eq!(files[1].old_path.as_deref(), Some(":old\tname "));
    assert_eq!(files[1].kind, Renamed);
    assert!(files[1].binary);
    Ok(())
}

#[test]
fn checkpoint_diff_rejects_inconsistent_or_truncated_output() -> TestResult {
    assert_eq!(parse_raw_numstat_z("")?, (vec![], 0, 0));
    let raw = ":100644 100644 abc abc R100\0old\0new\0";
    for stats in [
        "",
        "0\t0\tnew\0",
        "0\t0\t\0other\0new\0",
        "0\t0\t\0old\0new",
    ] {
        assert!(parse_raw_numstat_z(&format!("{raw}{stats}")).is_err());
    }
    Ok(())
}
