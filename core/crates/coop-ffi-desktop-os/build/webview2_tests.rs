use super::webview2;
use std::{env, fs, io};

#[test]
fn offline_package_must_exist_and_match_the_pin() -> io::Result<()> {
    let root = env::temp_dir().join(format!("webview2-test-{}", std::process::id()));
    fs::create_dir(&root)?;
    let package = root.join("sdk.nupkg");
    let missing = webview2::ensure_package(&package, false);
    assert!(matches!(missing, Err(e) if e.kind() == io::ErrorKind::NotFound));
    fs::write(&package, b"bad package")?;
    let invalid = webview2::ensure_package(&package, true);
    assert!(matches!(invalid, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    assert_eq!(fs::read(package)?, b"bad package");
    fs::remove_dir_all(root)
}
