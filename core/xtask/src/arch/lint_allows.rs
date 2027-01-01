//! Enforce workspace denies in handwritten Rust, before external macros such as
//! tokio::test expand and introduce their own local lint attributes.
use crate::{Error, Result};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::{fs, path::Path};
use syn::ext::IdentExt;

pub(super) fn check(root: &Path) -> Result<()> {
    let mut dirs = vec![root.join("core")];
    let mut errors = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                // A source module can also be named target.
                if entry.file_name() != "target" || !path.join("CACHEDIR.TAG").is_file() {
                    dirs.push(path);
                }
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("rs"))
            {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                scan(&rel, &fs::read_to_string(&path)?, &mut errors)?;
            }
        }
    }
    if errors.is_empty() {
        return Ok(());
    }
    errors.sort();
    Err(Error::Check(errors.join("\n")))
}

fn scan(rel: &str, source: &str, errors: &mut Vec<String>) -> Result<()> {
    if !source.contains("clippy") || !(source.contains("allow") || source.contains("expect")) {
        return Ok(());
    }
    let tokens = source.parse::<TokenStream>().map_err(|e| {
        Error::Check(format!(
            "{rel}:{}: cannot inspect lint attributes: {e}",
            e.span().start().line
        ))
    })?;
    visit(tokens, rel, errors);
    Ok(())
}

fn punct(token: &TokenTree, ch: char) -> bool {
    matches!(token, TokenTree::Punct(p) if p.as_char() == ch)
}

// Walk token trees so attributes inside macro_rules! bodies and inactive cfg
// branches are visible, while comments and strings cannot become attributes.
fn visit(tokens: TokenStream, rel: &str, errors: &mut Vec<String>) {
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        if punct(&token, '#') {
            tokens.next_if(|t| punct(t, '!'));
            if let Some(TokenTree::Group(group)) = tokens.peek()
                && group.delimiter() == Delimiter::Bracket
            {
                attribute(&group.stream().into_iter().collect::<Vec<_>>(), rel, errors);
            }
        } else if let TokenTree::Group(group) = token {
            visit(group.stream(), rel, errors);
        }
    }
}

fn attribute(tokens: &[TokenTree], rel: &str, errors: &mut Vec<String>) {
    let [TokenTree::Ident(name), TokenTree::Group(args)] = tokens else {
        return;
    };
    let name = name.unraw();
    if name != "allow" && name != "expect" && name != "cfg_attr" {
        return;
    }
    let args = args.stream().into_iter().collect::<Vec<_>>();
    let items = args.split(|t| punct(t, ','));
    if name == "cfg_attr" {
        for attr in items.skip(1) {
            attribute(attr, rel, errors);
        }
        return;
    }
    for item in items {
        let [TokenTree::Ident(tool), a, b, TokenTree::Ident(lint)] = item else {
            continue;
        };
        if tool.unraw() != "clippy" || !punct(a, ':') || !punct(b, ':') {
            continue;
        }
        let line = lint.span().start().line;
        let lint = lint.unraw().to_string();
        // The restriction group includes every lint denied by this workspace.
        if matches!(
            lint.as_str(),
            "unwrap_used" | "expect_used" | "todo" | "unimplemented" | "dbg_macro" | "restriction"
        ) {
            errors.push(format!("{rel}:{line}: forbidden {name}(clippy::{lint})"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_each_lint_at_its_source_line_in_tests() -> Result<()> {
        let source = r#"#![allow(dead_code,
            clippy /* gap */ :: unwrap_used,
            clippy::expect_used, reason = "test")]
        #[cfg(test)]
        mod tests {
            #[cfg_attr(all(test, unix), inline,
                cfg_attr(feature = "x", allow(clippy::todo, clippy::unimplemented)),
                allow(clippy::dbg_macro),
            )]
            #[test]
            fn sample() {}
        }"#;
        let mut errors = Vec::new();
        scan("core/tests/sample.rs", source, &mut errors)?;
        assert_eq!(
            errors,
            [
                "core/tests/sample.rs:2: forbidden allow(clippy::unwrap_used)",
                "core/tests/sample.rs:3: forbidden allow(clippy::expect_used)",
                "core/tests/sample.rs:7: forbidden allow(clippy::todo)",
                "core/tests/sample.rs:7: forbidden allow(clippy::unimplemented)",
                "core/tests/sample.rs:8: forbidden allow(clippy::dbg_macro)",
            ]
        );
        Ok(())
    }

    #[test]
    fn catches_literal_attributes_in_macro_bodies() -> Result<()> {
        let mut errors = Vec::new();
        scan(
            "build.rs",
            "macro_rules! m { () => { #[r#allow(r#clippy::r#todo)] fn f() {} } }",
            &mut errors,
        )?;
        assert_eq!(errors, ["build.rs:1: forbidden allow(clippy::todo)"]);
        Ok(())
    }

    #[test]
    fn catches_expect_without_allow_in_test_sources() -> Result<()> {
        let source = r#"#![expect(clippy::unwrap_used, reason = "fixture")]
            #[cfg(test)]
            mod tests {
                #[cfg_attr(test, cfg_attr(unix, r#expect(r#clippy::r#expect_used)))]
                #[test]
                fn sample() {}
            }"#;
        let mut errors = Vec::new();
        scan("core/src/helper_tests.rs", source, &mut errors)?;
        assert_eq!(
            errors,
            [
                "core/src/helper_tests.rs:1: forbidden expect(clippy::unwrap_used)",
                "core/src/helper_tests.rs:4: forbidden expect(clippy::expect_used)",
            ]
        );
        Ok(())
    }

    #[test]
    fn catches_group_suppression_in_test_macros() -> Result<()> {
        let source = r#"macro_rules! sample {
            () => {
                #[allow(clippy::restriction)]
                #[cfg_attr(test, expect(clippy::restriction))]
                #[test]
                fn sample() {}
            }
        }"#;
        let mut errors = Vec::new();
        scan("core/tests/sample.rs", source, &mut errors)?;
        assert_eq!(
            errors,
            [
                "core/tests/sample.rs:3: forbidden allow(clippy::restriction)",
                "core/tests/sample.rs:4: forbidden expect(clippy::restriction)",
            ]
        );
        Ok(())
    }

    #[test]
    fn ignores_comments_literals_predicates_and_other_attributes() -> Result<()> {
        let source = r##"
            // #![allow(clippy::expect_used)]
            /* #[cfg_attr(test, allow(clippy::unwrap_used))] */
            #[doc = "#[allow(clippy::todo)]"]
            #[cfg_attr(test, deny(clippy::todo), allow(clippy::too_many_arguments))]
            #[cfg_attr(test, expect(clippy::too_many_arguments), forbid(clippy::restriction))]
            #[cfg_attr(allow(clippy::todo), inline)]
            #[allow(other::todo, clippy::todo_extra, reason = "clippy::dbg_macro")]
            #[custom(allow(clippy::unimplemented))]
            #[tokio::test]
            async fn sample() { let _ = r#"#[allow(clippy::dbg_macro)]"#; }
        "##;
        let mut errors = Vec::new();
        scan("tests.rs", source, &mut errors)?;
        assert!(errors.is_empty(), "{errors:?}");
        Ok(())
    }

    #[test]
    fn fails_closed_on_unbalanced_tokens() {
        assert!(scan("tests.rs", "#[allow(clippy::todo)", &mut Vec::new()).is_err());
    }
}
