//! The files that an `include` line names: `~`, a path beside the config, and patterns with `*`,
//! `?`, `[...]` and `**`.

use std::path::{Component, Path, PathBuf};

pub(super) fn resolve_include_pattern(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let expanded = if let Some(tail) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            PathBuf::from(home).join(tail)
        } else {
            PathBuf::from(raw)
        }
    } else if raw == "~" {
        std::env::var_os("HOME").map_or_else(|| PathBuf::from(raw), PathBuf::from)
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        expanded
    } else if let Some(base) = base_dir {
        base.join(expanded)
    } else {
        expanded
    }
}

/// Pure-Rust deterministic glob expansion supporting `*`, `?`, `[...]`, and `**`.
pub(super) fn expand_glob(pattern: &Path) -> Vec<PathBuf> {
    let mut segments: Vec<String> = Vec::new();
    let mut start = PathBuf::new();
    let mut started_matching = false;

    for comp in pattern.components() {
        match comp {
            Component::RootDir => start.push("/"),
            Component::Prefix(p) => start.push(p.as_os_str()),
            Component::CurDir => {
                if !started_matching && start.as_os_str().is_empty() {
                    start.push(".");
                }
            }
            Component::ParentDir => {
                if started_matching {
                    segments.push("..".to_string());
                } else {
                    start.push("..");
                }
            }
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if !started_matching && !has_glob_meta(&s) {
                    start.push(os);
                } else {
                    started_matching = true;
                    segments.push(s.into_owned());
                }
            }
        }
    }

    if !started_matching {
        return if start.is_file() {
            vec![start]
        } else {
            Vec::new()
        };
    }

    if start.as_os_str().is_empty() {
        start.push(".");
    }

    let mut candidates = vec![start];
    for seg in &segments {
        let mut next = Vec::new();
        if seg == "**" {
            for dir in candidates {
                collect_dirs_recursive(&dir, &mut next);
            }
        } else if seg == ".." {
            for dir in candidates {
                next.push(dir.join(".."));
            }
        } else if !has_glob_meta(seg) {
            for dir in candidates {
                let p = dir.join(seg);
                if p.exists() {
                    next.push(p);
                }
            }
        } else {
            for dir in candidates {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if name_str.starts_with('.') && !seg.starts_with('.') {
                        continue;
                    }
                    if glob_segment_matches(seg, &name_str) {
                        next.push(entry.path());
                    }
                }
            }
        }
        candidates = next;
    }

    candidates.retain(|p| p.is_file());
    candidates.sort();
    candidates.dedup();
    candidates
}

fn collect_dirs_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    out.push(dir.to_path_buf());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for sub in subdirs {
        collect_dirs_recursive(&sub, out);
    }
}

pub(super) fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn glob_segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len()
            && p[pi] == '['
            && let Some((matched, next_pi)) = match_char_class(&p[pi..], t[ti])
        {
            if matched {
                pi += next_pi;
                ti += 1;
            } else if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(p: &[char], ch: char) -> Option<(bool, usize)> {
    let mut i = 1usize;
    if i >= p.len() {
        return None;
    }
    let negated = p[i] == '!' || p[i] == '^';
    if negated {
        i += 1;
    }
    let mut matched = false;
    let start = i;
    while i < p.len() {
        if p[i] == ']' && i > start {
            return Some((if negated { !matched } else { matched }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            if ch >= p[i] && ch <= p[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == p[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}
