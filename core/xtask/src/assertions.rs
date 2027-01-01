use crate::{Error, Result};
use syn::{
    Block, Expr, Lit, Stmt, Token,
    punctuated::Punctuated,
    spanned::Spanned,
    visit::{self, Visit},
};

pub(super) fn check(rel: &str, raw: &str) -> Result<Vec<String>> {
    if !raw.contains("assert") {
        return Ok(Vec::new());
    }
    let file = syn::parse_file(raw).map_err(|e| {
        Error::Check(format!(
            "{rel}:{}: cannot inspect assertions, fix the Rust syntax: {e}",
            e.span().start().line
        ))
    })?;
    let mut audit = Audit {
        rel,
        errors: Vec::new(),
    };
    audit.visit_file(&file);
    Ok(audit.errors)
}

struct Audit<'a> {
    rel: &'a str,
    errors: Vec<String>,
}

fn receiver<'a>(expr: &'a Expr, method: &str) -> Option<&'a Expr> {
    match expr {
        Expr::MethodCall(call) if call.method == method => Some(&call.receiver),
        _ => None,
    }
}

fn positive(expr: &Expr) -> bool {
    matches!(expr, Expr::Lit(v) if matches!(&v.lit, Lit::Int(n) if n.base10_parse::<usize>().is_ok_and(|v| v > 0)))
}

fn missing_fixture(expr: &Expr) -> bool {
    match expr {
        Expr::Binary(bin) if matches!(bin.op, syn::BinOp::Or(_)) => {
            missing_fixture(&bin.left) || missing_fixture(&bin.right)
        }
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Not(_)) => {
            receiver(&unary.expr, "exists").is_some()
        }
        _ => matches!(receiver(expr, "is_none"), Some(Expr::Call(call))
            if matches!(&*call.func, Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "var_os"))),
    }
}

fn returns_success(stmt: &Stmt) -> bool {
    let Stmt::Expr(Expr::Return(ret), _) = stmt else {
        return false;
    };
    ret.expr.as_deref().is_none_or(|e| {
        matches!(e, Expr::Call(call)
        if matches!(&*call.func, Expr::Path(p) if p.path.is_ident("Ok"))
        && matches!(call.args.first(), Some(Expr::Tuple(t)) if t.elems.is_empty()))
    })
}

impl Audit<'_> {
    fn report(&mut self, node: &impl Spanned, message: &str) {
        self.errors.push(format!(
            "{}:{}: {message}",
            self.rel,
            node.span().start().line
        ));
    }
}

impl<'ast> Visit<'ast> for Audit<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if item
            .attrs
            .iter()
            .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test"))
        {
            // Child-process entry points share the test harness but have no assertions of their own.
            let has_assertions = item.block.stmts.iter().any(|s| matches!(s, Stmt::Macro(m)
                if m.mac.path.segments.last().is_some_and(|id| id.ident.to_string().starts_with("assert"))));
            for stmt in &item.block.stmts {
                if let Stmt::Expr(Expr::If(branch), _) = stmt
                    && has_assertions
                    && missing_fixture(&branch.cond)
                    && branch.then_branch.stmts.iter().any(returns_success)
                {
                    self.report(branch, "Missing fixture silently passes. Split the integration test and fail when its requested runtime or data is unavailable.");
                }
            }
        }
        visit::visit_item_fn(self, item);
    }

    fn visit_block(&mut self, block: &'ast Block) {
        // Only carry proof through adjacent assertions in this block.
        let mut nonempty = Vec::new();
        for stmt in &block.stmts {
            let mac = match stmt {
                Stmt::Macro(m) => &m.mac,
                Stmt::Expr(Expr::Macro(m), _) => &m.mac,
                _ => {
                    nonempty.clear();
                    continue;
                }
            };
            let Some(name) = mac.path.segments.last().map(|s| &s.ident) else {
                continue;
            };
            if name != "assert" && name != "assert_eq" {
                continue;
            }
            let Ok(args) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
            else {
                continue;
            };
            let Some(first) = args.first() else { continue };
            if name == "assert_eq" {
                let Some(second) = args.get(1) else { continue };
                if matches!(first, Expr::Path(_) | Expr::Lit(_)) && first == second {
                    self.report(
                        mac,
                        "Compare an observed result with an independent expected value.",
                    );
                }
                if let Some(rows) = receiver(first, "len")
                    && positive(second)
                {
                    nonempty.push(rows.clone());
                }
            } else if matches!(first, Expr::Lit(v) if matches!(&v.lit, Lit::Bool(b) if b.value)) {
                self.report(
                    mac,
                    "Replace assert!(true) with an assertion on the observed behavior.",
                );
            } else if let Expr::Unary(unary) = first
                && matches!(unary.op, syn::UnOp::Not(_))
                && let Some(rows) = receiver(&unary.expr, "is_empty")
            {
                nonempty.push(rows.clone());
            } else if let Some(iter) = receiver(first, "any")
                && let Some(rows) = receiver(iter, "iter")
            {
                nonempty.push(rows.clone());
            } else if let Some(iter) = receiver(first, "all")
                && let Some(rows) = receiver(iter, "iter")
                && matches!(rows, Expr::Path(_) | Expr::Field(_))
                && !nonempty.contains(rows)
            {
                self.report(mac, "Assert a non-empty collection with an expected count or !rows.is_empty() before all(). For absence, assert !iter.any(...).");
            }
        }
        visit::visit_block(self, block);
    }
}

#[test]
fn catches_empty_success_and_unobserved_results() -> Result<()> {
    let bad = check(
        "tests/broken.rs",
        r#"
        #[test]
        fn test() {
            assert_eq!(value, value);
            assert!(true);
            assert_eq!(other.len(), 2);
            assert!(rows.iter().all(|r| r.done));
            if std::env::var_os("RUNTIME").is_none() { return Ok(()); }
        }
    "#,
    )?;
    assert_eq!(bad.len(), 4, "{bad:?}");
    assert!(
        bad.iter()
            .any(|d| d.contains("broken.rs:7") && d.contains("non-empty"))
    );
    assert!(bad.iter().any(|d| d.contains("integration test")));
    let good = check(
        "module.rs",
        r#"
        #[test]
        fn test() {
            let example = "assert!(true)";
            assert!(found.iter().any(ok));
            assert!(found.iter().all(ok));
            assert_eq!(items.len(), 2);
            assert!(items.iter().all(|r| r.done));
            assert_eq!(id(), id());
            assert!(!rows.is_empty() && rows.iter().all(|r| r.done));
        }
    "#,
    )?;
    assert!(good.is_empty(), "{good:?}");
    Ok(())
}
