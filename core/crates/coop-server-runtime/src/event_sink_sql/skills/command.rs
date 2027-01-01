//! A bounded lexer for read operands. Never execute or expand shell text.
use super::{Hits, MAX_COMMAND_BYTES, path_hit};

pub(super) fn command(hits: &mut Hits, text: &str) {
    if text.len() <= MAX_COMMAND_BYTES {
        scan(hits, text, 0);
    }
}

fn scan(hits: &mut Hits, text: &str, depth: u8) {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut redirect = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '\\' | '`')
            && let Some(&next) = chars.peek()
            && ((quote == Some(next) && next == '"')
                || (quote.is_none() && matches!(next, '"' | '\'' | ' ' | ';' | '|' | '&' | '>')))
        {
            word.push(next);
            chars.next();
            continue;
        }
        if quote == Some(ch) {
            if chars.peek() == Some(&ch) {
                word.push(ch);
                chars.next();
            } else {
                quote = None;
            }
            continue;
        }
        if quote.is_none() && matches!(ch, '"' | '\'') {
            quote = Some(ch);
            continue;
        }
        let separator = matches!(ch, ';' | '|' | '&' | '\n');
        if quote.is_some() || !(ch.is_whitespace() || separator || matches!(ch, '<' | '>')) {
            if ch == '#' && quote.is_none() && word.is_empty() {
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            } else {
                word.push(ch);
            }
            continue;
        }
        if !word.is_empty() {
            if !redirect {
                words.push(std::mem::take(&mut word));
            }
            word.clear();
            redirect = false;
        }
        if separator {
            inspect(hits, &words, depth);
            words.clear();
            redirect = false;
        } else if ch == '>' {
            redirect = true;
        }
    }
    if quote.is_none() {
        if !word.is_empty() && !redirect {
            words.push(word);
        }
        inspect(hits, &words, depth);
    }
}

fn inspect(hits: &mut Hits, words: &[String], depth: u8) {
    let Some((exe, args)) = words.split_first() else {
        return;
    };
    let base = exe
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let program = base.strip_suffix(".exe").unwrap_or(&base);
    match program {
        "pwsh" | "powershell" | "cmd" | "bash" | "sh" | "zsh" if depth < 3 => {
            let Some(index) = args.iter().position(|arg| {
                if program == "cmd" {
                    arg.eq_ignore_ascii_case("/c")
                } else {
                    ["-c", "-lc", "-command"]
                        .iter()
                        .any(|flag| arg.eq_ignore_ascii_case(flag))
                }
            }) else {
                return;
            };
            let rest = &args[index + 1..];
            if let Some(script) = rest.first() {
                if rest.len() == 1
                    || matches!(program, "bash" | "sh" | "zsh")
                    || script.contains(' ')
                {
                    scan(hits, script, depth + 1);
                } else {
                    inspect(hits, rest, depth + 1);
                }
            }
        }
        "node" | "nodejs" => {
            if let Some(code) = script(args, &["-e", "--eval", "-p", "--print"]) {
                script_reads(hits, code, false);
            }
        }
        p if p
            .strip_prefix("python")
            .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.')) =>
        {
            if let Some(code) = script(args, &["-c"]) {
                script_reads(hits, code, true);
            }
        }
        "cat" | "type" | "more" | "head" | "tail" | "sed" | "get-content" | "gc" | "bat"
        | "less" | "awk" | "nl" => {
            let mut expression = matches!(program, "sed" | "awk");
            for arg in args {
                if arg.starts_with('-') {
                    if arg == "-i"
                        || arg.starts_with("--in-place")
                        || (program == "sed" && arg.starts_with("-i"))
                    {
                        return;
                    }
                    continue;
                }
                if expression {
                    expression = false;
                    continue;
                }
                path_hit(hits, arg);
            }
        }
        _ => {}
    }
}

fn script<'a>(args: &'a [String], flags: &[&str]) -> Option<&'a str> {
    let index = args.iter().position(|arg| flags.contains(&arg.as_str()))?;
    args.get(index + 1).map(String::as_str)
}

// Both open(path, ...) and Path(path).open(...) default to read mode.
// Only accept literal modes. In particular, encoding= can precede mode="w".
fn python_read_args(args: &str) -> bool {
    let Some((args, _)) = args.split_once(')') else {
        return false;
    };
    let args = args.trim();
    if args.is_empty() {
        return true;
    }
    if args.contains('(') {
        return false;
    }
    let mut has_mode = false;
    for (index, arg) in args
        .trim_end_matches(',')
        .split(',')
        .map(str::trim)
        .enumerate()
    {
        let value = match arg.split_once('=') {
            Some((key, value)) if key.trim() == "mode" => value.trim(),
            Some((key, _))
                if matches!(key.trim(), "encoding" | "errors" | "newline" | "buffering") =>
            {
                continue;
            }
            None if index == 0 => arg,
            None if has_mode => continue,
            _ => return false,
        };
        let mode = value
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| value.strip_prefix('"')?.strip_suffix('"'));
        if has_mode || !matches!(mode, Some("r" | "rb" | "rt" | "br" | "tr")) {
            return false;
        }
        has_mode = true;
    }
    true
}

// Consume each literal once, including literals in print/log calls. A filename
// counts only as a direct argument to a read API, never as quoted source code.
fn script_reads(hits: &mut Hits, mut code: &str, python: bool) {
    while let Some(start) = code.find(['\'', '"', '`', '#', '/']) {
        let (before, tail) = code.split_at(start);
        if tail.starts_with('/') || tail.starts_with('#') {
            if (python && tail.starts_with('#')) || (!python && tail.starts_with("//")) {
                code = tail.split_once('\n').map_or("", |(_, rest)| rest);
            } else {
                code = &tail[1..];
            }
            continue;
        }
        let Some(quote) = tail.chars().next() else {
            break;
        };
        let mut chars = tail[1..].chars();
        let mut literal = String::new();
        loop {
            match chars.next() {
                None => return,
                Some(c) if c == quote => break,
                Some('\\') if chars.as_str().starts_with(['\\', '"', '\'']) => {
                    if let Some(c) = chars.next() {
                        literal.push(c);
                    }
                }
                Some(c) => literal.push(c),
            }
        }
        code = chars.as_str();
        let prefix = before.trim_end();
        let prefix = if python {
            prefix.trim_end_matches(['r', 'R'])
        } else {
            prefix
        };
        let Some(call) = prefix.trim_end().strip_suffix('(') else {
            continue;
        };
        let api = call
            .trim_end()
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next();
        let after = code.trim_start();
        let read = match (python, api) {
            (true, Some("open")) => {
                after.starts_with(')') || after.strip_prefix(',').is_some_and(python_read_args)
            }
            (true, Some("Path")) => after.strip_prefix(')').is_some_and(|tail| {
                let tail = tail.trim_start();
                tail.starts_with(".read_text(")
                    || tail.starts_with(".read_bytes(")
                    || tail.strip_prefix(".open(").is_some_and(python_read_args)
            }),
            (false, Some("readFile" | "readFileSync" | "createReadStream")) => {
                after.starts_with([',', ')'])
            }
            _ => false,
        };
        if read {
            path_hit(hits, &literal);
        }
    }
}
