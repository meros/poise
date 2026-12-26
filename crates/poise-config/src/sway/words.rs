//! From the text of a config to words: lines that go on, variables and quotes.

use std::collections::BTreeMap;

/// Join trailing-`\` line continuations (Sway semantics), returning `(1-based start line, text)`.
pub(super) fn join_continuations(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut start_line = 0usize;
    let mut continuing = false;

    for (idx, raw) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if !continuing {
            if line.trim_start().starts_with('#') {
                out.push((line_no, line.to_string()));
                continue;
            }
            start_line = line_no;
            current.clear();
        }
        if let Some(stripped) = line.strip_suffix('\\') {
            current.push_str(stripped);
            continuing = true;
        } else {
            current.push_str(line);
            out.push((start_line, std::mem::take(&mut current)));
            continuing = false;
        }
    }
    if continuing {
        out.push((start_line, current));
    }
    // As in sway, the brace of a block may stand on the line after its name.
    let mut joined: Vec<(usize, String)> = Vec::with_capacity(out.len());
    for (line_no, line) in out {
        let head = joined.iter_mut().rev().map(|(_, text)| text);
        let head = head.take(2).find(|text| !text.trim().is_empty());
        match head {
            Some(head) if line.trim() == "{" && !head.trim_start().starts_with('#') => {
                head.push_str(" {");
            }
            _ => joined.push((line_no, line)),
        }
    }
    joined
}

pub(super) fn strip_keyword<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kw)?;
    rest.starts_with(char::is_whitespace).then_some(rest)
}

/// Replace `$var` references using Sway's longest-name-first matching order.
pub(super) fn expand_vars(line: &str, vars: &BTreeMap<String, String>) -> String {
    if vars.is_empty() || !line.contains('$') {
        return line.to_string();
    }
    let mut ordered: Vec<(&str, &str)> =
        vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    ordered.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));

    let mut out = String::with_capacity(line.len());
    let mut cursor = line;
    while let Some(dollar_idx) = cursor.find('$') {
        out.push_str(&cursor[..dollar_idx]);
        let tail = &cursor[dollar_idx..];
        if let Some(&(name, value)) = ordered.iter().find(|(name, _)| tail.starts_with(*name)) {
            out.push_str(value);
            cursor = &tail[name.len()..];
        } else {
            out.push('$');
            cursor = &tail[1..];
        }
    }
    out.push_str(cursor);
    out
}

pub(super) fn split_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_tok = false;
    for ch in input.chars() {
        match ch {
            '"' | '\'' => match quote {
                Some(q) if q == ch => {
                    quote = None;
                    has_tok = true;
                }
                None => {
                    quote = Some(ch);
                    has_tok = true;
                }
                _ => {
                    cur.push(ch);
                    has_tok = true;
                }
            },
            c if c.is_whitespace() && quote.is_none() => {
                if has_tok {
                    tokens.push(std::mem::take(&mut cur));
                    has_tok = false;
                }
            }
            c => {
                cur.push(c);
                has_tok = true;
            }
        }
    }
    if has_tok {
        tokens.push(cur);
    }
    tokens
}

pub(super) fn strip_exec_prefix(line: &str, keyword: &str) -> String {
    let rest = line.strip_prefix(keyword).unwrap_or(line).trim();
    let rest = rest.strip_prefix("--no-startup-id").map_or(rest, str::trim);
    let bytes = rest.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        rest[1..rest.len() - 1].to_string()
    } else {
        rest.to_string()
    }
}
