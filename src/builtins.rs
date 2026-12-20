use crate::cache::CachedWebPage;
use crate::distill;
use crate::runner::{Runtime, SimpleExecStep, DEFAULT_MAX_CHARS};
use ignore::WalkBuilder;
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn ok_str(s: String, cache_hits: u32) -> SimpleExecStep {
    SimpleExecStep {
        exit_code: 0,
        stdout: s.into_bytes(),
        stderr: String::new(),
        used_builtin: true,
        cache_hits,
        pipe_detached: false,
        raw_bytes_hint: None,
    }
}

fn err_str(code: i32, msg: String) -> SimpleExecStep {
    SimpleExecStep {
        exit_code: code,
        stdout: Vec::new(),
        stderr: if msg.ends_with('\n') {
            msg
        } else {
            format!("{}\n", msg)
        },
        used_builtin: true,
        cache_hits: 0,
        pipe_detached: false,
        raw_bytes_hint: None,
    }
}

/// Returns `Some(SimpleExecStep)` if handled in-process, or `None` to fall back to external PATH binary.
pub fn try_exec(
    rt: &Runtime,
    name: &str,
    args: &[String],
    cwd: &mut PathBuf,
    env: &mut HashMap<String, String>,
    stdin_data: Option<&[u8]>,
) -> Option<SimpleExecStep> {
    match name {
        "true" => Some(ok_str(String::new(), 0)),
        "false" => Some(SimpleExecStep {
            exit_code: 1,
            stdout: Vec::new(),
            stderr: String::new(),
            used_builtin: true,
            cache_hits: 0,
            pipe_detached: false,
            raw_bytes_hint: None,
        }),
        "echo" => Some(bi_echo(args)),
        "printf" => Some(bi_printf(args)),
        "pwd" => Some(ok_str(format!("{}\n", cwd.display()), 0)),
        "cd" => Some(bi_cd(rt, args, cwd)),
        "export" => Some(bi_export(args, env)),
        "env" | "printenv" => Some(bi_env(args, env)),
        "date" => Some(bi_date(args)),
        "whoami" => Some(ok_str(
            format!(
                "{}\n",
                std::env::var("USERNAME")
                    .or_else(|_| std::env::var("USER"))
                    .unwrap_or_else(|_| "unknown".to_string())
            ),
            0,
        )),
        "hostname" => Some(ok_str(
            format!(
                "{}\n",
                std::env::var("COMPUTERNAME")
                    .or_else(|_| std::env::var("HOSTNAME"))
                    .unwrap_or_else(|_| "localhost".to_string())
            ),
            0,
        )),
        "basename" => Some(bi_basename(args)),
        "dirname" => Some(bi_dirname(args)),
        "realpath" => Some(bi_realpath(rt, args, cwd)),
        "which" => Some(bi_which(args)),
        "test" | "[" => Some(bi_test(rt, name, args, cwd)),
        "cat" => Some(bi_cat(rt, args, cwd, stdin_data)),
        "head" => Some(bi_head(rt, args, cwd, stdin_data)),
        "tail" => Some(bi_tail(rt, args, cwd, stdin_data)),
        "wc" => Some(bi_wc(rt, args, cwd, stdin_data)),
        "slice" => Some(bi_slice(rt, args, cwd)),
        "stat" => Some(bi_stat(rt, args, cwd)),
        "sha256sum" => Some(bi_sha256sum(rt, args, cwd, stdin_data)),
        "ls" | "dir" => Some(bi_ls(rt, args, cwd)),
        "mkdir" => Some(bi_mkdir(rt, args, cwd)),
        "touch" => Some(bi_touch(rt, args, cwd)),
        "cp" => Some(bi_cp(rt, args, cwd)),
        "mv" => Some(bi_mv(rt, args, cwd)),
        "rm" => Some(bi_rm(rt, args, cwd)),
        "sort" => Some(bi_sort(rt, args, cwd, stdin_data)),
        "uniq" => Some(bi_uniq(rt, args, cwd, stdin_data)),
        "cut" => Some(bi_cut(rt, args, cwd, stdin_data)),
        "tr" => Some(bi_tr(args, stdin_data)),
        "tee" => Some(bi_tee(rt, args, cwd, stdin_data)),
        "diff" => Some(bi_diff(rt, args, cwd)),
        "rg" | "grep" => bi_rg(rt, name, args, cwd, stdin_data),
        "fd" => Some(bi_fd(rt, args, cwd)),
        "find" => Some(bi_find(rt, args, cwd)),
        "map" => Some(bi_map(rt, args, cwd)),
        "outline" => Some(bi_outline(rt, args, cwd)),
        "jq" => bi_jq(rt, args, cwd, stdin_data),
        "sed" => bi_sed(rt, args, cwd, stdin_data),
        "awk" => bi_awk(rt, args, cwd, stdin_data),
        "fetch" => Some(bi_fetch(rt, args)),
        _ => None,
    }
}

fn bi_echo(args: &[String]) -> SimpleExecStep {
    let mut no_newline = false;
    let mut start = 0;
    if args.first().map(|s| s.as_str()) == Some("-n") {
        no_newline = true;
        start = 1;
    }
    let mut out = args[start..].join(" ");
    if !no_newline {
        out.push('\n');
    }
    ok_str(out, 0)
}

fn bi_printf(args: &[String]) -> SimpleExecStep {
    if args.is_empty() {
        return ok_str(String::new(), 0);
    }
    let fmt = &args[0];
    let mut out = String::new();
    let mut arg_idx = 1usize;
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            match chars[i + 1] {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                c => {
                    out.push('\\');
                    out.push(c);
                }
            }
            i += 2;
        } else if chars[i] == '%' && i + 1 < chars.len() {
            match chars[i + 1] {
                's' | 'd' | 'i' => {
                    if let Some(v) = args.get(arg_idx) {
                        out.push_str(v);
                        arg_idx += 1;
                    }
                    i += 2;
                }
                '%' => {
                    out.push('%');
                    i += 2;
                }
                _ => {
                    out.push(chars[i]);
                    i += 1;
                }
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    ok_str(out, 0)
}

fn bi_cd(rt: &Runtime, args: &[String], cwd: &mut PathBuf) -> SimpleExecStep {
    let target_str = args
        .first()
        .cloned()
        .or_else(|| dirs::home_dir().map(|p| p.display().to_string()))
        .unwrap_or_else(|| ".".to_string());
    match rt.resolve_path(cwd, &target_str) {
        Ok(p) if p.is_dir() => {
            *cwd = fs::canonicalize(&p).unwrap_or(p);
            ok_str(String::new(), 0)
        }
        Ok(p) => err_str(1, format!("cd: not a directory: {}", p.display())),
        Err(e) => err_str(1, e),
    }
}

fn bi_export(args: &[String], env: &mut HashMap<String, String>) -> SimpleExecStep {
    for arg in args {
        if let Some((k, v)) = arg.split_once('=') {
            env.insert(k.to_string(), v.to_string());
        }
    }
    ok_str(String::new(), 0)
}

fn bi_env(args: &[String], env: &HashMap<String, String>) -> SimpleExecStep {
    if let Some(key) = args.first() {
        if let Some(v) = env.get(key).cloned().or_else(|| std::env::var(key).ok()) {
            return ok_str(format!("{}\n", v), 0);
        }
        return err_str(1, String::new());
    }
    let mut merged: HashMap<String, String> = std::env::vars().collect();
    for (k, v) in env {
        merged.insert(k.clone(), v.clone());
    }
    let mut pairs: Vec<(String, String)> = merged.into_iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let out = pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    ok_str(out, 0)
}

fn bi_date(args: &[String]) -> SimpleExecStep {
    let now = chrono::Local::now();
    if let Some(fmt) = args.first().and_then(|s| s.strip_prefix('+')) {
        ok_str(format!("{}\n", now.format(fmt)), 0)
    } else {
        ok_str(format!("{}\n", now.to_rfc3339()), 0)
    }
}

fn bi_basename(args: &[String]) -> SimpleExecStep {
    let Some(p) = args.first() else {
        return err_str(1, "basename: missing operand".to_string());
    };
    let name = Path::new(p)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.clone());
    let stripped = if let Some(suf) = args.get(1) {
        name.strip_suffix(suf).unwrap_or(&name).to_string()
    } else {
        name
    };
    ok_str(format!("{}\n", stripped), 0)
}

fn bi_dirname(args: &[String]) -> SimpleExecStep {
    let Some(p) = args.first() else {
        return err_str(1, "dirname: missing operand".to_string());
    };
    let parent = Path::new(p)
        .parent()
        .map(|s| {
            let v = s.to_string_lossy();
            if v.is_empty() {
                ".".to_string()
            } else {
                v.into_owned()
            }
        })
        .unwrap_or_else(|| ".".to_string());
    ok_str(format!("{}\n", parent), 0)
}

fn bi_realpath(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let Some(p) = args.first() else {
        return err_str(1, "realpath: missing operand".to_string());
    };
    match rt.resolve_path(cwd, p) {
        Ok(resolved) => {
            let canon = fs::canonicalize(&resolved).unwrap_or(resolved);
            ok_str(format!("{}\n", canon.display()), 0)
        }
        Err(e) => err_str(1, e),
    }
}

fn bi_which(args: &[String]) -> SimpleExecStep {
    let Some(prog) = args.first() else {
        return err_str(1, "which: missing operand".to_string());
    };
    let path_var = std::env::var("PATH").unwrap_or_default();
    let exts = ["", ".exe", ".cmd", ".bat", ".com"];
    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let cand = dir.join(format!("{}{}", prog, ext));
            if cand.is_file() {
                return ok_str(format!("{}\n", cand.display()), 0);
            }
        }
    }
    err_str(1, format!("which: '{}' not found in PATH", prog))
}

fn bi_test(rt: &Runtime, name: &str, args: &[String], cwd: &Path) -> SimpleExecStep {
    let slice = if name == "[" && args.last().map(|s| s.as_str()) == Some("]") {
        &args[..args.len() - 1]
    } else {
        args
    };
    let passed = match slice {
        [flag, val] => match flag.as_str() {
            "-e" => rt.resolve_path(cwd, val).map(|p| p.exists()).unwrap_or(false),
            "-f" => rt.resolve_path(cwd, val).map(|p| p.is_file()).unwrap_or(false),
            "-d" => rt.resolve_path(cwd, val).map(|p| p.is_dir()).unwrap_or(false),
            "-z" => val.is_empty(),
            "-n" => !val.is_empty(),
            _ => false,
        },
        [a, op, b] => match op.as_str() {
            "=" | "==" => a == b,
            "!=" => a != b,
            "-eq" => a.parse::<i64>().ok() == b.parse::<i64>().ok(),
            "-ne" => a.parse::<i64>().ok() != b.parse::<i64>().ok(),
            "-gt" => a.parse::<i64>().ok() > b.parse::<i64>().ok(),
            "-lt" => a.parse::<i64>().ok() < b.parse::<i64>().ok(),
            _ => false,
        },
        [val] => !val.is_empty(),
        _ => false,
    };
    SimpleExecStep {
        exit_code: if passed { 0 } else { 1 },
        stdout: Vec::new(),
        stderr: String::new(),
        used_builtin: true,
        cache_hits: 0,
        pipe_detached: false,
        raw_bytes_hint: None,
    }
}

fn read_input_text(
    rt: &Runtime,
    files: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> Result<(String, u32), String> {
    if files.is_empty() {
        return Ok((
            stdin_data
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default(),
            0,
        ));
    }
    let mut combined = String::new();
    let mut hits = 0u32;
    for f in files {
        if let Some(spilled) = rt.output_store.get(f) {
            combined.push_str(&spilled);
            hits += 1;
            continue;
        }
        let p = rt.resolve_path(cwd, f)?;
        let (text, hit) = rt
            .file_cache
            .read_to_string(&p)
            .map_err(|e| format!("{}: {}", f, e))?;
        if hit {
            hits += 1;
        }
        combined.push_str(&text);
    }
    Ok((combined, hits))
}

fn bi_cat(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> SimpleExecStep {
    let mut number = false;
    let mut files = Vec::new();
    for a in args {
        if a == "-n" {
            number = true;
        } else {
            files.push(a.clone());
        }
    }
    if files.is_empty() && !number {
        return SimpleExecStep {
            exit_code: 0,
            stdout: stdin_data.unwrap_or_default().to_vec(),
            stderr: String::new(),
            used_builtin: true,
            cache_hits: 0,
            pipe_detached: false,
            raw_bytes_hint: None,
        };
    }
    if !number {
        let mut raw_out = Vec::new();
        let mut hits = 0u32;
        for f in &files {
            if let Some(spilled) = rt.output_store.get(f) {
                raw_out.extend_from_slice(spilled.as_bytes());
                hits += 1;
                continue;
            }
            let p = match rt.resolve_path(cwd, f) {
                Ok(p) => p,
                Err(e) => return err_str(1, e),
            };
            match rt.file_cache.read_bytes(&p) {
                Ok((bytes, hit)) => {
                    if hit {
                        hits += 1;
                    }
                    raw_out.extend_from_slice(&bytes);
                }
                Err(e) => return err_str(1, format!("cat: {}: {}", f, e)),
            }
        }
        return SimpleExecStep {
            exit_code: 0,
            stdout: raw_out,
            stderr: String::new(),
            used_builtin: true,
            cache_hits: hits,
            pipe_detached: false,
            raw_bytes_hint: None,
        };
    }

    match read_input_text(rt, &files, cwd, stdin_data) {
        Ok((text, hits)) => {
            let numbered = text
                .lines()
                .enumerate()
                .map(|(i, l)| format!("{:6}\t{}", i + 1, l))
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            ok_str(numbered, hits)
        }
        Err(e) => err_str(1, format!("cat: {}", e)),
    }
}

fn parse_n_flag(args: &[String], default_n: usize) -> (usize, Vec<String>) {
    let mut n = default_n;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-n" && i + 1 < args.len() {
            if let Ok(v) = args[i + 1].parse::<usize>() {
                n = v;
            }
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("-n") {
            if let Ok(v) = rest.parse::<usize>() {
                n = v;
            }
            i += 1;
        } else if let Some(rest) = args[i].strip_prefix('-') {
            if let Ok(v) = rest.parse::<usize>() {
                n = v;
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }
    (n, files)
}

fn bi_head(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> SimpleExecStep {
    let (n, files) = parse_n_flag(args, 10);
    match read_input_text(rt, &files, cwd, stdin_data) {
        Ok((text, hits)) => {
            let out: Vec<&str> = text.lines().take(n).collect();
            let mut s = out.join("\n");
            if !s.is_empty() {
                s.push('\n');
            }
            ok_str(s, hits)
        }
        Err(e) => err_str(1, format!("head: {}", e)),
    }
}

fn bi_tail(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> SimpleExecStep {
    let mut from_start_line: Option<usize> = None;
    let mut filtered = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-n" && i + 1 < args.len() && args[i + 1].starts_with('+') {
            from_start_line = args[i + 1][1..].parse::<usize>().ok();
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("-n+") {
            from_start_line = rest.parse::<usize>().ok();
            i += 1;
        } else {
            filtered.push(args[i].clone());
            i += 1;
        }
    }
    let (n, files) = parse_n_flag(&filtered, 10);
    match read_input_text(rt, &files, cwd, stdin_data) {
        Ok((text, hits)) => {
            let lines: Vec<&str> = text.lines().collect();
            let start = if let Some(k) = from_start_line {
                k.saturating_sub(1).min(lines.len())
            } else {
                lines.len().saturating_sub(n)
            };
            let mut s = lines[start..].join("\n");
            if !s.is_empty() {
                s.push('\n');
            }
            ok_str(s, hits)
        }
        Err(e) => err_str(1, format!("tail: {}", e)),
    }
}

fn bi_wc(rt: &Runtime, args: &[String], cwd: &Path, stdin_data: Option<&[u8]>) -> SimpleExecStep {
    let mut only_l = false;
    let mut only_w = false;
    let mut only_c = false;
    let mut files = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            if a.contains('l') {
                only_l = true;
            }
            if a.contains('w') {
                only_w = true;
            }
            if a.contains('c') || a.contains('m') {
                only_c = true;
            }
        } else {
            files.push(a.clone());
        }
    }
    let fmt_row = |l: usize, w: usize, c: usize, label: Option<&str>| -> String {
        let base = if only_l && !only_w && !only_c {
            format!("{:>7}", l)
        } else if only_w && !only_l && !only_c {
            format!("{:>7}", w)
        } else if only_c && !only_l && !only_w {
            format!("{:>7}", c)
        } else {
            format!("{:>7} {:>7} {:>7}", l, w, c)
        };
        match label {
            Some(name) => format!("{} {}\n", base, name),
            None => format!("{}\n", base.trim()),
        }
    };

    if files.len() <= 1 {
        return match read_input_text(rt, &files, cwd, stdin_data) {
            Ok((text, hits)) => ok_str(
                fmt_row(
                    text.lines().count(),
                    text.split_whitespace().count(),
                    text.len(),
                    files.first().map(|s| s.as_str()),
                ),
                hits,
            ),
            Err(e) => err_str(1, format!("wc: {}", e)),
        };
    }

    let mut out = String::new();
    let mut total_l = 0usize;
    let mut total_w = 0usize;
    let mut total_c = 0usize;
    let mut hits = 0u32;
    for f in &files {
        let p = match rt.resolve_path(cwd, f) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        match rt.file_cache.read_to_string(&p) {
            Ok((text, hit)) => {
                if hit {
                    hits += 1;
                }
                let l = text.lines().count();
                let w = text.split_whitespace().count();
                let c = text.len();
                total_l += l;
                total_w += w;
                total_c += c;
                out.push_str(&fmt_row(l, w, c, Some(f)));
            }
            Err(e) => return err_str(1, format!("wc: {}: {}", f, e)),
        }
    }
    out.push_str(&fmt_row(total_l, total_w, total_c, Some("total")));
    ok_str(out, hits)
}

/// `slice <file> <start>-<end>` or `slice <file>:<start>-<end>`
fn bi_slice(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    if args.is_empty() {
        return err_str(
            1,
            "usage: slice <path> <start>-<end>  or  slice <path>:<start>-<end>".to_string(),
        );
    }
    let (path_str, range_str) = if args.len() >= 2 {
        (args[0].as_str(), args[1].as_str())
    } else if let Some((p, r)) = args[0].rsplit_once(':') {
        (p, r)
    } else {
        return err_str(1, "slice: expected line range like 10-40".to_string());
    };

    let (start, end) = match parse_range(range_str) {
        Some(pair) => pair,
        None => return err_str(1, format!("slice: invalid range '{}'", range_str)),
    };

    let (text, hit) = if let Some(spilled) = rt.output_store.get(path_str) {
        (spilled, true)
    } else {
        let p = match rt.resolve_path(cwd, path_str) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        match rt.file_cache.read_to_string(&p) {
            Ok(v) => v,
            Err(e) => return err_str(1, format!("slice: {}: {}", path_str, e)),
        }
    };
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let s = start.max(1).min(total.max(1));
    let e = end.max(s).min(total);
    let mut out = format!("[{}:L{}-L{} of {}]\n", path_str, s, e, total);
    for idx in s..=e {
        if let Some(line) = lines.get(idx - 1) {
            out.push_str(&format!("{}: {}\n", idx, line));
        }
    }
    ok_str(out, u32::from(hit))
}

fn parse_range(s: &str) -> Option<(usize, usize)> {
    if let Some((a, b)) = s.split_once('-') {
        let start = a.trim().parse::<usize>().ok()?;
        let end = if b.trim().is_empty() {
            usize::MAX
        } else {
            b.trim().parse::<usize>().ok()?
        };
        Some((start, end))
    } else if let Ok(single) = s.trim().parse::<usize>() {
        Some((single, single))
    } else {
        None
    }
}

fn bi_stat(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let Some(target) = args.first() else {
        return err_str(1, "stat: missing operand".to_string());
    };
    let p = match rt.resolve_path(cwd, target) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    match fs::metadata(&p) {
        Ok(m) => {
            let kind = if m.is_dir() { "directory" } else { "file" };
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            ok_str(
                format!(
                    "Path: {}\nType: {}\nSize: {} bytes\nModifiedUnix: {}\n",
                    p.display(),
                    kind,
                    m.len(),
                    mtime
                ),
                0,
            )
        }
        Err(e) => err_str(1, format!("stat: {}: {}", target, e)),
    }
}

fn bi_sha256sum(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> SimpleExecStep {
    if args.is_empty() {
        let mut h = Sha256::new();
        h.update(stdin_data.unwrap_or_default());
        return ok_str(format!("{:x}  -\n", h.finalize()), 0);
    }
    let mut out = String::new();
    let mut hits = 0u32;
    for f in args {
        let p = match rt.resolve_path(cwd, f) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        match rt.file_cache.read_bytes(&p) {
            Ok((bytes, hit)) => {
                if hit {
                    hits += 1;
                }
                let mut h = Sha256::new();
                h.update(&*bytes);
                out.push_str(&format!("{:x}  {}\n", h.finalize(), f));
            }
            Err(e) => return err_str(1, format!("sha256sum: {}: {}", f, e)),
        }
    }
    ok_str(out, hits)
}

fn bi_ls(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut show_all = false;
    let mut long_fmt = false;
    let mut target = ".".to_string();
    for a in args {
        if a.starts_with('-') {
            if a.contains('a') {
                show_all = true;
            }
            if a.contains('l') {
                long_fmt = true;
            }
        } else {
            target = a.clone();
        }
    }
    let dir = match rt.resolve_path(cwd, &target) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    let Ok(rd) = fs::read_dir(&dir) else {
        return err_str(1, format!("ls: cannot access '{}'", target));
    };
    let mut entries = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if !show_all && name.starts_with('.') {
            continue;
        }
        let meta = ent.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        entries.push((name, is_dir, size));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (name, is_dir, size) in entries {
        if long_fmt {
            out.push_str(&format!(
                "{} {:>10} {}{}\n",
                if is_dir { "d" } else { "-" },
                size,
                name,
                if is_dir { "/" } else { "" }
            ));
        } else {
            out.push_str(&format!("{}{}\n", name, if is_dir { "/" } else { "" }));
        }
    }
    ok_str(out, 0)
}

fn bi_mkdir(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut parents = false;
    let mut paths = Vec::new();
    for a in args {
        if a == "-p" {
            parents = true;
        } else {
            paths.push(a);
        }
    }
    for p_str in paths {
        let p = match rt.resolve_path(cwd, p_str) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        let res = if parents {
            fs::create_dir_all(&p)
        } else {
            fs::create_dir(&p)
        };
        if let Err(e) = res {
            return err_str(1, format!("mkdir: {}: {}", p_str, e));
        }
    }
    ok_str(String::new(), 0)
}

fn bi_touch(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    for p_str in args {
        let p = match rt.resolve_path(cwd, p_str) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        if !p.exists() {
            if let Err(e) = fs::write(&p, b"") {
                return err_str(1, format!("touch: {}: {}", p_str, e));
            }
        }
        rt.file_cache.invalidate(&p);
    }
    ok_str(String::new(), 0)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

fn bi_cp(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut recursive = false;
    let mut paths = Vec::new();
    for a in args {
        if a.starts_with('-') {
            if a.contains('r') || a.contains('R') || a.contains('a') {
                recursive = true;
            }
        } else {
            paths.push(a);
        }
    }
    if paths.len() < 2 {
        return err_str(1, "cp: missing source/destination".to_string());
    }
    let src = match rt.resolve_path(cwd, paths[0]) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    let dst = match rt.resolve_path(cwd, paths[1]) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    if src.is_dir() {
        if !recursive {
            return err_str(1, format!("cp: -r not specified; omitting directory '{}'", paths[0]));
        }
        if let Err(e) = copy_dir_recursive(&src, &dst) {
            return err_str(1, format!("cp: {}", e));
        }
    } else if let Err(e) = fs::copy(&src, &dst) {
        return err_str(1, format!("cp: {}", e));
    }
    rt.file_cache.invalidate(&dst);
    ok_str(String::new(), 0)
}

fn bi_mv(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if paths.len() < 2 {
        return err_str(1, "mv: missing source/destination".to_string());
    }
    let src = match rt.resolve_path(cwd, paths[0]) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    let dst = match rt.resolve_path(cwd, paths[1]) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    if let Err(e) = fs::rename(&src, &dst) {
        return err_str(1, format!("mv: {}", e));
    }
    rt.file_cache.invalidate(&src);
    rt.file_cache.invalidate(&dst);
    ok_str(String::new(), 0)
}

fn bi_rm(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut recursive = false;
    let mut force = false;
    let mut paths = Vec::new();
    for a in args {
        if a.starts_with('-') {
            if a.contains('r') || a.contains('R') {
                recursive = true;
            }
            if a.contains('f') {
                force = true;
            }
        } else {
            paths.push(a);
        }
    }
    for p_str in paths {
        let p = match rt.resolve_path(cwd, p_str) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        if !p.exists() {
            if force {
                continue;
            }
            return err_str(1, format!("rm: cannot remove '{}': not found", p_str));
        }
        let res = if p.is_dir() {
            if recursive {
                fs::remove_dir_all(&p)
            } else {
                fs::remove_dir(&p)
            }
        } else {
            fs::remove_file(&p)
        };
        if let Err(e) = res {
            if !force {
                return err_str(1, format!("rm: {}: {}", p_str, e));
            }
        }
        rt.file_cache.invalidate(&p);
    }
    ok_str(String::new(), 0)
}

fn bi_sort(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> SimpleExecStep {
    let mut reverse = false;
    let mut numeric = false;
    let mut unique = false;
    let mut files = Vec::new();
    for a in args {
        if a.starts_with('-') {
            if a.contains('r') {
                reverse = true;
            }
            if a.contains('n') {
                numeric = true;
            }
            if a.contains('u') {
                unique = true;
            }
        } else {
            files.push(a.clone());
        }
    }
    let (text, hits) = match read_input_text(rt, &files, cwd, stdin_data) {
        Ok(v) => v,
        Err(e) => return err_str(1, format!("sort: {}", e)),
    };
    let mut lines: Vec<&str> = text.lines().collect();
    if numeric {
        lines.sort_by(|a, b| {
            let fa = a.trim().split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let fb = b.trim().split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
        });
    } else {
        lines.sort_unstable();
    }
    if reverse {
        lines.reverse();
    }
    if unique {
        lines.dedup();
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    ok_str(out, hits)
}

fn bi_uniq(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> SimpleExecStep {
    let mut count = false;
    let mut files = Vec::new();
    for a in args {
        if a == "-c" {
            count = true;
        } else {
            files.push(a.clone());
        }
    }
    let (text, hits) = match read_input_text(rt, &files, cwd, stdin_data) {
        Ok(v) => v,
        Err(e) => return err_str(1, format!("uniq: {}", e)),
    };
    let mut out = String::new();
    let mut prev: Option<&str> = None;
    let mut cnt = 0usize;
    for line in text.lines() {
        if prev == Some(line) {
            cnt += 1;
        } else {
            if let Some(p) = prev {
                if count {
                    out.push_str(&format!("{:>7} {}\n", cnt, p));
                } else {
                    out.push_str(&format!("{}\n", p));
                }
            }
            prev = Some(line);
            cnt = 1;
        }
    }
    if let Some(p) = prev {
        if count {
            out.push_str(&format!("{:>7} {}\n", cnt, p));
        } else {
            out.push_str(&format!("{}\n", p));
        }
    }
    ok_str(out, hits)
}

fn bi_cut(rt: &Runtime, args: &[String], cwd: &Path, stdin_data: Option<&[u8]>) -> SimpleExecStep {
    let mut delim = '\t';
    let mut field_spec = String::from("1");
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-d" && i + 1 < args.len() {
            delim = args[i + 1].chars().next().unwrap_or('\t');
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("-d") {
            delim = rest.chars().next().unwrap_or('\t');
            i += 1;
        } else if args[i] == "-f" && i + 1 < args.len() {
            field_spec = args[i + 1].clone();
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("-f") {
            field_spec = rest.to_string();
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }
    let fields: Vec<usize> = field_spec
        .split(',')
        .filter_map(|x| x.trim().parse::<usize>().ok())
        .collect();
    let (text, hits) = match read_input_text(rt, &files, cwd, stdin_data) {
        Ok(v) => v,
        Err(e) => return err_str(1, format!("cut: {}", e)),
    };
    let mut out = String::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split(delim).collect();
        let chosen: Vec<&str> = fields
            .iter()
            .filter_map(|&f| f.checked_sub(1).and_then(|idx| parts.get(idx).copied()))
            .collect();
        out.push_str(&chosen.join(&delim.to_string()));
        out.push('\n');
    }
    ok_str(out, hits)
}

fn bi_tr(args: &[String], stdin_data: Option<&[u8]>) -> SimpleExecStep {
    let input = String::from_utf8_lossy(stdin_data.unwrap_or_default()).into_owned();
    if args.len() >= 2 && args[0] == "-d" {
        let del: Vec<char> = args[1].chars().collect();
        let out: String = input.chars().filter(|c| !del.contains(c)).collect();
        return ok_str(out, 0);
    }
    if args.len() >= 2 {
        let from: Vec<char> = expand_tr_set(&args[0]);
        let to: Vec<char> = expand_tr_set(&args[1]);
        let out: String = input
            .chars()
            .map(|c| {
                if let Some(pos) = from.iter().position(|&x| x == c) {
                    *to.get(pos).or_else(|| to.last()).unwrap_or(&c)
                } else {
                    c
                }
            })
            .collect();
        return ok_str(out, 0);
    }
    ok_str(input, 0)
}

fn expand_tr_set(s: &str) -> Vec<char> {
    if s == "a-z" || s == "[:lower:]" {
        return ('a'..='z').collect();
    }
    if s == "A-Z" || s == "[:upper:]" {
        return ('A'..='Z').collect();
    }
    s.chars().collect()
}

fn bi_tee(rt: &Runtime, args: &[String], cwd: &Path, stdin_data: Option<&[u8]>) -> SimpleExecStep {
    let mut append = false;
    let mut files = Vec::new();
    for a in args {
        if a == "-a" {
            append = true;
        } else {
            files.push(a);
        }
    }
    let data = stdin_data.unwrap_or_default();
    for f in files {
        let p = match rt.resolve_path(cwd, f) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        let res = if append {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&p)
                .and_then(|mut fh| std::io::Write::write_all(&mut fh, data))
        } else {
            fs::write(&p, data)
        };
        rt.file_cache.invalidate(&p);
        if let Err(e) = res {
            return err_str(1, format!("tee: {}: {}", f, e));
        }
    }
    SimpleExecStep {
        exit_code: 0,
        stdout: data.to_vec(),
        stderr: String::new(),
        used_builtin: true,
        cache_hits: 0,
        pipe_detached: false,
        raw_bytes_hint: None,
    }
}

fn bi_diff(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let files: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if files.len() < 2 {
        return err_str(1, "diff: expected two file paths".to_string());
    }
    let p1 = match rt.resolve_path(cwd, files[0]) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    let p2 = match rt.resolve_path(cwd, files[1]) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    let (t1, h1) = match rt.file_cache.read_to_string(&p1) {
        Ok(v) => v,
        Err(e) => return err_str(1, format!("diff: {}: {}", files[0], e)),
    };
    let (t2, h2) = match rt.file_cache.read_to_string(&p2) {
        Ok(v) => v,
        Err(e) => return err_str(1, format!("diff: {}: {}", files[1], e)),
    };
    if t1 == t2 {
        return ok_str(String::new(), u32::from(h1) + u32::from(h2));
    }
    let l1: Vec<&str> = t1.lines().collect();
    let l2: Vec<&str> = t2.lines().collect();
    let mut out = format!("--- {}\n+++ {}\n", files[0], files[1]);
    let max_len = l1.len().max(l2.len());
    for i in 0..max_len {
        match (l1.get(i), l2.get(i)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => {
                out.push_str(&format!("@@ L{} @@\n-{}\n+{}\n", i + 1, a, b));
            }
            (Some(a), None) => out.push_str(&format!("@@ L{} @@\n-{}\n", i + 1, a)),
            (None, Some(b)) => out.push_str(&format!("@@ L{} @@\n+{}\n", i + 1, b)),
            (None, None) => {}
        }
    }
    SimpleExecStep {
        exit_code: 1,
        stdout: out.into_bytes(),
        stderr: String::new(),
        used_builtin: true,
        cache_hits: u32::from(h1) + u32::from(h2),
        pipe_detached: false,
        raw_bytes_hint: None,
    }
}

/// Fast parallel in-process `rg` / `grep` backed by `ignore` + `file_cache`
fn bi_rg(
    rt: &Runtime,
    _name: &str,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> Option<SimpleExecStep> {
    let mut ignore_case = false;
    let mut invert_match = false;
    let mut fixed_strings = false;
    let mut word_regexp = false;
    let mut files_only = false;
    let mut list_files = false;
    let mut count_only = false;
    let mut flat_lines = false;
    let mut before_ctx = 0usize;
    let mut after_ctx = 0usize;
    let mut max_count: Option<usize> = None;
    let mut glob_filter: Option<String> = None;
    let mut explicit_patterns: Vec<String> = Vec::new();
    let mut positional = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--ignore-case" => ignore_case = true,
            "--invert-match" => invert_match = true,
            "--fixed-strings" => fixed_strings = true,
            "--word-regexp" => word_regexp = true,
            "--no-heading" | "--with-filename" => flat_lines = true,
            "--line-number" | "--color=never" => {}
            "--files-with-matches" => files_only = true,
            "--files" => list_files = true,
            "--count" | "--counts" => count_only = true,
            "-e" | "--regexp" if i + 1 < args.len() => {
                explicit_patterns.push(args[i + 1].clone());
                i += 1;
            }
            "-g" | "--glob" if i + 1 < args.len() => {
                glob_filter = Some(args[i + 1].clone());
                i += 1;
            }
            "-C" | "--context" if i + 1 < args.len() => {
                let n = args[i + 1].parse().unwrap_or(0);
                before_ctx = n;
                after_ctx = n;
                i += 1;
            }
            "-A" | "--after-context" if i + 1 < args.len() => {
                after_ctx = args[i + 1].parse().unwrap_or(0);
                i += 1;
            }
            "-B" | "--before-context" if i + 1 < args.len() => {
                before_ctx = args[i + 1].parse().unwrap_or(0);
                i += 1;
            }
            "-m" | "--max-count" if i + 1 < args.len() => {
                max_count = args[i + 1].parse().ok();
                i += 1;
            }
            "--json" | "-P" | "--pcre2" | "-U" | "--multiline" => {
                if rt.root_fence.is_none() {
                    return None;
                }
            }
            a if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 => {
                // Parse combined short flags like `-rni`, `-in`, `-rnw`, `-vF`
                for ch in a[1..].chars() {
                    match ch {
                        'i' => ignore_case = true,
                        'v' => invert_match = true,
                        'F' => fixed_strings = true,
                        'w' => word_regexp = true,
                        'l' => files_only = true,
                        'c' => count_only = true,
                        'n' | 'H' | 'r' | 'R' | 'E' | 's' | 'I' => {}
                        _ => {}
                    }
                }
            }
            a if a.starts_with("--") => {}
            a => positional.push(a.to_string()),
        }
        i += 1;
    }

    if list_files {
        let root_str = positional.first().map(|s| s.as_str()).unwrap_or(".");
        let root = match rt.resolve_path(cwd, root_str) {
            Ok(p) => p,
            Err(e) => return Some(err_str(1, e)),
        };
        let files = collect_files(&root, glob_filter.as_deref());
        let mut out = String::new();
        for f in files {
            let rel = f.strip_prefix(cwd).unwrap_or(&f);
            out.push_str(&format!("{}\n", rel.display()));
        }
        return Some(ok_str(out, 0));
    }

    let (patterns, target_args): (Vec<String>, &[String]) = if !explicit_patterns.is_empty() {
        (explicit_patterns, &positional[..])
    } else if let Some((first, rest)) = positional.split_first() {
        (vec![first.clone()], rest)
    } else {
        return Some(err_str(2, "rg: missing search pattern".to_string()));
    };

    let combined_pat = patterns
        .iter()
        .map(|p| {
            let core = if fixed_strings {
                regex::escape(p)
            } else {
                p.clone()
            };
            if word_regexp {
                format!(r"\b(?:{})\b", core)
            } else {
                format!("(?:{})", core)
            }
        })
        .collect::<Vec<_>>()
        .join("|");

    let re = match RegexBuilder::new(&combined_pat)
        .case_insensitive(ignore_case)
        .build()
    {
        Ok(r) => r,
        Err(e) => return Some(err_str(2, format!("rg: invalid regex: {}", e))),
    };

    let matches_line = |line: &str| -> bool { re.is_match(line) ^ invert_match };

    // Search stdin if piped and no path args given
    if target_args.is_empty() && stdin_data.is_some() {
        let text = String::from_utf8_lossy(stdin_data.unwrap_or_default());
        let mut out = String::new();
        let mut matches = 0usize;
        for (idx, line) in text.lines().enumerate() {
            if matches_line(line) {
                matches += 1;
                if !count_only {
                    out.push_str(&format!("{}:{}\n", idx + 1, line));
                }
                if max_count.map(|m| matches >= m).unwrap_or(false) {
                    break;
                }
            }
        }
        if count_only {
            out = format!("{}\n", matches);
        }
        return Some(SimpleExecStep {
            exit_code: if matches > 0 { 0 } else { 1 },
            stdout: out.into_bytes(),
            stderr: String::new(),
            used_builtin: true,
            cache_hits: 0,
            pipe_detached: false,
            raw_bytes_hint: None,
        });
    }

    // Support searching directly inside spilled output buffer `@out1`
    if target_args.len() == 1 {
        if let Some(spilled) = rt.output_store.get(&target_args[0]) {
            let mut out = String::new();
            let mut matches = 0usize;
            for (idx, line) in spilled.lines().enumerate() {
                if matches_line(line) {
                    matches += 1;
                    if !count_only {
                        out.push_str(&format!("L{}: {}\n", idx + 1, line));
                    }
                    if max_count.map(|m| matches >= m).unwrap_or(false) {
                        break;
                    }
                }
            }
            if count_only {
                out = format!("{}\n", matches);
            }
            return Some(SimpleExecStep {
                exit_code: if matches > 0 { 0 } else { 1 },
                stdout: out.into_bytes(),
                stderr: String::new(),
                used_builtin: true,
                cache_hits: 1,
                pipe_detached: false,
                raw_bytes_hint: None,
            });
        }
    }

    let targets: Vec<&str> = if !target_args.is_empty() {
        target_args.iter().map(|s| s.as_str()).collect()
    } else {
        vec!["."]
    };

    let mut all_files = Vec::new();
    for t in targets {
        let resolved = match rt.resolve_path(cwd, t) {
            Ok(p) => p,
            Err(e) => return Some(err_str(1, e)),
        };
        if resolved.is_file() {
            all_files.push(resolved);
        } else if resolved.is_dir() {
            all_files.extend(collect_files(&resolved, glob_filter.as_deref()));
        }
    }

    let cache_hits = AtomicU32::new(0);
    let per_file: Vec<String> = all_files
        .par_iter()
        .filter_map(|path| {
            let (bytes, hit) = rt.file_cache.read_bytes(path).ok()?;
            if hit {
                cache_hits.fetch_add(1, Ordering::Relaxed);
            }
            if bytes.iter().take(512).any(|&b| b == 0) {
                return None;
            }
            let text = std::str::from_utf8(&bytes).ok()?;
            let rel = path.strip_prefix(cwd).unwrap_or(path);
            let rel_str = rel.display().to_string();

            let lines: Vec<&str> = text.lines().collect();
            let mut match_indices = Vec::new();
            for (idx, line) in lines.iter().enumerate() {
                if matches_line(line) {
                    match_indices.push(idx);
                    if max_count.map(|m| match_indices.len() >= m).unwrap_or(false) {
                        break;
                    }
                }
            }
            if match_indices.is_empty() {
                return None;
            }
            if files_only {
                return Some(format!("{}\n", rel_str));
            }
            if count_only {
                return Some(format!("{}:{}\n", rel_str, match_indices.len()));
            }
            let mut buf = String::new();
            let mut emitted = BTreeSet::new();
            if !flat_lines {
                buf.push_str(&format!("## {}\n", rel_str));
            }
            for m_idx in match_indices {
                let lo = m_idx.saturating_sub(before_ctx);
                let hi = (m_idx + after_ctx + 1).min(lines.len());
                for j in lo..hi {
                    if emitted.insert(j) {
                        if flat_lines {
                            buf.push_str(&format!("{}:{}:{}\n", rel_str, j + 1, lines[j]));
                        } else {
                            buf.push_str(&format!("{}: {}\n", j + 1, lines[j]));
                        }
                    }
                }
            }
            Some(buf)
        })
        .collect();

    let out: String = per_file.concat();
    let exit_code = if out.is_empty() { 1 } else { 0 };
    Some(SimpleExecStep {
        exit_code,
        stdout: out.into_bytes(),
        stderr: String::new(),
        used_builtin: true,
        cache_hits: cache_hits.load(Ordering::Relaxed),
        pipe_detached: false,
        raw_bytes_hint: None,
    })
}

fn collect_files(root: &Path, glob_pat: Option<&str>) -> Vec<PathBuf> {
    let glob_re = glob_pat.and_then(glob_to_regex);
    let mut files = Vec::new();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .build();
    for entry in walker.flatten() {
        let p = entry.path();
        if p.is_file() {
            if let Some(ref re) = glob_re {
                let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                let full = p.to_string_lossy();
                if !re.is_match(&name) && !re.is_match(&full) {
                    continue;
                }
            }
            files.push(p.to_path_buf());
        }
    }
    files
}

fn glob_to_regex(glob: &str) -> Option<Regex> {
    let mut re = String::from("^");
    for ch in glob.chars() {
        match ch {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\' => {
                re.push('\\');
                re.push(ch);
            }
            c => re.push(c),
        }
    }
    re.push('$');
    RegexBuilder::new(&re).case_insensitive(true).build().ok()
}

fn bi_fd(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut ext_filter: Option<String> = None;
    let mut type_filter: Option<char> = None;
    let mut pattern: Option<String> = None;
    let mut root_str = ".".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-e" | "--extension" if i + 1 < args.len() => {
                ext_filter = Some(args[i + 1].trim_start_matches('.').to_ascii_lowercase());
                i += 2;
            }
            "-t" | "--type" if i + 1 < args.len() => {
                type_filter = args[i + 1].chars().next();
                i += 2;
            }
            a if a.starts_with('-') => i += 1,
            a => {
                if pattern.is_none() {
                    // If single path arg that is an existing directory, treat as root
                    if Path::new(a).is_dir() || cwd.join(a).is_dir() {
                        root_str = a.to_string();
                    } else {
                        pattern = Some(a.to_string());
                    }
                } else {
                    root_str = a.to_string();
                }
                i += 1;
            }
        }
    }

    let root = match rt.resolve_path(cwd, &root_str) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };
    let pat_re = pattern
        .as_deref()
        .and_then(|p| RegexBuilder::new(p).case_insensitive(true).build().ok());

    let mut results = Vec::new();
    let walker = WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .build();
    for entry in walker.flatten() {
        let p = entry.path();
        if p == root {
            continue;
        }
        if let Some(tf) = type_filter {
            if tf == 'f' && !p.is_file() {
                continue;
            }
            if tf == 'd' && !p.is_dir() {
                continue;
            }
        }
        if let Some(ref ext) = ext_filter {
            let f_ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if &f_ext != ext {
                continue;
            }
        }
        let rel = p.strip_prefix(cwd).unwrap_or(p);
        let rel_str = rel.display().to_string();
        if let Some(ref re) = pat_re {
            if !re.is_match(&rel_str) {
                continue;
            }
        }
        results.push(rel_str);
    }
    results.sort();
    let mut out = results.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    ok_str(out, 0)
}

/// POSIX-compatible `find <dir> [-name "*.rs"] [-iname "..."] [-type f|d] [-maxdepth N] [-path "..."]`
fn bi_find(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut root_str = ".".to_string();
    let mut name_re: Option<Regex> = None;
    let mut path_re: Option<Regex> = None;
    let mut type_filter: Option<char> = None;
    let mut max_depth: Option<usize> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-name" if i + 1 < args.len() => {
                name_re = glob_to_regex(&args[i + 1]);
                i += 2;
            }
            "-iname" if i + 1 < args.len() => {
                name_re = glob_to_regex(&args[i + 1]);
                i += 2;
            }
            "-path" | "-ipath" if i + 1 < args.len() => {
                path_re = glob_to_regex(&args[i + 1]);
                i += 2;
            }
            "-type" if i + 1 < args.len() => {
                type_filter = args[i + 1].chars().next();
                i += 2;
            }
            "-maxdepth" if i + 1 < args.len() => {
                max_depth = args[i + 1].parse::<usize>().ok();
                i += 2;
            }
            a if !a.starts_with('-') && i == 0 => {
                root_str = a.to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    let root = match rt.resolve_path(cwd, &root_str) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };

    let mut builder = WalkBuilder::new(&root);
    builder.hidden(false).git_ignore(true);
    if let Some(d) = max_depth {
        builder.max_depth(Some(d));
    }

    let mut results = Vec::new();
    for entry in builder.build().flatten() {
        let p = entry.path();
        if p == root && type_filter == Some('f') {
            continue;
        }
        if let Some(tf) = type_filter {
            if tf == 'f' && !p.is_file() {
                continue;
            }
            if tf == 'd' && !p.is_dir() {
                continue;
            }
        }
        if let Some(ref re) = name_re {
            let fname = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            if !re.is_match(&fname) {
                continue;
            }
        }
        let rel = p.strip_prefix(cwd).unwrap_or(p).display().to_string();
        if let Some(ref re) = path_re {
            if !re.is_match(&rel) && !re.is_match(&rel.replace('\\', "/")) {
                continue;
            }
        }
        results.push(rel);
    }
    results.sort();
    let mut out = results.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    ok_str(out, 0)
}

/// Ultra-compact repository map (`map [dir] [--depth N]`): 1-call workspace overview under ~2 KB
fn bi_map(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut root_str = ".".to_string();
    let mut max_depth = 3usize;
    let mut i = 0;
    while i < args.len() {
        if (args[i] == "--depth" || args[i] == "-d") && i + 1 < args.len() {
            max_depth = args[i + 1].parse().unwrap_or(3).clamp(1, 6);
            i += 2;
        } else if !args[i].starts_with('-') {
            root_str = args[i].clone();
            i += 1;
        } else {
            i += 1;
        }
    }
    let root = match rt.resolve_path(cwd, &root_str) {
        Ok(p) => p,
        Err(e) => return err_str(1, e),
    };

    let mut ext_counts: HashMap<String, usize> = HashMap::new();
    let mut key_files: Vec<String> = Vec::new();
    let mut tree_entries: Vec<String> = Vec::new();
    let mut total_files = 0usize;

    let walker = WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .max_depth(Some(max_depth))
        .build();

    for entry in walker.flatten() {
        let p = entry.path();
        if p == root {
            continue;
        }
        let rel = p.strip_prefix(&root).unwrap_or(p).display().to_string();
        if rel.starts_with(".git") {
            continue;
        }
        if p.is_file() {
            total_files += 1;
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_else(|| "none".to_string());
            *ext_counts.entry(ext).or_insert(0) += 1;
            let fname = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(
                fname.as_str(),
                "cargo.toml"
                    | "package.json"
                    | "pyproject.toml"
                    | "go.mod"
                    | "readme.md"
                    | "dockerfile"
                    | "docker-compose.yml"
                    | "makefile"
                    | "tsconfig.json"
                    | "wrangler.toml"
                    | "wrangler.jsonc"
            ) {
                key_files.push(rel.clone());
            }
            if tree_entries.len() < 80 {
                tree_entries.push(rel);
            }
        } else if p.is_dir() && tree_entries.len() < 80 {
            tree_entries.push(format!("{}/", rel));
        }
    }

    tree_entries.sort();
    key_files.sort();
    let mut exts: Vec<(String, usize)> = ext_counts.into_iter().collect();
    exts.sort_by(|a, b| b.1.cmp(&a.1));
    let lang_summary: Vec<String> = exts
        .into_iter()
        .take(6)
        .map(|(k, v)| format!(".{}:{}", k, v))
        .collect();

    let mut out = format!(
        "[map {} | {} files (depth<={}) | {}]\n",
        root_str,
        total_files,
        max_depth,
        lang_summary.join(" ")
    );
    if !key_files.is_empty() {
        out.push_str(&format!("Key: {}\n", key_files.join(", ")));
    }
    out.push_str(&tree_entries.join("\n"));
    if total_files > 80 {
        out.push_str(&format!("\n... (+{} more; use `fd` or `map <subdir>`)", total_files - 80));
    }
    out.push('\n');
    ok_str(out, 0)
}

/// Fast structural code outline built-in: `outline [--match <regex>] [path...]`
fn bi_outline(rt: &Runtime, args: &[String], cwd: &Path) -> SimpleExecStep {
    let mut match_re: Option<Regex> = None;
    let mut targets = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if (args[i] == "--match" || args[i] == "-m") && i + 1 < args.len() {
            match_re = RegexBuilder::new(&args[i + 1])
                .case_insensitive(true)
                .build()
                .ok();
            i += 2;
        } else {
            targets.push(args[i].clone());
            i += 1;
        }
    }
    if targets.is_empty() {
        targets.push(".".to_string());
    }

    let mut files = Vec::new();
    for t in targets {
        let p = match rt.resolve_path(cwd, &t) {
            Ok(p) => p,
            Err(e) => return err_str(1, e),
        };
        if p.is_file() {
            files.push(p);
        } else if p.is_dir() {
            files.extend(collect_files(&p, None));
        }
    }

    let re_sym = Regex::new(
        r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:export\s+)?(?:default\s+)?(fn|struct|enum|trait|impl|mod|class|interface|type|def|function|const\s+\w+\s*=\s*(?:async\s*)?\(|func)\s+([A-Za-z0-9_:<>\-\.]+)",
    )
    .unwrap();
    let re_md = Regex::new(r"^(#{1,4})\s+(.+)$").unwrap();

    let cache_hits = AtomicU32::new(0);
    let sections: Vec<String> = files
        .par_iter()
        .filter_map(|p| {
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(
                ext.as_str(),
                "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "cs" | "c" | "cpp"
                    | "h" | "hpp" | "md"
            ) {
                return None;
            }
            let (text, hit) = rt.file_cache.read_to_string(p).ok()?;
            if hit {
                cache_hits.fetch_add(1, Ordering::Relaxed);
            }
            let rel = p.strip_prefix(cwd).unwrap_or(p).display().to_string();
            let mut found = Vec::new();
            for (idx, line) in text.lines().enumerate() {
                let sym = if ext == "md" {
                    re_md
                        .captures(line)
                        .map(|c| format!("L{}: {} {}", idx + 1, &c[1], c[2].trim()))
                } else {
                    re_sym
                        .captures(line)
                        .map(|c| format!("L{}: {} {}", idx + 1, &c[1], &c[2]))
                };
                if let Some(s) = sym {
                    if let Some(ref mr) = match_re {
                        if !mr.is_match(&s) && !mr.is_match(line) {
                            continue;
                        }
                    }
                    found.push(s);
                }
            }
            if found.is_empty() {
                None
            } else {
                Some(format!("## {}\n{}\n", rel, found.join("\n")))
            }
        })
        .collect();

    ok_str(sections.join("\n"), cache_hits.load(Ordering::Relaxed))
}

/// Built-in `jq` subset (`.`, `.a.b`, `.[0]`, `.[]`, `keys`, `length`, `type`, `|` pipes, `-r`, `-c`)
/// Falls back to external `jq` for advanced syntax.
fn bi_jq(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> Option<SimpleExecStep> {
    let mut raw = false;
    let mut compact = false;
    let mut positional = Vec::new();
    for a in args {
        match a.as_str() {
            "-r" | "--raw-output" => raw = true,
            "-c" | "--compact-output" => compact = true,
            s if s.starts_with('-') => {
                if rt.root_fence.is_none() {
                    return None;
                }
            }
            s => positional.push(s.to_string()),
        }
    }
    let filter = positional.first().map(|s| s.as_str()).unwrap_or(".");
    if filter.contains("reduce") || filter.contains(" as ") || filter.contains("$ENV") {
        if rt.root_fence.is_none() {
            return None;
        }
    }
    let files = if positional.len() > 1 {
        positional[1..].to_vec()
    } else {
        Vec::new()
    };
    let (text, hits) = match read_input_text(rt, &files, cwd, stdin_data) {
        Ok(v) => v,
        Err(e) => return Some(err_str(1, format!("jq: {}", e))),
    };
    let root_val: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return Some(err_str(5, format!("jq: parse error: {}", e))),
    };
    let results = match eval_jq_pipeline(vec![root_val], filter) {
        Ok(vals) => vals,
        Err(_) if rt.root_fence.is_none() => return None,
        Err(e) => return Some(err_str(3, format!("jq: {}", e))),
    };
    let mut out = String::new();
    for v in results {
        if raw {
            if let Value::String(s) = v {
                out.push_str(&s);
                out.push('\n');
                continue;
            }
        }
        let s = if compact {
            serde_json::to_string(&v).unwrap_or_default()
        } else {
            serde_json::to_string_pretty(&v).unwrap_or_default()
        };
        out.push_str(&s);
        out.push('\n');
    }
    Some(ok_str(out, hits))
}

fn eval_jq_pipeline(mut values: Vec<Value>, filter: &str) -> Result<Vec<Value>, String> {
    for stage in filter.split('|').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let mut next = Vec::new();
        for v in values {
            match stage {
                "." => next.push(v),
                "keys" => match v {
                    Value::Object(map) => {
                        let mut ks: Vec<Value> = map.keys().map(|k| Value::String(k.clone())).collect();
                        ks.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                        next.push(Value::Array(ks));
                    }
                    Value::Array(arr) => {
                        let ks = (0..arr.len()).map(|i| Value::from(i)).collect();
                        next.push(Value::Array(ks));
                    }
                    _ => return Err("keys requires object or array".to_string()),
                },
                "length" => {
                    let n = match v {
                        Value::Array(a) => a.len(),
                        Value::Object(m) => m.len(),
                        Value::String(s) => s.chars().count(),
                        Value::Null => 0,
                        _ => return Err("length unsupported on primitive".to_string()),
                    };
                    next.push(Value::from(n));
                }
                "type" => {
                    let t = match v {
                        Value::Null => "null",
                        Value::Bool(_) => "boolean",
                        Value::Number(_) => "number",
                        Value::String(_) => "string",
                        Value::Array(_) => "array",
                        Value::Object(_) => "object",
                    };
                    next.push(Value::String(t.to_string()));
                }
                s if s.starts_with('.') => {
                    next.extend(eval_jq_path(v, s)?);
                }
                _ => return Err(format!("unsupported jq stage '{}'", stage)),
            }
        }
        values = next;
    }
    Ok(values)
}

fn eval_jq_path(val: Value, expr: &str) -> Result<Vec<Value>, String> {
    let mut cur = vec![val];
    let mut rest = expr.trim_start_matches('.');
    while !rest.is_empty() {
        if rest.starts_with("[]") {
            let mut next = Vec::new();
            for v in cur {
                match v {
                    Value::Array(arr) => next.extend(arr),
                    Value::Object(map) => next.extend(map.into_values()),
                    _ => {}
                }
            }
            cur = next;
            rest = rest[2..].trim_start_matches('.');
        } else if rest.starts_with('[') {
            let Some(close) = rest.find(']') else {
                return Err("unclosed '['".to_string());
            };
            let idx_str = rest[1..close].trim().trim_matches('"');
            let mut next = Vec::new();
            if let Ok(idx) = idx_str.parse::<usize>() {
                for v in cur {
                    next.push(v.get(idx).cloned().unwrap_or(Value::Null));
                }
            } else {
                for v in cur {
                    next.push(v.get(idx_str).cloned().unwrap_or(Value::Null));
                }
            }
            cur = next;
            rest = rest[close + 1..].trim_start_matches('.');
        } else {
            let end = rest
                .find(|c| c == '.' || c == '[')
                .unwrap_or(rest.len());
            let key = rest[..end].trim_end_matches('?');
            let mut next = Vec::new();
            for v in cur {
                next.push(v.get(key).cloned().unwrap_or(Value::Null));
            }
            cur = next;
            rest = rest[end..].trim_start_matches('.');
        }
    }
    Ok(cur)
}

/// Built-in `sed` for common `s/pat/rep/g` and `-n '10,20p'`
fn bi_sed(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> Option<SimpleExecStep> {
    let mut quiet = false;
    let mut scripts = Vec::new();
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" => quiet = true,
            "-e" if i + 1 < args.len() => {
                scripts.push(args[i + 1].clone());
                i += 1;
            }
            a if a.starts_with('-') => {
                if rt.root_fence.is_none() {
                    return None;
                }
            }
            a => {
                if scripts.is_empty() {
                    scripts.push(a.to_string());
                } else {
                    files.push(a.to_string());
                }
            }
        }
        i += 1;
    }
    let Some(script) = scripts.first() else {
        return Some(err_str(1, "sed: missing script".to_string()));
    };
    let (text, hits) = match read_input_text(rt, &files, cwd, stdin_data) {
        Ok(v) => v,
        Err(e) => return Some(err_str(1, format!("sed: {}", e))),
    };

    // Handle `10,20p`
    if quiet && script.ends_with('p') {
        let range = script.trim_end_matches('p');
        if let Some((a, b)) = range.split_once(',') {
            if let (Ok(s), Ok(e)) = (a.parse::<usize>(), b.parse::<usize>()) {
                let mut out = String::new();
                for (idx, line) in text.lines().enumerate() {
                    let ln = idx + 1;
                    if ln >= s && ln <= e {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                return Some(ok_str(out, hits));
            }
        }
    }

    // Handle `s/pat/rep/[g][i]`
    if let Some(rest) = script.strip_prefix('s') {
        let Some(delim) = rest.chars().next() else {
            return None;
        };
        let parts: Vec<&str> = rest[delim.len_utf8()..].split(delim).collect();
        if parts.len() >= 3 {
            let pat = parts[0];
            let rep = parts[1];
            let flags = parts[2];
            let global = flags.contains('g');
            let icase = flags.contains('i');
            let re = match RegexBuilder::new(pat).case_insensitive(icase).build() {
                Ok(r) => r,
                Err(e) => return Some(err_str(1, format!("sed: regex error: {}", e))),
            };
            let mut out = String::new();
            for line in text.lines() {
                let replaced = if global {
                    re.replace_all(line, rep)
                } else {
                    re.replace(line, rep)
                };
                out.push_str(&replaced);
                out.push('\n');
            }
            return Some(ok_str(out, hits));
        }
    }

    if rt.root_fence.is_none() {
        None
    } else {
        Some(err_str(1, format!("sed: unsupported script '{}'", script)))
    }
}

/// Built-in `awk` for fast log analytics: `-F <sep>`, `/regex/ {print $1, $2}`, `{print NR, $0}`
fn bi_awk(
    rt: &Runtime,
    args: &[String],
    cwd: &Path,
    stdin_data: Option<&[u8]>,
) -> Option<SimpleExecStep> {
    let mut sep: Option<String> = None;
    let mut prog: Option<String> = None;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-F" && i + 1 < args.len() {
            sep = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("-F") {
            sep = Some(rest.to_string());
            i += 1;
        } else if prog.is_none() {
            prog = Some(args[i].clone());
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }
    let prog = prog?;
    let trimmed = prog.trim();

    // Parse optional `/pattern/` before `{print ...}`
    let (filter_re, body) = if let Some(rest) = trimmed.strip_prefix('/') {
        let end = rest.find('/')?;
        let re = Regex::new(&rest[..end]).ok()?;
        (Some(re), rest[end + 1..].trim())
    } else {
        (None, trimmed)
    };

    let inner = body.strip_prefix('{')?.strip_suffix('}')?.trim();
    let expr_list = inner.strip_prefix("print")?.trim();
    let exprs: Vec<&str> = if expr_list.is_empty() {
        vec!["$0"]
    } else {
        expr_list.split(',').map(|s| s.trim()).collect()
    };

    // Validate all tokens are simple ($0, $N, NR, NF, or quoted literals)
    for e in &exprs {
        let valid = *e == "NR"
            || *e == "NF"
            || (e.starts_with('$') && e[1..].parse::<usize>().is_ok())
            || (e.starts_with('"') && e.ends_with('"'));
        if !valid {
            return if rt.root_fence.is_none() {
                None
            } else {
                Some(err_str(1, format!("awk: unsupported expression '{}'", e)))
            };
        }
    }

    let (text, hits) = match read_input_text(rt, &files, cwd, stdin_data) {
        Ok(v) => v,
        Err(e) => return Some(err_str(1, format!("awk: {}", e))),
    };

    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        if let Some(ref re) = filter_re {
            if !re.is_match(line) {
                continue;
            }
        }
        let fields: Vec<&str> = match sep.as_deref() {
            Some(s) => line.split(s).collect(),
            None => line.split_whitespace().collect(),
        };
        let nr = idx + 1;
        let nf = fields.len();
        let rendered: Vec<String> = exprs
            .iter()
            .map(|e| match *e {
                "NR" => nr.to_string(),
                "NF" => nf.to_string(),
                "$0" => line.to_string(),
                s if s.starts_with('$') => {
                    let n: usize = s[1..].parse().unwrap_or(0);
                    n.checked_sub(1)
                        .and_then(|k| fields.get(k))
                        .copied()
                        .unwrap_or("")
                        .to_string()
                }
                s if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 => {
                    s[1..s.len() - 1].to_string()
                }
                _ => String::new(),
            })
            .collect();
        out.push_str(&rendered.join(" "));
        out.push('\n');
    }

    Some(ok_str(out, hits))
}

/// Built-in `fetch <url> [--query "..."] [--find "<regex>"] [--section "..."] [--lines A-B] [--max-chars N] [--raw]`
fn bi_fetch(rt: &Runtime, args: &[String]) -> SimpleExecStep {
    let mut url: Option<String> = None;
    let mut query: Option<String> = None;
    let mut find_regex: Option<String> = None;
    let mut section: Option<String> = None;
    let mut lines_range: Option<(usize, usize)> = None;
    let mut max_chars = DEFAULT_MAX_CHARS;
    let mut raw_mode = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--query" | "-q" if i + 1 < args.len() => {
                query = Some(args[i + 1].clone());
                i += 2;
            }
            "--find" | "-f" if i + 1 < args.len() => {
                find_regex = Some(args[i + 1].clone());
                i += 2;
            }
            "--section" | "-s" if i + 1 < args.len() => {
                section = Some(args[i + 1].clone());
                i += 2;
            }
            "--lines" | "-l" if i + 1 < args.len() => {
                lines_range = parse_range(&args[i + 1]);
                i += 2;
            }
            "--max-chars" if i + 1 < args.len() => {
                max_chars = args[i + 1].parse().unwrap_or(DEFAULT_MAX_CHARS);
                i += 2;
            }
            "--raw" => {
                raw_mode = true;
                i += 1;
            }
            a if !a.starts_with('-') && url.is_none() => {
                url = Some(a.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(target_url) = url else {
        return err_str(
            1,
            "usage: fetch <url> [--query \"...\"] [--find \"<regex>\"] [--section \"...\"] [--lines A-B] [--max-chars N] [--raw]"
                .to_string(),
        );
    };

    if let Err(e) = distill::is_ssrf_blocked(&target_url) {
        return err_str(1, e);
    }

    let (page, cache_hit) = if let Some(cached) = rt.web_cache.get(&target_url) {
        (cached, true)
    } else {
        let resp = match ureq::get(&target_url)
            .set("User-Agent", "boltsh/0.2 (+https://github.com/local/boltsh)")
            .timeout(std::time::Duration::from_secs(15))
            .call()
        {
            Ok(r) => r,
            Err(e) => return err_str(1, format!("fetch error for {}: {}", target_url, e)),
        };
        if let Err(e) = distill::is_ssrf_blocked(resp.get_url()) {
            return err_str(1, format!("redirect blocked by SSRF guard: {}", e));
        }
        let content_type = resp.content_type().to_ascii_lowercase();
        let body = match resp.into_string() {
            Ok(b) => b,
            Err(e) => return err_str(1, format!("fetch read error: {}", e)),
        };
        let raw_bytes = body.len();
        let (title, markdown) = if content_type.contains("html") || body.trim_start().starts_with('<')
        {
            distill::html_to_markdown(&body)
        } else {
            (String::new(), body.clone())
        };
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let page = CachedWebPage {
            url: target_url.clone(),
            fetched_at_unix: now_unix,
            title,
            raw_bytes,
            markdown,
            raw_body: body,
        };
        rt.web_cache.put(page.clone());
        (page, false)
    };

    let output = if raw_mode {
        page.raw_body
    } else {
        distill::distill_markdown(
            &page.markdown,
            &target_url,
            &page.title,
            page.raw_bytes,
            max_chars,
            query.as_deref(),
            find_regex.as_deref(),
            section.as_deref(),
            lines_range,
        )
    };

    SimpleExecStep {
        exit_code: 0,
        stdout: output.into_bytes(),
        stderr: String::new(),
        used_builtin: true,
        cache_hits: u32::from(cache_hit),
        pipe_detached: false,
        raw_bytes_hint: Some(page.raw_bytes),
    }
}
