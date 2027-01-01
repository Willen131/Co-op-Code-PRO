//! Notification content is untrusted. Only a one-use ticket crosses the activation boundary.
use crate::DesktopOsError;
use std::sync::Arc;

pub struct ThreadToast {
    pub tag: String,
    pub title: String,
    pub body: String,
    pub source: String,
    pub open_label: String,
}

fn check_tag(tag: &str) -> Result<(), DesktopOsError> {
    if tag.len() != 16 || !tag.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DesktopOsError::InvalidArgument("notification tag"));
    }
    Ok(())
}

/// Call on the desktop host's long-lived COM apartment, so the notification center
/// can activate a minimized or tray window after the popup has timed out.
pub fn show_thread_toast(
    input: ThreadToast,
    activated: Arc<dyn Fn() + Send + Sync>,
    failed: Arc<dyn Fn() + Send + Sync>,
) -> Result<(), DesktopOsError> {
    check_tag(&input.tag)?;
    if input.title.trim().is_empty() || input.open_label.trim().is_empty() {
        return Err(DesktopOsError::InvalidArgument("notification label"));
    }
    #[cfg(windows)]
    {
        crate::native::toast::show(input, activated, failed)
    }
    #[cfg(not(windows))]
    {
        drop((activated, failed));
        Err(DesktopOsError::PlatformUnsupported {
            capability: "thread notifications".to_owned(),
        })
    }
}

pub fn dismiss_thread_toast(tag: &str) -> Result<(), DesktopOsError> {
    check_tag(tag)?;
    #[cfg(windows)]
    {
        crate::native::toast::dismiss(tag)
    }
    #[cfg(not(windows))]
    Err(DesktopOsError::PlatformUnsupported {
        capability: "thread notifications".to_owned(),
    })
}

#[cfg(any(windows, test))]
fn xml_text(text: &str, max_chars: usize) -> String {
    let mut escaped = String::new();
    for ch in text.chars().take(max_chars) {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\n' | '\r' | '\t' => escaped.push(' '),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => escaped.push('\u{fffd}'),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(any(windows, test))]
impl ThreadToast {
    pub(crate) fn xml(&self, ticket: u128, icon: &str) -> String {
        let title = xml_text(&self.title, 128);
        let body = xml_text(&self.body, 512);
        let source = xml_text(&self.source, 128);
        let open = xml_text(&self.open_label, 48);
        let icon = xml_text(icon, 2_048);
        format!(
            concat!(
                r#"<toast launch="{0:032x}"><visual><binding template="ToastGeneric">"#,
                r#"<image placement="appLogoOverride" src="{1}"/>"#,
                r#"<text>{2}</text><text>{3}</text><text placement="attribution">{4}</text>"#,
                r#"</binding></visual><actions><action content="{5}" arguments="{0:032x}" "#,
                r#"activationType="foreground"/></actions><audio silent="true"/></toast>"#
            ),
            ticket, icon, title, body, source, open
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escapes_each_field_and_limits_unicode_before_encoding() {
        let attack = r#""'&></text><action content="injected"/>"#;
        let payload = ThreadToast {
            tag: "0123456789abcdef".into(),
            title: format!("{attack}\0\u{ffff}"),
            body: format!("{}overflow", "🌲".repeat(512)),
            source: attack.into(),
            open_label: attack.into(),
        };
        let xml = payload.xml(13, attack);
        assert_eq!(xml.matches("&quot;&apos;&amp;&gt;&lt;/text&gt;").count(), 4);
        assert_eq!(xml.matches("<action ").count(), 1);
        assert_eq!(xml.matches("0000000000000000000000000000000d").count(), 2);
        assert_eq!(xml.matches('🌲').count(), 512);
        assert!(xml.contains("��"));
        assert!(!xml.contains("overflow"));
        assert!(!xml.contains(&payload.tag));
        assert_eq!(xml_text("a&b", 2), "a&amp;");
    }

    #[test]
    fn rejects_tags_outside_the_native_scope() {
        assert!(check_tag("0123456789abcdef").is_ok());
        for tag in ["", "bad", "0123456789abcde!", "0123456789abcdef0"] {
            assert!(check_tag(tag).is_err());
        }
    }
}
