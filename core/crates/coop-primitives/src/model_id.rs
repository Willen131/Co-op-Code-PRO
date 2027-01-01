//! Match formatting variants without rewriting provider namespaces or version digits.
pub fn fold(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '-' | '_' | ' ' | '.'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn diagnostic_id(raw: &str) -> String {
    raw.chars()
        .take(128)
        .filter(|c| !c.is_control() && *c != '`')
        .collect()
}

pub const ACP_TIERS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];
/// Used only when the provider did not identify a current variant for this family.
pub const ACP_DEFAULT_TIERS: &[&str] = &["high", "medium", "low", "xhigh", "minimal", "max"];

/// A tier is a complete final segment. Never strip vendor or model-family names.
pub fn split_acp_tier(id: &str) -> Option<(&str, &str)> {
    let (base, level) = id.rsplit_once('-')?;
    (!base.is_empty() && ACP_TIERS.contains(&level)).then_some((base, level))
}

/// Opaque vendor values can match exactly, but cannot participate in a downgrade.
pub fn compatible_tier<'a>(
    requested: &str,
    choices: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let rank = |value: &str| ACP_TIERS.iter().position(|level| *level == value);
    let ceiling = rank(requested);
    let mut lower = None;
    for value in choices {
        if value == requested {
            return Some(value);
        }
        if let (Some(index), Some(limit)) = (rank(value), ceiling)
            && index < limit
            && lower.is_none_or(|(best, _)| index > best)
        {
            lower = Some((index, value));
        }
    }
    lower.map(|(_, value)| value)
}
