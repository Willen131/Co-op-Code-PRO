//! Pure lexical path validation, Win32 reserved-name guards, and deterministic workspace segments
//! Zero filesystem I/O; deterministic across Windows, macOS, and Linux

use std::borrow::Cow;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};

use crate::error::PrimitivesError;

const MAX_WORKSPACE_SEGMENT_CHARS: usize = 80;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// One raw Explorer argument. Quote even paths without spaces because Explorer
/// interprets commas, and escape backslashes immediately before the closing quote.
pub fn explorer_path_argument(path: &str, select: bool) -> Option<String> {
    let path = path.replace('/', "\\");
    let bytes = path.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_alphabetic)
        || bytes.get(1..3) != Some(b":\\")
        || path[2..].contains([':', '"', '\0'])
    {
        return None;
    }
    let prefix = if select { "/select," } else { "" };
    let trailing = &path[path.trim_end_matches('\\').len()..];
    Some(format!(r#"{prefix}"{path}{trailing}""#))
}

/// Strips Win32 verbatim prefixes (`\\?\UNC\server\share` -> `\\server\share`, `\\?\C:\foo` -> `C:\foo`).
pub fn strip_win32_verbatim_prefix(path: &str) -> Cow<'_, str> {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return Cow::Borrowed(path);
    };
    if rest.len() >= 4 && rest.as_bytes()[..4].eq_ignore_ascii_case(b"UNC\\") {
        let mut unc = String::with_capacity(2 + (rest.len() - 4));
        unc.push_str(r"\\");
        unc.push_str(&rest[4..]);
        return Cow::Owned(unc);
    }
    Cow::Borrowed(rest)
}

/// Returns true if `segment` matches a Win32 reserved device name (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1..=COM9`, `LPT1..=LPT9`), case-insensitively, including extensions (`aux.txt`) or ADS (`nul:stream`).
pub fn is_windows_reserved_device_name(segment: &str) -> bool {
    let prefix = segment.split(['.', ':']).next().unwrap_or("");
    let stem = prefix.trim_end_matches(' ');
    let bytes = stem.as_bytes();
    match bytes.len() {
        3 => {
            bytes.eq_ignore_ascii_case(b"con")
                || bytes.eq_ignore_ascii_case(b"prn")
                || bytes.eq_ignore_ascii_case(b"aux")
                || bytes.eq_ignore_ascii_case(b"nul")
        }
        4 => {
            let head = &bytes[..3];
            let tail = bytes[3];
            (head.eq_ignore_ascii_case(b"com") || head.eq_ignore_ascii_case(b"lpt"))
                && matches!(tail, b'1'..=b'9')
        }
        _ => false,
    }
}

/// Exact port of `ReadOnlySandboxWorkspace.ts:15-37`.
/// Produces `[a-zA-Z0-9_-]` (up to 80 chars) + `-` + first 12 lowercase hex chars of
/// `SHA-256(trimmed_or_empty)`, mapping empty / `.` / `..` / Win32 reserved names to `thread-<12hex>`.
pub fn to_safe_workspace_segment(thread_id: &str) -> String {
    let trimmed = thread_id.trim();
    let mut sanitized = String::with_capacity(trimmed.len().min(MAX_WORKSPACE_SEGMENT_CHARS));
    let mut last_was_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            sanitized.push(ch);
            last_was_dash = false;
        } else if !last_was_dash {
            sanitized.push('-');
            last_was_dash = true;
        }
    }
    let trimmed_edges = sanitized.trim_matches(['-', '_']);
    let clipped = &trimmed_edges[..trimmed_edges.len().min(MAX_WORKSPACE_SEGMENT_CHARS)];
    let cleaned = clipped.trim_end_matches(['-', '_']);

    let hash_input = if trimmed.is_empty() { "empty" } else { trimmed };
    let digest = sha256_hex_12(hash_input.as_bytes());

    if cleaned.is_empty()
        || cleaned == "."
        || cleaned == ".."
        || is_windows_reserved_device_name(cleaned)
    {
        format!("thread-{digest}")
    } else {
        format!("{cleaned}-{digest}")
    }
}

fn sha256_hex_12(input: &[u8]) -> String {
    let hash = Sha256::digest(input);
    let mut out = String::with_capacity(12);
    for &byte in &hash[..6] {
        out.push(HEX_DIGITS[usize::from(byte >> 4)] as char);
        out.push(HEX_DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn has_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn validate_normal_segment(segment: &str) -> Result<(), PrimitivesError> {
    if segment.ends_with('.') || segment.ends_with(' ') {
        return Err(PrimitivesError::InvalidWindowsTrailingSegment {
            segment: segment.to_owned(),
        });
    }
    Ok(())
}

fn normalize_segments<'a>(
    raw: &str,
    parts: impl Iterator<Item = &'a str>,
    reject_reserved_win32: bool,
) -> Result<Vec<&'a str>, PrimitivesError> {
    let mut stack: Vec<&'a str> = Vec::new();
    for part in parts {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if stack.pop().is_none() {
                return Err(PrimitivesError::PathTraversal {
                    path: raw.to_owned(),
                });
            }
            continue;
        }
        validate_normal_segment(part)?;
        if reject_reserved_win32 && is_windows_reserved_device_name(part) {
            return Err(PrimitivesError::ReservedWindowsDeviceName {
                segment: part.to_owned(),
            });
        }
        stack.push(part);
    }
    Ok(stack)
}

/// Lexically validated and normalized path with Win32 verbatim prefixes stripped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CanonicalPath(String);

impl CanonicalPath {
    pub fn new(raw: impl AsRef<str>) -> Result<Self, PrimitivesError> {
        let raw = raw.as_ref();
        if raw.is_empty() {
            return Err(PrimitivesError::EmptyPath);
        }
        if raw.contains('\0') {
            return Err(PrimitivesError::PathContainsNul);
        }
        let stripped = strip_win32_verbatim_prefix(raw);
        if stripped.is_empty() {
            return Err(PrimitivesError::EmptyPath);
        }
        let normalized = if stripped.starts_with(r"\\") || stripped.starts_with("//") {
            let mut iter = stripped[2..].split(['/', '\\']).filter(|s| !s.is_empty());
            let (Some(server), Some(share)) = (iter.next(), iter.next()) else {
                return Err(PrimitivesError::EmptyPath);
            };
            validate_normal_segment(server)?;
            validate_normal_segment(share)?;
            let tail = normalize_segments(raw, iter, false)?;
            if tail.is_empty() {
                format!("//{server}/{share}")
            } else {
                format!("//{server}/{share}/{}", tail.join("/"))
            }
        } else if has_drive_prefix(&stripped) {
            let letter = stripped.as_bytes()[0].to_ascii_uppercase() as char;
            let after_colon = &stripped[2..];
            let (is_abs, rest) = if after_colon.starts_with('/') || after_colon.starts_with('\\') {
                (true, &after_colon[1..])
            } else {
                (false, after_colon)
            };
            let segs = normalize_segments(raw, rest.split(['/', '\\']), false)?;
            if is_abs {
                if segs.is_empty() {
                    format!("{letter}:/")
                } else {
                    format!("{letter}:/{}", segs.join("/"))
                }
            } else if segs.is_empty() {
                format!("{letter}:")
            } else {
                format!("{letter}:{}", segs.join("/"))
            }
        } else if stripped.starts_with('/') || stripped.starts_with('\\') {
            let segs = normalize_segments(raw, stripped[1..].split(['/', '\\']), false)?;
            format!("/{}", segs.join("/"))
        } else {
            let segs = normalize_segments(raw, stripped.split(['/', '\\']), false)?;
            if segs.is_empty() {
                String::from(".")
            } else {
                segs.join("/")
            }
        };
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    pub fn into_inner(self) -> String {
        self.0
    }

    pub fn join_rel(&self, rel: &WorkspaceRelPath) -> Self {
        if rel.as_str() == "." {
            return self.clone();
        }
        if self.0.ends_with('/') || self.0.ends_with(':') {
            Self(format!("{}{}", self.0, rel.as_str()))
        } else {
            Self(format!("{}/{}", self.0, rel.as_str()))
        }
    }
}

impl AsRef<str> for CanonicalPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl AsRef<Path> for CanonicalPath {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for CanonicalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for CanonicalPath {
    type Error = PrimitivesError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for CanonicalPath {
    type Error = PrimitivesError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for CanonicalPath {
    type Err = PrimitivesError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for CanonicalPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CanonicalPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(de::Error::custom)
    }
}

/// Pure lexically validated workspace-relative path using `/` separators.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkspaceRelPath(String);

impl WorkspaceRelPath {
    pub fn new(raw: impl AsRef<str>) -> Result<Self, PrimitivesError> {
        let raw = raw.as_ref();
        if raw.is_empty() {
            return Err(PrimitivesError::EmptyPath);
        }
        if raw.contains('\0') {
            return Err(PrimitivesError::PathContainsNul);
        }
        if raw.starts_with('/') || raw.starts_with('\\') || has_drive_prefix(raw) {
            return Err(PrimitivesError::AbsoluteWorkspacePath {
                path: raw.to_owned(),
            });
        }
        let segs = normalize_segments(raw, raw.split(['/', '\\']), true)?;
        if segs.is_empty() {
            Ok(Self(String::from(".")))
        } else {
            Ok(Self(segs.join("/")))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl AsRef<str> for WorkspaceRelPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl AsRef<Path> for WorkspaceRelPath {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for WorkspaceRelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for WorkspaceRelPath {
    type Error = PrimitivesError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for WorkspaceRelPath {
    type Error = PrimitivesError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for WorkspaceRelPath {
    type Err = PrimitivesError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl Serialize for WorkspaceRelPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for WorkspaceRelPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_win32_verbatim_prefix_handles_drive_unc_and_plain() {
        assert_eq!(strip_win32_verbatim_prefix(r"\\?\C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(
            strip_win32_verbatim_prefix(r"\\?\UNC\server\share\dir"),
            r"\\server\share\dir"
        );
        assert_eq!(
            strip_win32_verbatim_prefix(r"\\?\unc\srv\shr"),
            r"\\srv\shr"
        );
        assert_eq!(strip_win32_verbatim_prefix("/usr/local/bin"), "/usr/local/bin");
    }

    #[test]
    fn windows_reserved_device_names_detected_across_variants() {
        for name in [
            "CON", "con", "PRN", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9",
            "aux.txt", "nul:stream", "CON .log", "Lpt3.tar.gz", "prn:ads",
        ] {
            assert!(is_windows_reserved_device_name(name), "expected reserved: {name}");
        }
        for safe in ["COM0", "LPT0", "COM10", "console", "null", "auxiliary", "my_con.txt", ""] {
            assert!(!is_windows_reserved_device_name(safe), "expected safe: {safe}");
        }
    }

    #[test]
    fn safe_workspace_segment_resists_case_collisions_and_reserved_names() {
        let upper = to_safe_workspace_segment("ThreadA");
        let lower = to_safe_workspace_segment("threada");
        assert_eq!(upper, "ThreadA-1ceb5f18947b");
        assert_eq!(lower, "threada-459ddbe5a9ca");
        assert_ne!(upper.to_ascii_lowercase(), lower.to_ascii_lowercase());

        // Exact parity with Node crypto SHA-256("empty") and SHA-256("CON").
        assert_eq!(to_safe_workspace_segment("   "), "thread-2e1cfa82b035");
        assert_eq!(to_safe_workspace_segment("CON"), "thread-a3dbc4b644a9");
        assert!(to_safe_workspace_segment("..").starts_with("thread-"));
        assert!(to_safe_workspace_segment(".").starts_with("thread-"));

        let long_id = format!("{}___tail", "a".repeat(90));
        let seg = to_safe_workspace_segment(&long_id);
        let (prefix, digest) = seg.rsplit_once('-').unwrap_or(("", ""));
        assert_eq!(prefix.len(), 80);
        assert_eq!(digest.len(), 12);
        assert!(digest.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    }

    #[test]
    fn canonical_and_workspace_rel_paths_enforce_lexical_invariants()
    -> Result<(), Box<dyn std::error::Error>> {
        let cp = CanonicalPath::new(r"\\?\c:\Users\dev\repo\sub\..\file.rs")?;
        assert_eq!(cp.as_str(), "C:/Users/dev/repo/file.rs");
        let unc = CanonicalPath::new(r"\\?\UNC\srv\share\a\..\b")?;
        assert_eq!(unc.as_str(), "//srv/share/b");
        assert_eq!(CanonicalPath::new(""), Err(PrimitivesError::EmptyPath));
        assert_eq!(CanonicalPath::new("a\0b"), Err(PrimitivesError::PathContainsNul));
        assert!(matches!(
            CanonicalPath::new("/a/../../b"),
            Err(PrimitivesError::PathTraversal { .. })
        ));
        assert!(matches!(
            CanonicalPath::new("/tmp/bad."),
            Err(PrimitivesError::InvalidWindowsTrailingSegment { .. })
        ));
        assert!(matches!(
            CanonicalPath::new("/tmp/bad "),
            Err(PrimitivesError::InvalidWindowsTrailingSegment { .. })
        ));

        let rel = WorkspaceRelPath::new(r"src\sub\..\lib.rs")?;
        assert_eq!(rel.as_str(), "src/lib.rs");
        assert_eq!(cp.join_rel(&rel).as_str(), "C:/Users/dev/repo/file.rs/src/lib.rs");
        for bad_abs in ["/etc/passwd", r"\windows\sys", "C:/foo", "d:bar"] {
            assert!(matches!(
                WorkspaceRelPath::new(bad_abs),
                Err(PrimitivesError::AbsoluteWorkspacePath { .. })
            ));
        }
        assert!(matches!(
            WorkspaceRelPath::new("../escape"),
            Err(PrimitivesError::PathTraversal { .. })
        ));
        assert!(matches!(
            WorkspaceRelPath::new("dir/aux.txt"),
            Err(PrimitivesError::ReservedWindowsDeviceName { .. })
        ));
        assert!(matches!(
            WorkspaceRelPath::new("dir/file."),
            Err(PrimitivesError::InvalidWindowsTrailingSegment { .. })
        ));
        let json = serde_json::to_string(&rel)?;
        let roundtrip: WorkspaceRelPath = serde_json::from_str(&json)?;
        assert_eq!(roundtrip, rel);
        assert!(serde_json::from_str::<WorkspaceRelPath>("\"../escape\"").is_err());
        Ok(())
    }
}
