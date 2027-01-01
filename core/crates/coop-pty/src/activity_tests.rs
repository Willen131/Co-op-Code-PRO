use super::*;
use TerminalActivity::*;

fn report(parser: &mut ActivityParser, pairs: &str) -> Option<TerminalActivity> {
    parser.push(format!("\x1b]7501;{pairs}\x07").as_bytes());
    parser.current()
}

#[test]
fn every_boundary_accepts_both_terminators_without_premature_updates() {
    for (pairs, expected) in [
        ("state=working:progress=24", Running),
        ("app=codex:kind=permission:state=blocked", Approval),
        ("state=blocked:kind=auth", Authentication),
        ("state=blocked:kind=question", Input),
        ("state=blocked:kind=future", Input),
        ("state=blocked", Input),
        ("state=done:title=5aW9:msg=b2s=", Completed),
        ("state=working:bad:future=1:state = error ", Failed),
    ] {
        for st in ["\x07", "\x1b\\"] {
            let bytes = format!("text\x1b]7501;{pairs}{st}");
            for split in 0..bytes.len() {
                let mut p = ActivityParser::default();
                p.push(&bytes.as_bytes()[..split]);
                assert_eq!(p.current(), None, "{pairs} at {split}");
                p.push(&bytes.as_bytes()[split..]);
                assert_eq!(p.current(), Some(expected), "{pairs} at {split}");
            }
        }
    }
}

#[test]
fn prompt_exit_and_reset_obey_record_lifetimes() {
    let mut p = ActivityParser::default();
    report(&mut p, "state=done");
    report(&mut p, "id=build:state=working");
    report(&mut p, "id=build/test:state=blocked:kind=auth");
    p.push(b"\x1b[!p\x1b[?1049h\x1b]133;AB\x07\x1b]133;B\x07");
    assert_eq!(p.current(), Some(Authentication));
    for b in b"\x1b]133;A;aid=2\x1b\\" {
        p.push(&[*b]);
    }
    assert_eq!(p.current(), Some(Completed));
    report(&mut p, "state=error");
    report(&mut p, "id=x:state=blocked");
    p.end_command();
    assert_eq!(p.current(), Some(Failed));
    p.push(b"\x1b]133;A\x07\x1b");
    assert_eq!(p.current(), Some(Failed));
    p.push(b"c");
    assert_eq!(p.current(), None);
    p.push(b"\x1b]7501;state=working\x07\x1b]133;A\x07");
    assert_eq!(p.current(), None);
}

#[test]
fn independent_records_and_subtree_clear_respect_segment_boundaries() {
    let mut p = ActivityParser::default();
    report(&mut p, "state=working:id=ab");
    report(&mut p, "state=blocked:kind=auth:id=a/x");
    report(&mut p, "state=blocked:kind=permission:id=a");
    assert_eq!(report(&mut p, "state=idle"), Some(Approval));
    assert_eq!(report(&mut p, "state=idle:id=a"), Some(Authentication));
    assert_eq!(report(&mut p, "state=clear:id=a"), Some(Running));
    assert_eq!(report(&mut p, "state=idle:id=ab"), None);
    report(&mut p, "id=z:state=error");
    assert_eq!(report(&mut p, "state=clear"), None);
}

#[test]
fn malformed_reports_do_not_replace_valid_state_or_poison_next_report() {
    let mut p = ActivityParser::default();
    report(&mut p, "state=working");
    for bad in [
        "?",
        "state=unknown",
        "state=error:msg=YQ=",
        "state=error:title=AA==",
        "state=error:msg=Cg",
        "state=error:msg=woA=",
        "state=error:title=/w==",
        "state=error:id=a//b",
        "state=clear:id=",
        "state=clear:id=a b",
        "state=clear:id=x!:id=ok",
        "state=clear:msg=!:msg=QQ==",
        "state=clear:title=Y Q==",
        "state=clear:app=",
        "state=clear:app=a/b",
        "state=clear:app=bad,app",
        "state=clear:app=bad=app",
        "state=error:id=a/b/c/d/e/f/g/h/i",
        "state=error:abcdefghijklmnopq=x",
        "state=error:app=012345678901234567890123456789012",
    ] {
        assert_eq!(report(&mut p, bad), Some(Running), "{bad}");
    }
    for bytes in [
        &b"\x1b]7501;state=error\x18\x07"[..],
        b"\x1b]7501;state=error\x1a\x07",
        b"\x1b]7501;state=error\x1b[31m\x07",
        b"\x1b]0;7501;state=error\x07",
        b"\x1b]75010;state=error\x07",
        b"\xdd\x9d7501;state=error\x07",
    ] {
        p.push(bytes);
        assert_eq!(p.current(), Some(Running));
    }
    p.push(b"\x1b]7501;state=error\x1b]7501;state=done\x07");
    assert_eq!(p.current(), Some(Completed));
}

#[test]
fn text_limits_are_checked_before_applying_even_overwritten_fields() {
    let mut p = ActivityParser::default();
    let title = "QUFB".repeat(64);
    let msg = "QUFB".repeat(682);
    assert_eq!(
        report(&mut p, &format!("state=done:title={title}:msg={msg}QUE=")),
        Some(Completed)
    );
    for invalid in [
        format!("msg={msg}QUFB"),
        format!("msg={msg}QUFBQUFB"),
        format!("title={title}QUFB"),
        "msg=Gwo=:msg=QQ".into(),
        "title=QUF_:title=QQ".into(),
        format!("id={}", "x".repeat(33)),
        format!("id={}", vec!["x".repeat(32); 4].join("/")),
    ] {
        assert_eq!(
            report(&mut p, &format!("state=clear:{invalid}")),
            Some(Completed),
            "{invalid}"
        );
    }
}

#[test]
fn exact_sequence_limit_and_lru_eviction_are_bounded() {
    let mut p = ActivityParser::default();
    for st in ["\x07", "\x1b\\"] {
        let start = "\x1b]7501;state=error:x=";
        let pad = "x".repeat(MAX_SEQUENCE - start.len() - st.len());
        p.push(format!("{start}{pad}x{st}").as_bytes());
        assert_eq!(p.current(), None);
        p.push(format!("{start}{pad}{st}").as_bytes());
        assert_eq!(p.current(), Some(Failed));
        report(&mut p, "state=clear");
    }
    for i in 0..MAX_RECORDS {
        report(&mut p, &format!("id={i}:state=working"));
    }
    report(&mut p, "id=0:state=blocked");
    report(&mut p, "id=new:state=working");
    assert_eq!(p.records.len(), MAX_RECORDS);
    assert_eq!(p.current(), Some(Input));
    assert!(!p.records.iter().any(|(id, _)| id.as_ref() == b"1"));
}

#[test]
fn probes_are_exact_live_only_and_independent_of_status() {
    for end in ["\x07", "\x1b\\"] {
        let wire = format!("A\x1b]7501;?{end}B\x1b]7501;state=working{end}");
        for split in 0..=wire.len() {
            let mut parser = ActivityParser::default();
            let mut history = crate::VtHistorySanitizer::new();
            let (left, right) = wire.as_bytes().split_at(split);
            let probes = parser.push(left).probes + parser.push(right).probes;
            assert_eq!(probes, 1, "split {split}");
            assert_eq!(parser.current(), Some(Running));
            let replay = [history.push(left), history.push(right)].concat();
            assert_eq!(replay, format!("AB\x1b]7501;state=working{end}").as_bytes());
            assert_eq!(parser.push(&replay).probes, 0);
        }
    }
    let mut parser = ActivityParser::default();
    let events = parser.push(b"\x1b]7501;?\x07\x1b]7501;?\x1b\\");
    assert_eq!(events.probes, 2);
    assert!(!events.changed);
    for bytes in [
        b"\x1b]7501;?extra\x07".as_slice(),
        b"\x1b]7501;? \x07",
        b"\x1b]7501;?\x18\x07",
        b"\x1b]7501;?\x1a\x07",
        b"\x1b]7501;?\x1b[32m",
    ] {
        assert_eq!(parser.push(bytes).probes, 0);
    }
}

#[test]
fn oversized_osc_ignores_nested_controls_until_termination() {
    for end in ["\x07", "\x1b\\", "\x18", "\x1a"] {
        let mut parser = ActivityParser::default();
        report(&mut parser, "state=working");
        for nested in ["\x1bc", "\x1b]7501;state=clear", "\x1b]7501;?"] {
            let wire = format!("\x1b]{}{nested}{end}", "x".repeat(MAX_SEQUENCE));
            for &byte in wire.as_bytes() {
                let events = parser.push(&[byte]);
                assert_eq!(events.probes, 0);
                assert!(!events.changed);
            }
            assert_eq!(parser.current(), Some(Running));
            assert_eq!(parser.push(b"\x1b]7501;?\x1b\\").probes, 1);
        }
        assert_eq!(report(&mut parser, "state=done"), Some(Completed));
    }
}
