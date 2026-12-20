use regex::Regex;
use std::net::IpAddr;
use std::sync::OnceLock;

pub fn is_ssrf_blocked(url: &str) -> Result<(), String> {
    let lower = url.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("fetch only supports http:// and https:// URLs".to_string());
    }
    let after_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or("");
    let authority = after_scheme.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port
            .trim_start_matches('[')
            .split(']')
            .next()
            .unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    if host.is_empty() {
        return Err("invalid URL: empty host".to_string());
    }
    if host == "localhost" || host == "127.0.0.1" || host == "::1" {
        return Ok(()); // Loopback permitted for local dev inspection
    }
    if host.ends_with(".local") || host.ends_with(".internal") || host == "metadata.google.internal"
    {
        return Err(format!("SSRF guard blocked internal host '{}'", host));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                let oct = v4.octets();
                let blocked = v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || (oct[0] == 100 && (oct[1] & 0b1100_0000) == 64); // CGNAT 100.64.0.0/10
                if blocked && !v4.is_loopback() {
                    return Err(format!("SSRF guard blocked private/reserved IP '{}'", ip));
                }
            }
            IpAddr::V6(v6) => {
                if !v6.is_loopback()
                    && (v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00
                        || (v6.segments()[0] & 0xffc0) == 0xfe80)
                {
                    return Err(format!("SSRF guard blocked private/link-local IPv6 '{}'", ip));
                }
            }
        }
    }
    Ok(())
}

pub fn html_to_markdown(html: &str) -> (String, String) {
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_STRIP_BLOCKS: OnceLock<Regex> = OnceLock::new();
    static RE_COMMENTS: OnceLock<Regex> = OnceLock::new();
    static RE_HEADING: OnceLock<Regex> = OnceLock::new();
    static RE_PRE: OnceLock<Regex> = OnceLock::new();
    static RE_LI: OnceLock<Regex> = OnceLock::new();
    static RE_BREAK: OnceLock<Regex> = OnceLock::new();
    static RE_TAGS: OnceLock<Regex> = OnceLock::new();

    let re_title = RE_TITLE.get_or_init(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
    let re_strip = RE_STRIP_BLOCKS.get_or_init(|| {
        Regex::new(
            r"(?is)<script[^>]*>.*?</script>|<style[^>]*>.*?</style>|<noscript[^>]*>.*?</noscript>|<svg[^>]*>.*?</svg>|<nav[^>]*>.*?</nav>|<footer[^>]*>.*?</footer>|<template[^>]*>.*?</template>",
        )
        .unwrap()
    });
    let re_comments = RE_COMMENTS.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    let re_heading =
        RE_HEADING.get_or_init(|| Regex::new(r"(?is)<h([1-6])[^>]*>(.*?)</h[1-6]>").unwrap());
    let re_pre = RE_PRE.get_or_init(|| Regex::new(r"(?is)<pre[^>]*>(.*?)</pre>").unwrap());
    let re_li = RE_LI.get_or_init(|| Regex::new(r"(?is)<li[^>]*>(.*?)</li>").unwrap());
    let re_break = RE_BREAK
        .get_or_init(|| Regex::new(r"(?is)</?(p|div|br|tr|section|article|blockquote)[^>]*>").unwrap());
    let re_tags = RE_TAGS.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());

    let title = re_title
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| decode_entities(&re_tags.replace_all(m.as_str(), "")).trim().to_string())
        .unwrap_or_default();

    let s = re_comments.replace_all(html, "");
    let s = re_strip.replace_all(&s, "\n");
    let s = re_heading.replace_all(&s, |caps: &regex::Captures| {
        let level: usize = caps[1].parse().unwrap_or(2);
        let hashes = "#".repeat(level.clamp(1, 6));
        let inner = re_tags.replace_all(&caps[2], "");
        format!("\n\n{} {}\n\n", hashes, inner.trim())
    });
    let s = re_pre.replace_all(&s, |caps: &regex::Captures| {
        let inner = re_tags.replace_all(&caps[1], "");
        format!("\n```\n{}\n```\n", inner.trim())
    });
    let s = re_li.replace_all(&s, |caps: &regex::Captures| {
        let inner = re_tags.replace_all(&caps[1], "");
        format!("\n- {}", inner.trim())
    });
    let s = re_break.replace_all(&s, "\n");
    let s = re_tags.replace_all(&s, "");
    let decoded = decode_entities(&s);

    // Collapse excessive whitespace while preserving headings & code blocks
    let mut out_lines = Vec::new();
    let mut blank_streak = 0usize;
    let mut in_code = false;
    for raw_line in decoded.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            out_lines.push(trimmed.to_string());
            blank_streak = 0;
            continue;
        }
        if in_code {
            out_lines.push(raw_line.trim_end().to_string());
            continue;
        }
        if trimmed.is_empty() {
            blank_streak += 1;
            if blank_streak <= 1 {
                out_lines.push(String::new());
            }
        } else {
            blank_streak = 0;
            out_lines.push(trimmed.to_string());
        }
    }

    (title, out_lines.join("\n").trim().to_string())
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&#x27;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&rarr;", "→")
}

pub fn distill_markdown(
    md: &str,
    source: &str,
    title: &str,
    raw_bytes: usize,
    max_chars: usize,
    query: Option<&str>,
    find_regex: Option<&str>,
    section: Option<&str>,
    lines_range: Option<(usize, usize)>,
) -> String {
    let lines: Vec<&str> = md.lines().collect();
    let total_lines = lines.len();

    // 0. Regex `--find` mode
    if let Some(pat) = find_regex {
        let re = match regex::RegexBuilder::new(pat).case_insensitive(true).build() {
            Ok(r) => r,
            Err(e) => return format!("[boltsh fetch --find] invalid regex '{}': {}\n", pat, e),
        };
        let mut out = format!(
            "[boltsh fetch --find \"{}\" | {} | {} total lines]\n",
            pat, source, total_lines
        );
        let mut hits = 0usize;
        for (i, line) in lines.iter().enumerate() {
            if re.is_match(line) {
                hits += 1;
                out.push_str(&format!("L{}: {}\n", i + 1, line));
                if max_chars > 0 && out.len() > max_chars.saturating_sub(120) {
                    out.push_str("... [more regex matches truncated]\n");
                    break;
                }
            }
        }
        if hits == 0 {
            out.push_str("(no matches)\n");
        }
        return clamp_chars(&out, max_chars);
    }

    // 1. Exact line range mode
    if let Some((start, end)) = lines_range {
        let s = start.max(1).min(total_lines.max(1));
        let e = end.max(s).min(total_lines);
        let mut out = format!(
            "[boltsh fetch | {} | lines {}-{} of {}]\n",
            source, s, e, total_lines
        );
        for idx in s..=e {
            if let Some(line) = lines.get(idx - 1) {
                out.push_str(&format!("L{}: {}\n", idx, line));
            }
        }
        return clamp_chars(&out, max_chars);
    }

    // 2. Section extraction mode
    if let Some(sec_q) = section {
        let needle = sec_q.to_ascii_lowercase();
        let mut start_idx: Option<(usize, usize)> = None;
        for (i, line) in lines.iter().enumerate() {
            if let Some((lvl, text)) = parse_heading(line) {
                if text.to_ascii_lowercase().contains(&needle) {
                    start_idx = Some((i, lvl));
                    break;
                }
            }
        }
        if let Some((s_idx, s_lvl)) = start_idx {
            let mut e_idx = total_lines;
            for (i, line) in lines.iter().enumerate().skip(s_idx + 1) {
                if let Some((lvl, _)) = parse_heading(line) {
                    if lvl <= s_lvl {
                        e_idx = i;
                        break;
                    }
                }
            }
            let mut out = format!(
                "[boltsh fetch --section \"{}\" | {} | L{}-L{} of {}]\n",
                sec_q,
                source,
                s_idx + 1,
                e_idx,
                total_lines
            );
            for i in s_idx..e_idx {
                out.push_str(&format!("L{}: {}\n", i + 1, lines[i]));
            }
            return clamp_chars(&out, max_chars);
        }
        return format!(
            "[boltsh fetch] section '{}' not found in {} ({} lines). Try --query or omit flags to see the structural map.\n",
            sec_q, source, total_lines
        );
    }

    // 3. Query ranked snippets mode
    if let Some(q) = query {
        let terms: Vec<String> = q
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let mut scored: Vec<(usize, usize)> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            let lower = line.to_ascii_lowercase();
            let hits: usize = terms.iter().filter(|t| lower.contains(t.as_str())).count();
            if hits > 0 {
                scored.push((hits, i));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut out = format!(
            "[boltsh fetch --query \"{}\" | {} | {} matching lines of {}]\n",
            q,
            source,
            scored.len(),
            total_lines
        );
        let mut emitted = std::collections::HashSet::new();
        for (_, idx) in scored.into_iter().take(20) {
            let lo = idx.saturating_sub(1);
            let hi = (idx + 2).min(total_lines);
            for j in lo..hi {
                if emitted.insert(j) {
                    out.push_str(&format!("L{}: {}\n", j + 1, lines[j]));
                }
            }
            out.push_str("---\n");
            if max_chars > 0 && out.len() > max_chars.saturating_sub(200) {
                break;
            }
        }
        return clamp_chars(&out, max_chars);
    }

    // 4. Fits inline directly
    if max_chars == 0 || md.len() <= max_chars {
        let mut out = String::new();
        if !title.is_empty() {
            out.push_str(&format!("# {}\n", title));
        }
        out.push_str(&format!(
            "[boltsh fetch | {} | {} lines | {} B raw -> {} B markdown]\n\n",
            source,
            total_lines,
            raw_bytes,
            md.len()
        ));
        out.push_str(md);
        return out;
    }

    // 5. Smart Structural Map (< max_chars)
    let mut headings: Vec<(usize, usize, String)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some((lvl, text)) = parse_heading(line) {
            headings.push((i + 1, lvl, text.to_string()));
        }
    }

    let mut out = String::new();
    out.push_str(&format!(
        "[boltsh smart_digest | {} | {} B raw -> {} lines markdown]\n",
        source, raw_bytes, total_lines
    ));
    if !title.is_empty() {
        out.push_str(&format!("Title: {}\n", title));
    }
    out.push_str(&format!(
        "Drill-down: fetch {} --section \"<heading>\" | --query \"<terms>\" | --lines A-B\n\n",
        source
    ));

    if !headings.is_empty() {
        out.push_str("## Structural Map (Cached 1h)\n");
        for (idx, (line_no, lvl, text)) in headings.iter().enumerate() {
            let next_line = headings
                .get(idx + 1)
                .map(|h| h.0.saturating_sub(1))
                .unwrap_or(total_lines);
            let indent = "  ".repeat(lvl.saturating_sub(1).min(3));
            out.push_str(&format!(
                "{}- L{}-L{}: {}\n",
                indent, line_no, next_line, text
            ));
            if out.len() > (max_chars * 65) / 100 {
                out.push_str(&format!(
                    "  ... ({} more headings omitted)\n",
                    headings.len().saturating_sub(idx + 1)
                ));
                break;
            }
        }
        out.push('\n');
    }

    out.push_str("## Opening Excerpt\n");
    for (i, line) in lines.iter().enumerate() {
        if out.len() + line.len() + 16 > max_chars.saturating_sub(80) {
            out.push_str(&format!(
                "... [omitted L{}-L{}; use --lines / --section / --query]\n",
                i + 1,
                total_lines
            ));
            break;
        }
        if !line.is_empty() {
            out.push_str(&format!("L{}: {}\n", i + 1, line));
        }
    }

    clamp_chars(&out, max_chars)
}

/// Strips ANSI escape sequences, collapses `\r` progress bar overwrites,
/// folds noisy build chatter and lockfile diffs, and deduplicates consecutive identical lines.
pub fn clean_output_noise(text: &str, cmd_name: &str) -> String {
    static RE_ANSI: OnceLock<Regex> = OnceLock::new();
    let re_ansi = RE_ANSI.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").unwrap()
    });

    // 1. Strip ANSI escapes
    let stripped = re_ansi.replace_all(text, "");

    // 2. Collapse carriage-return progress overwrites (`foo\rbar` -> `bar`) and fold lockfile diffs
    let is_git = cmd_name == "git";
    let is_build = matches!(
        cmd_name,
        "cargo" | "npm" | "npx" | "pnpm" | "yarn" | "pip" | "uv" | "go" | "dotnet" | "mvn" | "gradle"
    );

    let mut cleaned_lines: Vec<String> = Vec::new();
    let mut in_lockfile_diff = false;
    let mut lockfile_name = String::new();
    let mut lock_adds = 0usize;
    let mut lock_dels = 0usize;
    let mut chatter_count = 0usize;

    let flush_lock = |out: &mut Vec<String>, name: &mut String, adds: &mut usize, dels: &mut usize| {
        if !name.is_empty() {
            out.push(format!(
                "[lockfile diff folded: {} (+{}/-{} lines)]",
                name, adds, dels
            ));
            name.clear();
            *adds = 0;
            *dels = 0;
        }
    };
    let flush_chatter = |out: &mut Vec<String>, count: &mut usize| {
        if *count > 0 {
            out.push(format!("... [{} build progress lines folded]", *count));
            *count = 0;
        }
    };

    for raw_line in stripped.split('\n') {
        // Handle `\r` progress bar overwrites cleanly (ignoring trailing `\r` from CRLF)
        let line_no_crlf = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line = match line_no_crlf.rsplit_once('\r') {
            Some((_, after)) => after,
            None => line_no_crlf,
        };

        // Fold noisy lockfile hunks in `git diff`
        if is_git && line.starts_with("diff --git ") {
            if in_lockfile_diff {
                flush_lock(&mut cleaned_lines, &mut lockfile_name, &mut lock_adds, &mut lock_dels);
                in_lockfile_diff = false;
            }
            let lower = line.to_ascii_lowercase();
            if lower.contains("cargo.lock")
                || lower.contains("package-lock.json")
                || lower.contains("pnpm-lock.yaml")
                || lower.contains("yarn.lock")
                || lower.contains("poetry.lock")
            {
                in_lockfile_diff = true;
                lockfile_name = line.split_whitespace().last().unwrap_or("lockfile").to_string();
                continue;
            }
        }
        if in_lockfile_diff {
            if line.starts_with('+') && !line.starts_with("+++") {
                lock_adds += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                lock_dels += 1;
            }
            continue;
        }

        // Fold repetitive Downloading / Compiling / Unpacking progress chatter in builds
        if is_build {
            let t = line.trim_start();
            let is_chatter = t.starts_with("Downloading ")
                || t.starts_with("Downloaded ")
                || t.starts_with("Compiling ")
                || t.starts_with("Fresh ")
                || t.starts_with("Locking ")
                || t.starts_with("Adding ")
                || t.starts_with("Updating crates.io");
            if is_chatter {
                chatter_count += 1;
                continue;
            }
            flush_chatter(&mut cleaned_lines, &mut chatter_count);
        }

        cleaned_lines.push(line.trim_end().to_string());
    }

    if in_lockfile_diff {
        flush_lock(&mut cleaned_lines, &mut lockfile_name, &mut lock_adds, &mut lock_dels);
    }
    flush_chatter(&mut cleaned_lines, &mut chatter_count);

    // 3. Deduplicate consecutive identical lines (collapse 3+ identical lines into 1 + count)
    let mut deduped: Vec<String> = Vec::with_capacity(cleaned_lines.len());
    let mut i = 0;
    while i < cleaned_lines.len() {
        let mut run = 1usize;
        while i + run < cleaned_lines.len() && cleaned_lines[i + run] == cleaned_lines[i] {
            run += 1;
        }
        if cleaned_lines[i].is_empty() {
            // At most 1 consecutive blank line
            deduped.push(String::new());
        } else if run >= 3 {
            deduped.push(format!("{}  [x{}]", cleaned_lines[i], run));
        } else {
            for _ in 0..run {
                deduped.push(cleaned_lines[i].clone());
            }
        }
        i += run;
    }

    let mut result = deduped.join("\n");
    if text.ends_with('\n') && !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

/// Smart head + diagnostics + tail distillation for large CLI/build outputs
pub fn distill_text(text: &str, max_chars: usize, cmd_name: &str, spill_id: Option<&str>) -> String {
    if max_chars == 0 || text.len() <= max_chars {
        return text.to_string();
    }
    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    let raw_bytes = text.len();

    let spill_hint = match spill_id {
        Some(id) => format!(" | full saved as {} -> slice {} A-B | rg <pat> {}", id, id, id),
        None => String::new(),
    };
    let mut out = format!(
        "[digest {} | {}B/{}L -> <={}B{}]\n",
        cmd_name, raw_bytes, total_lines, max_chars, spill_hint
    );

    let head_budget = (max_chars * 35) / 100;
    let diag_budget = (max_chars * 25) / 100;
    let tail_budget = (max_chars * 30) / 100;

    // Head
    let mut head_end = 0usize;
    let mut used = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let entry = format!("L{}: {}\n", i + 1, line);
        if used + entry.len() > head_budget {
            break;
        }
        out.push_str(&entry);
        used += entry.len();
        head_end = i + 1;
    }

    // Middle diagnostic highlights (errors, failures, warnings, panics)
    let mut tail_start = total_lines;
    let mut tail_used = 0usize;
    for i in (head_end..total_lines).rev() {
        let entry_len = lines[i].len() + 10;
        if tail_used + entry_len > tail_budget {
            break;
        }
        tail_used += entry_len;
        tail_start = i;
    }

    let mut diag_lines = Vec::new();
    let mut diag_used = 0usize;
    for i in head_end..tail_start {
        let lower = lines[i].to_ascii_lowercase();
        if lower.contains("error")
            || lower.contains("failed")
            || lower.contains("panic")
            || lower.contains("warning:")
            || lower.contains("exception")
        {
            let entry = format!("L{}: {}\n", i + 1, lines[i]);
            if diag_used + entry.len() > diag_budget {
                break;
            }
            diag_used += entry.len();
            diag_lines.push(entry);
        }
    }

    if tail_start > head_end {
        out.push_str(&format!(
            "\n... [{} middle lines folded; {} key diagnostic lines extracted] ...\n",
            tail_start - head_end,
            diag_lines.len()
        ));
        for d in diag_lines {
            out.push_str(&d);
        }
        out.push_str("--- tail ---\n");
    }

    for i in tail_start..total_lines {
        out.push_str(&format!("L{}: {}\n", i + 1, lines[i]));
    }

    clamp_chars(&out, max_chars)
}

fn parse_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
        Some((hashes, trimmed[hashes + 1..].trim()))
    } else {
        None
    }
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 || s.len() <= max_chars {
        return s.to_string();
    }
    let mut cut = max_chars;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n...[truncated]", &s[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_html_and_extracts_section() {
        let html = r#"
        <html><head><title>Test Doc</title><script>var x=1;</script></head>
        <body>
          <h1>Intro</h1><p>Welcome text.</p>
          <h2>Installation</h2><p>Run boltsh install.</p>
          <h2>Usage</h2><p>Use run_batch.</p>
        </body></html>"#;
        let (title, md) = html_to_markdown(html);
        assert_eq!(title, "Test Doc");
        assert!(!md.contains("var x=1"));
        let sec = distill_markdown(&md, "https://example.com", &title, html.len(), 8800, None, None, Some("Installation"), None);
        assert!(sec.contains("Run boltsh install."));
        assert!(!sec.contains("Use run_batch."));
    }

    #[test]
    fn blocks_cloud_imds_and_allows_localhost() {
        assert!(is_ssrf_blocked("http://169.254.169.254/latest/meta-data").is_err());
        assert!(is_ssrf_blocked("http://10.0.0.1/secret").is_err());
        assert!(is_ssrf_blocked("http://127.0.0.1:8080/health").is_ok());
        assert!(is_ssrf_blocked("https://example.com").is_ok());
    }

    #[test]
    fn cleans_ansi_build_chatter_and_lockfile_diffs() {
        let noisy = "\x1b[32mCompiling\x1b[0m foo v1.0\nCompiling bar v1.0\nCompiling baz v1.0\nerror[E0001]: broken\nline\nline\nline\nline\n";
        let clean = clean_output_noise(noisy, "cargo");
        assert!(!clean.contains("\x1b["));
        assert!(clean.contains("3 build progress lines folded"));
        assert!(clean.contains("error[E0001]: broken"));
        assert!(clean.contains("line  [x4]"));

        let diff = "diff --git a/Cargo.lock b/Cargo.lock\n+foo\n+bar\n-baz\ndiff --git a/src/main.rs b/src/main.rs\n+fn hi() {}\n";
        let clean_diff = clean_output_noise(diff, "git");
        assert!(clean_diff.contains("lockfile diff folded"));
        assert!(clean_diff.contains("+fn hi() {}"));
    }
}
