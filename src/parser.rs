use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WordPart {
    Literal(String),
    Var(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordExpr {
    pub parts: Vec<WordPart>,
    /// True if any part was quoted (prevents wildcard glob expansion)
    pub was_quoted: bool,
}

impl WordExpr {
    pub fn expand(&self, env: &HashMap<String, String>) -> String {
        let mut out = String::new();
        for p in &self.parts {
            match p {
                WordPart::Literal(s) => out.push_str(s),
                WordPart::Var(name) => {
                    if let Some(val) = env.get(name) {
                        out.push_str(val);
                    } else if let Ok(val) = std::env::var(name) {
                        out.push_str(&val);
                    }
                }
            }
        }
        out
    }

    /// Expands variables and, if unquoted and containing `*` or `?`, expands matching filesystem globs relative to `cwd`.
    pub fn expand_with_globs(&self, env: &HashMap<String, String>, cwd: &Path) -> Vec<String> {
        let val = self.expand(env);
        if self.was_quoted || (!val.contains('*') && !val.contains('?')) {
            return vec![val];
        }
        // Don't glob-expand flags like --glob=*.rs or URLs
        if val.starts_with('-') || val.contains("://") {
            return vec![val];
        }
        let matches = expand_simple_glob(&val, cwd);
        if matches.is_empty() {
            vec![val]
        } else {
            matches
        }
    }
}

fn expand_simple_glob(pattern: &str, cwd: &Path) -> Vec<String> {
    let normalized = pattern.replace('\\', "/");
    let (dir_part, file_pat) = match normalized.rsplit_once('/') {
        Some((d, f)) => (d, f),
        None => ("", normalized.as_str()),
    };
    if dir_part.contains('*') || dir_part.contains('?') {
        return Vec::new();
    }
    let search_dir = if dir_part.is_empty() {
        cwd.to_path_buf()
    } else if Path::new(dir_part).is_absolute() {
        Path::new(dir_part).to_path_buf()
    } else {
        cwd.join(dir_part)
    };
    let Ok(rd) = fs::read_dir(&search_dir) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if wildcard_match(file_pat, &name) {
            if dir_part.is_empty() {
                results.push(name);
            } else {
                let sep = if pattern.contains('\\') { '\\' } else { '/' };
                results.push(format!("{}{}{}", dir_part.replace('/', &sep.to_string()), sep, name));
            }
        }
    }
    results.sort();
    results
}

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None::<usize>, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub path: WordExpr,
    pub append: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub env_assigns: Vec<(String, WordExpr)>,
    pub args: Vec<WordExpr>,
    pub stdin_redirect: Option<WordExpr>,
    pub redirect: Option<Redirect>,
    pub stderr_redirect: Option<Redirect>,
    pub merge_stderr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    pub commands: Vec<SimpleCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainOp {
    Always,
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandList {
    pub items: Vec<(Option<ChainOp>, Pipeline)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(WordExpr),
    Pipe,
    And,
    Or,
    Semi,
    RedirectIn,
    RedirectOut,
    RedirectAppend,
    RedirectErr,
    RedirectErrAppend,
    MergeStderr,
}

fn push_lit(parts: &mut Vec<WordPart>, ch: char) {
    if let Some(WordPart::Literal(s)) = parts.last_mut() {
        s.push(ch);
    } else {
        parts.push(WordPart::Literal(ch.to_string()));
    }
}

fn push_lit_str(parts: &mut Vec<WordPart>, text: &str) {
    if let Some(WordPart::Literal(s)) = parts.last_mut() {
        s.push_str(text);
    } else {
        parts.push(WordPart::Literal(text.to_string()));
    }
}

fn read_var_part(chars: &[char], i: &mut usize, parts: &mut Vec<WordPart>) {
    let len = chars.len();
    if *i >= len {
        push_lit(parts, '$');
        return;
    }
    if chars[*i] == '{' {
        *i += 1;
        let mut name = String::new();
        while *i < len && chars[*i] != '}' {
            name.push(chars[*i]);
            *i += 1;
        }
        if *i < len && chars[*i] == '}' {
            *i += 1;
        }
        if name.is_empty() {
            push_lit_str(parts, "${}");
        } else {
            parts.push(WordPart::Var(name));
        }
        return;
    }
    let start = *i;
    while *i < len && (chars[*i].is_ascii_alphanumeric() || chars[*i] == '_') {
        *i += 1;
    }
    if *i == start {
        push_lit(parts, '$');
    } else {
        let name: String = chars[start..*i].iter().collect();
        parts.push(WordPart::Var(name));
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if chars[i] == '#' {
            break;
        }
        if chars[i] == '|' {
            if i + 1 < len && chars[i + 1] == '|' {
                tokens.push(Token::Or);
                i += 2;
            } else {
                tokens.push(Token::Pipe);
                i += 1;
            }
            continue;
        }
        if chars[i] == '&' && i + 1 < len && chars[i + 1] == '&' {
            tokens.push(Token::And);
            i += 2;
            continue;
        }
        if chars[i] == ';' {
            tokens.push(Token::Semi);
            i += 1;
            continue;
        }
        if chars[i] == '<' {
            tokens.push(Token::RedirectIn);
            i += 1;
            continue;
        }
        if chars[i] == '>' {
            if i + 1 < len && chars[i + 1] == '>' {
                tokens.push(Token::RedirectAppend);
                i += 2;
            } else {
                tokens.push(Token::RedirectOut);
                i += 1;
            }
            continue;
        }
        // Handle 2>&1, 2>>, 2>, 1>, 1>>
        if chars[i] == '2' && i + 1 < len && chars[i + 1] == '>' {
            if i + 3 < len
                && chars[i + 2] == '&'
                && chars[i + 3] == '1'
                && (i + 4 == len
                    || chars[i + 4].is_whitespace()
                    || "|;&><".contains(chars[i + 4]))
            {
                tokens.push(Token::MergeStderr);
                i += 4;
                continue;
            }
            if i + 2 < len && chars[i + 2] == '>' {
                tokens.push(Token::RedirectErrAppend);
                i += 3;
                continue;
            }
            tokens.push(Token::RedirectErr);
            i += 2;
            continue;
        }
        if chars[i] == '1' && i + 1 < len && chars[i + 1] == '>' {
            if i + 2 < len && chars[i + 2] == '>' {
                tokens.push(Token::RedirectAppend);
                i += 3;
            } else {
                tokens.push(Token::RedirectOut);
                i += 2;
            }
            continue;
        }

        let mut parts = Vec::new();
        let mut was_quoted = false;
        while i < len {
            let c = chars[i];
            if c.is_whitespace() || c == '|' || c == ';' || c == '>' || c == '<' {
                break;
            }
            if c == '&' && i + 1 < len && chars[i + 1] == '&' {
                break;
            }
            if c == '\'' {
                was_quoted = true;
                i += 1;
                let mut closed = false;
                while i < len {
                    if chars[i] == '\'' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    push_lit(&mut parts, chars[i]);
                    i += 1;
                }
                if !closed {
                    return Err("shell parse error: unterminated single quote".to_string());
                }
            } else if c == '"' {
                was_quoted = true;
                i += 1;
                let mut closed = false;
                while i < len {
                    if chars[i] == '"' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if chars[i] == '\\' && i + 1 < len && matches!(chars[i + 1], '"' | '\\' | '$') {
                        push_lit(&mut parts, chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    if chars[i] == '$' {
                        i += 1;
                        read_var_part(&chars, &mut i, &mut parts);
                        continue;
                    }
                    push_lit(&mut parts, chars[i]);
                    i += 1;
                }
                if !closed {
                    return Err("shell parse error: unterminated double quote".to_string());
                }
            } else if c == '$' {
                i += 1;
                read_var_part(&chars, &mut i, &mut parts);
            } else {
                push_lit(&mut parts, c);
                i += 1;
            }
        }
        tokens.push(Token::Word(WordExpr { parts, was_quoted }));
    }

    Ok(tokens)
}

fn try_split_env_assign(w: &WordExpr) -> Option<(String, WordExpr)> {
    // Only split leading unquoted KEY=VALUE where KEY is a valid env identifier
    let Some(WordPart::Literal(first)) = w.parts.first() else {
        return None;
    };
    let (key, rest_lit) = first.split_once('=')?;
    if key.is_empty()
        || !key
            .chars()
            .next()
            .map(|c| c.is_ascii_alphabetic() || c == '_')
            .unwrap_or(false)
        || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let mut val_parts = Vec::new();
    if !rest_lit.is_empty() {
        val_parts.push(WordPart::Literal(rest_lit.to_string()));
    }
    val_parts.extend(w.parts[1..].iter().cloned());
    Some((
        key.to_string(),
        WordExpr {
            parts: val_parts,
            was_quoted: w.was_quoted,
        },
    ))
}

fn empty_simple_cmd() -> SimpleCommand {
    SimpleCommand {
        env_assigns: Vec::new(),
        args: Vec::new(),
        stdin_redirect: None,
        redirect: None,
        stderr_redirect: None,
        merge_stderr: false,
    }
}

pub fn parse_command_line(input: &str) -> Result<CommandList, String> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Ok(CommandList { items: Vec::new() });
    }

    let mut items: Vec<(Option<ChainOp>, Pipeline)> = Vec::new();
    let mut pending_op: Option<ChainOp> = None;
    let mut current_pipeline: Vec<SimpleCommand> = Vec::new();
    let mut current_cmd = empty_simple_cmd();

    let mut idx = 0;
    while idx < tokens.len() {
        match &tokens[idx] {
            Token::Word(w) => {
                if current_cmd.args.is_empty() {
                    if let Some((k, v)) = try_split_env_assign(w) {
                        current_cmd.env_assigns.push((k, v));
                        idx += 1;
                        continue;
                    }
                }
                current_cmd.args.push(w.clone());
                idx += 1;
            }
            Token::MergeStderr => {
                current_cmd.merge_stderr = true;
                idx += 1;
            }
            Token::RedirectIn => {
                idx += 1;
                match tokens.get(idx) {
                    Some(Token::Word(path)) => {
                        current_cmd.stdin_redirect = Some(path.clone());
                        idx += 1;
                    }
                    _ => return Err("shell parse error: missing '<' input target".to_string()),
                }
            }
            Token::RedirectOut | Token::RedirectAppend => {
                let append = matches!(tokens[idx], Token::RedirectAppend);
                idx += 1;
                match tokens.get(idx) {
                    Some(Token::Word(path)) => {
                        current_cmd.redirect = Some(Redirect {
                            path: path.clone(),
                            append,
                        });
                        idx += 1;
                    }
                    _ => return Err("shell parse error: missing redirect target".to_string()),
                }
            }
            Token::RedirectErr | Token::RedirectErrAppend => {
                let append = matches!(tokens[idx], Token::RedirectErrAppend);
                idx += 1;
                match tokens.get(idx) {
                    Some(Token::Word(path)) => {
                        current_cmd.stderr_redirect = Some(Redirect {
                            path: path.clone(),
                            append,
                        });
                        idx += 1;
                    }
                    _ => return Err("shell parse error: missing stderr redirect target".to_string()),
                }
            }
            Token::Pipe => {
                if current_cmd.args.is_empty() && current_cmd.env_assigns.is_empty() {
                    return Err("shell parse error: unexpected '|'".to_string());
                }
                current_pipeline.push(current_cmd);
                current_cmd = empty_simple_cmd();
                idx += 1;
            }
            Token::And | Token::Or | Token::Semi => {
                let op = match tokens[idx] {
                    Token::And => ChainOp::And,
                    Token::Or => ChainOp::Or,
                    Token::Semi => ChainOp::Always,
                    _ => unreachable!(),
                };
                if !current_cmd.args.is_empty() || !current_cmd.env_assigns.is_empty() {
                    current_pipeline.push(current_cmd);
                    current_cmd = empty_simple_cmd();
                }
                if !current_pipeline.is_empty() {
                    items.push((pending_op, Pipeline { commands: current_pipeline }));
                    current_pipeline = Vec::new();
                }
                pending_op = Some(op);
                idx += 1;
            }
        }
    }

    if !current_cmd.args.is_empty() || !current_cmd.env_assigns.is_empty() {
        current_pipeline.push(current_cmd);
    }
    if !current_pipeline.is_empty() {
        items.push((pending_op, Pipeline { commands: current_pipeline }));
    }

    Ok(CommandList { items })
}

pub fn is_null_device(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower == "/dev/null" || lower == "nul" || lower == "null" || lower == "\\\\.\\nul"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_paths_pipes_and_stderr_null() {
        let env = HashMap::new();
        let list = parse_command_line(
            r#"RUST_LOG=debug cat C:\Users\test\file.txt 2>/dev/null | rg "hello world" > out.txt"#,
        )
        .unwrap();
        assert_eq!(list.items.len(), 1);
        let pipe = &list.items[0].1;
        assert_eq!(pipe.commands.len(), 2);
        assert_eq!(pipe.commands[0].env_assigns.len(), 1);
        assert_eq!(pipe.commands[0].env_assigns[0].0, "RUST_LOG");
        assert_eq!(pipe.commands[0].env_assigns[0].1.expand(&env), "debug");
        assert!(is_null_device(
            &pipe.commands[0].stderr_redirect.as_ref().unwrap().path.expand(&env)
        ));
        let a0: Vec<String> = pipe.commands[0].args.iter().map(|w| w.expand(&env)).collect();
        let a1: Vec<String> = pipe.commands[1].args.iter().map(|w| w.expand(&env)).collect();
        assert_eq!(a0, vec!["cat", r"C:\Users\test\file.txt"]);
        assert_eq!(a1, vec!["rg", "hello world"]);
    }

    #[test]
    fn parses_chains_vars_and_stdin_redirect() {
        let mut env = HashMap::new();
        env.insert("GREET".to_string(), "hi".to_string());
        let list = parse_command_line(r#"echo "$GREET" && wc -l < notes.txt || echo '$GREET'"#).unwrap();
        assert_eq!(list.items.len(), 3);
        let a0: Vec<String> = list.items[0].1.commands[0].args.iter().map(|w| w.expand(&env)).collect();
        let a2: Vec<String> = list.items[2].1.commands[0].args.iter().map(|w| w.expand(&env)).collect();
        assert_eq!(a0, vec!["echo", "hi"]);
        assert_eq!(a2, vec!["echo", "$GREET"]);
        assert_eq!(
            list.items[1].1.commands[0].stdin_redirect.as_ref().unwrap().expand(&env),
            "notes.txt"
        );
    }

    #[test]
    fn matches_wildcards() {
        assert!(wildcard_match("*.rs", "main.rs"));
        assert!(wildcard_match("test_?.txt", "test_1.txt"));
        assert!(!wildcard_match("*.rs", "Cargo.toml"));
    }
}
