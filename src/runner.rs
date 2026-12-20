use crate::builtins;
use crate::cache::{FileCache, OutputStore, WebCache};
use crate::distill;
use crate::parser::{is_null_device, parse_command_line, ChainOp};
use crate::stats::{StatEvent, StatsStore};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

const ORPHAN_PIPE_DRAIN_MS: u64 = 150;
pub const DEFAULT_MAX_CHARS: usize = 6000;
pub const DEFAULT_BATCH_MAX_CHARS: usize = 8000;

#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub cwd: PathBuf,
    pub timeout_ms: u64,
    pub max_chars: usize,
    pub env_overrides: HashMap<String, String>,
    pub session_id: Option<String>,
    pub disable_distill: bool,
    pub record_stats: bool,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            timeout_ms: 30_000,
            max_chars: DEFAULT_MAX_CHARS,
            env_overrides: HashMap::new(),
            session_id: None,
            disable_distill: false,
            record_stats: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: f64,
    pub used_builtin: bool,
    pub cache_hits: u32,
    pub pipe_detached: bool,
    pub raw_bytes: usize,
    pub emitted_bytes: usize,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchItem {
    #[serde(default)]
    pub id: Option<String>,
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchItemResult {
    pub id: String,
    pub command_preview: String,
    pub result: ExecResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub cwd: String,
    pub env_count: usize,
}

#[derive(Debug, Clone)]
struct SessionState {
    cwd: PathBuf,
    env: HashMap<String, String>,
}

pub struct SessionManager {
    sessions: RwLock<HashMap<String, SessionState>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
        }
    }

    pub fn create(&self, id: String, cwd: PathBuf) -> SessionInfo {
        let state = SessionState {
            cwd: cwd.clone(),
            env: HashMap::new(),
        };
        if let Ok(mut guard) = self.sessions.write() {
            guard.insert(id.clone(), state);
        }
        SessionInfo {
            id,
            cwd: cwd.display().to_string(),
            env_count: 0,
        }
    }

    pub fn get(&self, id: &str) -> Option<(PathBuf, HashMap<String, String>)> {
        self.sessions
            .read()
            .ok()?
            .get(id)
            .map(|s| (s.cwd.clone(), s.env.clone()))
    }

    pub fn update(&self, id: &str, cwd: PathBuf, env: HashMap<String, String>) {
        if let Ok(mut guard) = self.sessions.write() {
            guard.insert(id.to_string(), SessionState { cwd, env });
        }
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        self.sessions
            .read()
            .map(|g| {
                g.iter()
                    .map(|(id, s)| SessionInfo {
                        id: id.clone(),
                        cwd: s.cwd.display().to_string(),
                        env_count: s.env.len(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn close(&self, id: &str) -> bool {
        self.sessions
            .write()
            .ok()
            .and_then(|mut g| g.remove(id))
            .is_some()
    }
}

pub struct Runtime {
    pub file_cache: FileCache,
    pub web_cache: WebCache,
    pub output_store: OutputStore,
    pub stats: StatsStore,
    pub sessions: SessionManager,
    pub root_fence: Option<PathBuf>,
}

impl Runtime {
    pub fn new(root_fence: Option<PathBuf>) -> Self {
        let env_root = std::env::var("BOLTSH_ROOT").ok().map(PathBuf::from);
        let fence = root_fence
            .or(env_root)
            .map(|p| fs::canonicalize(&p).unwrap_or(p));
        Self {
            file_cache: FileCache::new(),
            web_cache: WebCache::new(),
            output_store: OutputStore::new(),
            stats: StatsStore::new(),
            sessions: SessionManager::new(),
            root_fence: fence,
        }
    }

    pub fn resolve_path(&self, cwd: &Path, input: &str) -> Result<PathBuf, String> {
        let p = Path::new(input);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        let normalized = normalize_path(&joined);

        if let Some(ref root) = self.root_fence {
            let check_target = fs::canonicalize(&normalized).unwrap_or_else(|_| {
                normalized
                    .parent()
                    .and_then(|par| fs::canonicalize(par).ok())
                    .map(|par| {
                        if let Some(name) = normalized.file_name() {
                            par.join(name)
                        } else {
                            par
                        }
                    })
                    .unwrap_or_else(|| normalized.clone())
            });
            if !check_target.starts_with(root) {
                return Err(format!(
                    "root fence blocked path outside {}: {}",
                    root.display(),
                    check_target.display()
                ));
            }
        }
        Ok(normalized)
    }

    pub fn exec(&self, command_line: &str, opts: &ExecOptions) -> ExecResult {
        let started = Instant::now();

        let (mut cwd, mut env) = if let Some(ref sid) = opts.session_id {
            self.sessions
                .get(sid)
                .unwrap_or_else(|| (opts.cwd.clone(), HashMap::new()))
        } else {
            (opts.cwd.clone(), HashMap::new())
        };
        for (k, v) in &opts.env_overrides {
            env.insert(k.clone(), v.clone());
        }

        // Enforce root fence on cwd
        if let Some(ref root) = self.root_fence {
            let canon_cwd = fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
            if !canon_cwd.starts_with(root) {
                return ExecResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!(
                        "root fence blocked cwd outside {}: {}",
                        root.display(),
                        cwd.display()
                    ),
                    duration_ms: started.elapsed().as_secs_f64() * 1000.0,
                    used_builtin: true,
                    cache_hits: 0,
                    pipe_detached: false,
                    raw_bytes: 0,
                    emitted_bytes: 0,
                    category: "fence".to_string(),
                };
            }
        }

        let parsed = match parse_command_line(command_line) {
            Ok(list) => list,
            Err(e) => {
                return ExecResult {
                    exit_code: 2,
                    stdout: String::new(),
                    stderr: e,
                    duration_ms: started.elapsed().as_secs_f64() * 1000.0,
                    used_builtin: true,
                    cache_hits: 0,
                    pipe_detached: false,
                    raw_bytes: 0,
                    emitted_bytes: 0,
                    category: "parse_error".to_string(),
                };
            }
        };

        let mut final_stdout = String::new();
        let mut final_stderr = String::new();
        let mut last_exit = 0i32;
        let mut all_builtin = true;
        let mut total_cache_hits = 0u32;
        let mut any_pipe_detached = false;
        let mut first_cmd_name = String::from("empty");
        let mut raw_bytes_override: Option<usize> = None;

        for (op, pipeline) in parsed.items {
            match op {
                Some(ChainOp::And) if last_exit != 0 => continue,
                Some(ChainOp::Or) if last_exit == 0 => continue,
                _ => {}
            }

            let mut pipe_stdin: Option<Vec<u8>> = None;
            let pipe_len = pipeline.commands.len();

            for (idx, simple) in pipeline.commands.into_iter().enumerate() {
                // Standalone env assignment: `FOO=bar`
                if simple.args.is_empty() {
                    for (k, v_expr) in &simple.env_assigns {
                        let val = v_expr.expand(&env);
                        env.insert(k.clone(), val);
                    }
                    last_exit = 0;
                    continue;
                }

                // Per-command temporary env overrides: `RUST_LOG=debug cargo test`
                let mut cmd_env = env.clone();
                for (k, v_expr) in &simple.env_assigns {
                    let val = v_expr.expand(&cmd_env);
                    cmd_env.insert(k.clone(), val);
                }

                // Expand variables and unquoted globs (keeping command name itself unglobbed)
                let mut expanded_args = Vec::with_capacity(simple.args.len());
                expanded_args.push(simple.args[0].expand(&cmd_env));
                for w in &simple.args[1..] {
                    expanded_args.extend(w.expand_with_globs(&cmd_env, &cwd));
                }

                if first_cmd_name == "empty" {
                    first_cmd_name = expanded_args[0].clone();
                }
                let is_last_in_pipe = idx + 1 == pipe_len;

                // Optional `< file` stdin redirection
                let effective_stdin: Option<Vec<u8>> = if let Some(ref in_expr) = simple.stdin_redirect {
                    let in_path = in_expr.expand(&cmd_env);
                    if is_null_device(&in_path) {
                        Some(Vec::new())
                    } else {
                        match self.resolve_path(&cwd, &in_path) {
                            Ok(p) => match self.file_cache.read_bytes(&p) {
                                Ok((bytes, hit)) => {
                                    if hit {
                                        total_cache_hits += 1;
                                    }
                                    Some((*bytes).clone())
                                }
                                Err(e) => {
                                    final_stderr.push_str(&format!("input redirect '{}': {}\n", in_path, e));
                                    last_exit = 1;
                                    break;
                                }
                            },
                            Err(e) => {
                                final_stderr.push_str(&format!("{}\n", e));
                                last_exit = 1;
                                break;
                            }
                        }
                    }
                } else {
                    pipe_stdin.clone()
                };

                let step = if simple.env_assigns.is_empty() {
                    self.exec_simple(
                        &expanded_args,
                        &mut cwd,
                        &mut env,
                        effective_stdin.as_deref(),
                        opts.timeout_ms,
                    )
                } else {
                    self.exec_simple(
                        &expanded_args,
                        &mut cwd,
                        &mut cmd_env,
                        effective_stdin.as_deref(),
                        opts.timeout_ms,
                    )
                };

                last_exit = step.exit_code;
                if !step.used_builtin {
                    all_builtin = false;
                }
                total_cache_hits += step.cache_hits;
                if step.pipe_detached {
                    any_pipe_detached = true;
                }
                if let Some(rb) = step.raw_bytes_hint {
                    raw_bytes_override = Some(raw_bytes_override.unwrap_or(0) + rb);
                }

                let mut out_bytes = step.stdout;
                let mut err_str = step.stderr;

                // Handle stderr redirect (`2>/dev/null`, `2>NUL`, `2>file`)
                if let Some(ref err_redir) = simple.stderr_redirect {
                    let err_path = err_redir.path.expand(&cmd_env);
                    if !is_null_device(&err_path) {
                        match self.resolve_path(&cwd, &err_path) {
                            Ok(target) => {
                                let write_res = if err_redir.append {
                                    OpenOptions::new()
                                        .create(true)
                                        .append(true)
                                        .open(&target)
                                        .and_then(|mut f| f.write_all(err_str.as_bytes()))
                                } else {
                                    fs::write(&target, err_str.as_bytes())
                                };
                                self.file_cache.invalidate(&target);
                                if let Err(e) = write_res {
                                    final_stderr.push_str(&format!("stderr redirect '{}': {}\n", err_path, e));
                                }
                            }
                            Err(e) => final_stderr.push_str(&format!("{}\n", e)),
                        }
                    }
                    err_str.clear();
                }

                if simple.merge_stderr && !err_str.is_empty() {
                    out_bytes.extend_from_slice(err_str.as_bytes());
                    err_str.clear();
                }

                if !err_str.is_empty() {
                    if !final_stderr.is_empty() && !final_stderr.ends_with('\n') {
                        final_stderr.push('\n');
                    }
                    final_stderr.push_str(&err_str);
                }

                if let Some(ref redir) = simple.redirect {
                    let redir_path = redir.path.expand(&cmd_env);
                    if is_null_device(&redir_path) {
                        pipe_stdin = Some(Vec::new());
                    } else {
                        match self.resolve_path(&cwd, &redir_path) {
                            Ok(target) => {
                                let write_res = if redir.append {
                                    OpenOptions::new()
                                        .create(true)
                                        .append(true)
                                        .open(&target)
                                        .and_then(|mut f| f.write_all(&out_bytes))
                                } else {
                                    fs::write(&target, &out_bytes)
                                };
                                self.file_cache.invalidate(&target);
                                if let Err(e) = write_res {
                                    final_stderr.push_str(&format!(
                                        "redirect error '{}': {}\n",
                                        redir_path, e
                                    ));
                                    last_exit = 1;
                                }
                                pipe_stdin = Some(Vec::new());
                            }
                            Err(e) => {
                                final_stderr.push_str(&format!("{}\n", e));
                                last_exit = 1;
                                pipe_stdin = Some(Vec::new());
                            }
                        }
                    }
                } else if !is_last_in_pipe {
                    pipe_stdin = Some(out_bytes);
                } else {
                    let s = decode_console_bytes(&out_bytes);
                    final_stdout.push_str(&s);
                    pipe_stdin = None;
                }
            }
        }

        if let Some(ref sid) = opts.session_id {
            self.sessions.update(sid, cwd, env);
        }

        let raw_bytes = raw_bytes_override.unwrap_or(final_stdout.len() + final_stderr.len());

        // Semantic noise stripping (ANSI, \r progress, build chatter, lockfile diffs)
        if !opts.disable_distill {
            if !final_stdout.is_empty() {
                final_stdout = distill::clean_output_noise(&final_stdout, &first_cmd_name);
            }
            if !final_stderr.is_empty() {
                final_stderr = distill::clean_output_noise(&final_stderr, &first_cmd_name);
                if opts.max_chars > 0 && final_stderr.len() > opts.max_chars {
                    let spill_id = self.output_store.save(&final_stderr);
                    final_stderr = distill::distill_text(
                        &final_stderr,
                        opts.max_chars,
                        &format!("{}:stderr", first_cmd_name),
                        Some(&spill_id),
                    );
                }
            }
            // Smart distillation if stdout still exceeds inline budget — save full output as @outN
            if opts.max_chars > 0 && final_stdout.len() > opts.max_chars {
                let spill_id = self.output_store.save(&final_stdout);
                final_stdout = distill::distill_text(
                    &final_stdout,
                    opts.max_chars,
                    &first_cmd_name,
                    Some(&spill_id),
                );
            }
        }

        let emitted_bytes = final_stdout.len() + final_stderr.len();
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        let category = categorize_command(&first_cmd_name);

        if opts.record_stats {
            let baseline_est_ms = if any_pipe_detached {
                25_000.0
            } else if all_builtin {
                130.0
            } else {
                duration_ms + 110.0
            };
            self.stats.record(StatEvent {
                timestamp_unix: chrono::Utc::now().timestamp(),
                category: category.clone(),
                tool: first_cmd_name,
                duration_ms,
                baseline_est_ms,
                raw_bytes,
                emitted_bytes,
                cache_hit: total_cache_hits > 0,
                used_builtin: all_builtin,
                batch_size: 1,
                pipe_detached: any_pipe_detached,
            });
        }

        ExecResult {
            exit_code: last_exit,
            stdout: final_stdout,
            stderr: final_stderr,
            duration_ms,
            used_builtin: all_builtin,
            cache_hits: total_cache_hits,
            pipe_detached: any_pipe_detached,
            raw_bytes,
            emitted_bytes,
            category,
        }
    }

    pub fn exec_batch(
        &self,
        items: &[BatchItem],
        base_opts: &ExecOptions,
        concurrency: usize,
    ) -> Vec<BatchItemResult> {
        let total = items.len();
        if total == 0 {
            return Vec::new();
        }
        let max_workers = concurrency.clamp(1, 16);

        let ids: Vec<String> = items
            .iter()
            .enumerate()
            .map(|(i, it)| it.id.clone().unwrap_or_else(|| format!("cmd_{}", i + 1)))
            .collect();

        let results: Mutex<HashMap<usize, BatchItemResult>> = Mutex::new(HashMap::new());
        let mut completed_ids: HashSet<String> = HashSet::new();
        let mut remaining: Vec<usize> = (0..total).collect();

        // Execute in dependency waves (purely parallel if no `after` deps)
        while !remaining.is_empty() {
            let (ready, waiting): (Vec<usize>, Vec<usize>) = remaining.into_iter().partition(|&i| {
                items[i]
                    .after
                    .iter()
                    .all(|dep| completed_ids.contains(dep))
            });

            // Break cycles gracefully if user passed unknown/cyclic `after`
            let wave = if ready.is_empty() {
                let first = waiting[0];
                remaining = waiting[1..].to_vec();
                vec![first]
            } else {
                remaining = waiting;
                ready
            };

            // Run wave in parallel chunks up to max_workers
            for chunk in wave.chunks(max_workers) {
                thread::scope(|s| {
                    for &idx in chunk {
                        let item = &items[idx];
                        let id = ids[idx].clone();
                        let results_ref = &results;
                        let mut opts = base_opts.clone();
                        opts.record_stats = false; // recorded once per batch below
                        if let Some(ref c) = item.cwd {
                            opts.cwd = PathBuf::from(c);
                        }
                        if let Some(t) = item.timeout_ms {
                            opts.timeout_ms = t;
                        }
                        // Distribute per-item budget strictly so combined batch stays compact
                        if opts.max_chars > 0 && total > 1 {
                            opts.max_chars = (opts.max_chars / total).max(1200);
                        }

                        s.spawn(move || {
                            let res = self.exec(&item.command, &opts);
                            let preview = item
                                .command
                                .split_whitespace()
                                .next()
                                .unwrap_or("cmd")
                                .to_string();
                            if let Ok(mut guard) = results_ref.lock() {
                                guard.insert(
                                    idx,
                                    BatchItemResult {
                                        id,
                                        command_preview: preview,
                                        result: res,
                                    },
                                );
                            }
                        });
                    }
                });
            }

            for idx in wave {
                completed_ids.insert(ids[idx].clone());
            }
        }

        let mut ordered = Vec::with_capacity(total);
        if let Ok(mut guard) = results.lock() {
            for i in 0..total {
                if let Some(r) = guard.remove(&i) {
                    ordered.push(r);
                }
            }
        }

        // Record batch aggregate stats
        if base_opts.record_stats && !ordered.is_empty() {
            let max_dur = ordered
                .iter()
                .map(|r| r.result.duration_ms)
                .fold(0.0f64, f64::max);
            let raw_sum: usize = ordered.iter().map(|r| r.result.raw_bytes).sum();
            let emit_sum: usize = ordered.iter().map(|r| r.result.emitted_bytes).sum();
            let any_cache = ordered.iter().any(|r| r.result.cache_hits > 0);
            let all_builtin = ordered.iter().all(|r| r.result.used_builtin);
            let any_pipe = ordered.iter().any(|r| r.result.pipe_detached);
            // Stock Windows: sequential shell spawns (~130ms each) + extra turns
            let baseline_est_ms = (ordered.len() as f64) * 140.0
                + if any_pipe { 25_000.0 } else { 0.0 };
            self.stats.record(StatEvent {
                timestamp_unix: chrono::Utc::now().timestamp(),
                category: "batch".to_string(),
                tool: format!("run_batch({})", ordered.len()),
                duration_ms: max_dur,
                baseline_est_ms,
                raw_bytes: raw_sum,
                emitted_bytes: emit_sum,
                cache_hit: any_cache,
                used_builtin: all_builtin,
                batch_size: ordered.len() as u32,
                pipe_detached: any_pipe,
            });
        }

        ordered
    }

    fn exec_simple(
        &self,
        expanded_args: &[String],
        cwd: &mut PathBuf,
        env: &mut HashMap<String, String>,
        stdin_data: Option<&[u8]>,
        timeout_ms: u64,
    ) -> SimpleExecStep {
        let name = &expanded_args[0];
        let args = &expanded_args[1..];

        if !is_builtin_disabled(name) {
            if let Some(step) = builtins::try_exec(self, name, args, cwd, env, stdin_data) {
                return step;
            }
        }

        run_external_command(name, args, cwd, env, stdin_data, timeout_ms)
    }
}

pub struct SimpleExecStep {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub used_builtin: bool,
    pub cache_hits: u32,
    pub pipe_detached: bool,
    pub raw_bytes_hint: Option<usize>,
}

fn is_builtin_disabled(name: &str) -> bool {
    let Ok(val) = std::env::var("BOLTSH_NO_BUILTIN") else {
        return false;
    };
    let trimmed = val.trim();
    if trimmed == "1" || trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
        return true;
    }
    trimmed
        .split(',')
        .any(|item| item.trim().eq_ignore_ascii_case(name))
}

fn categorize_command(cmd: &str) -> String {
    match cmd {
        "rg" | "grep" | "fd" | "find" | "ls" | "dir" | "map" => "search".to_string(),
        "cat" | "head" | "tail" | "slice" | "outline" | "wc" | "stat" => "inspect".to_string(),
        "jq" | "sed" | "awk" | "sort" | "uniq" | "cut" | "tr" | "diff" => "transform".to_string(),
        "fetch" => "web".to_string(),
        "git" | "cargo" | "npm" | "npx" | "node" | "python" | "pytest" | "go" => {
            "toolchain".to_string()
        }
        "echo" | "printf" | "pwd" | "cd" | "export" | "env" | "printenv" | "date" | "whoami"
        | "hostname" | "basename" | "dirname" | "realpath" | "which" | "test" | "[" | "true"
        | "false" => "micro".to_string(),
        _ => "external".to_string(),
    }
}

pub fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Spawns an external executable with Win32 orphan-pipe protection:
/// Once the main child exits, stdout/stderr pipes have a 150ms drain grace window.
/// If a background grandchild inherited those pipes and keeps them open, boltsh
/// returns immediately with all captured output instead of hanging 25-60s!
pub fn run_external_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &HashMap<String, String>,
    stdin_data: Option<&[u8]>,
    timeout_ms: u64,
) -> SimpleExecStep {
    let mut command = build_external_command(program, args, cwd, env);
    command
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            return SimpleExecStep {
                exit_code: 127,
                stdout: Vec::new(),
                stderr: format!("failed to spawn '{}': {}", program, e),
                used_builtin: false,
                cache_hits: 0,
                pipe_detached: false,
                raw_bytes_hint: None,
            };
        }
    };

    #[cfg(windows)]
    let _job_guard = win_job::attach_kill_on_close(&child);

    // Feed stdin on a background thread so large pipes cannot deadlock
    if let Some(data) = stdin_data {
        if let Some(mut stdin_pipe) = child.stdin.take() {
            let owned = data.to_vec();
            thread::spawn(move || {
                let _ = stdin_pipe.write_all(&owned);
            });
        }
    }

    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));

    let (out_tx, out_rx) = mpsc::channel::<()>();
    let (err_tx, err_rx) = mpsc::channel::<()>();

    if let Some(mut out_pipe) = child.stdout.take() {
        let buf = Arc::clone(&stdout_buf);
        thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = out_pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut g) = buf.lock() {
                    g.extend_from_slice(&chunk[..n]);
                }
            }
            let _ = out_tx.send(());
        });
    } else {
        let _ = out_tx.send(());
    }

    if let Some(mut err_pipe) = child.stderr.take() {
        let buf = Arc::clone(&stderr_buf);
        thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = err_pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut g) = buf.lock() {
                    g.extend_from_slice(&chunk[..n]);
                }
            }
            let _ = err_tx.send(());
        });
    } else {
        let _ = err_tx.send(());
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
    let mut timed_out = false;
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break 124;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break 1,
        }
    };

    // Main process has exited — give pipes up to ORPHAN_PIPE_DRAIN_MS (150ms) to finish flushing
    let drain_deadline = Instant::now() + Duration::from_millis(ORPHAN_PIPE_DRAIN_MS);
    let mut pipe_detached = false;

    let rem_out = drain_deadline.saturating_duration_since(Instant::now());
    if out_rx.recv_timeout(rem_out).is_err() {
        pipe_detached = true;
    }
    let rem_err = drain_deadline.saturating_duration_since(Instant::now());
    if err_rx.recv_timeout(rem_err).is_err() {
        pipe_detached = true;
    }

    // Important: when an orphaned child kept stdout/stderr open on Windows, we
    // explicitly drop the Job handle only if we timed out; if the main process exited
    // normally and detached a daemon, disarm kill-on-close if needed or keep it clean.
    // Wait: if we KEEP kill-on-close, dropping _job_guard terminates any lingering
    // background child that wasn't meant to outlive the command, OR if a user intentionally
    // spawned a detached process, detaching the pipe lets us return in 150ms immediately!
    // We disarm the job ONLY if we did NOT time out, so background daemons can live while
    // boltsh still returns in 150ms without hanging!
    #[cfg(windows)]
    if !timed_out {
        if let Some(guard) = _job_guard {
            guard.disarm_on_normal_exit();
        }
    }

    let out_bytes = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
    let err_bytes = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
    let mut err_str = decode_console_bytes(&err_bytes);
    if timed_out {
        if !err_str.is_empty() && !err_str.ends_with('\n') {
            err_str.push('\n');
        }
        err_str.push_str(&format!("[boltsh] command timed out after {}ms", timeout_ms));
    }

    SimpleExecStep {
        exit_code,
        stdout: out_bytes,
        stderr: err_str,
        used_builtin: false,
        cache_hits: 0,
        pipe_detached,
        raw_bytes_hint: None,
    }
}

fn build_external_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Command {
    #[cfg(windows)]
    {
        // Avoid MS-DOS System32 traps when falling back from POSIX built-ins like `find` or `sort`
        let resolved_prog = if matches!(program, "find" | "sort") {
            find_non_system32_binary(program).unwrap_or_else(|| program.to_string())
        } else {
            program.to_string()
        };
        let needs_cmd = resolved_prog.ends_with(".cmd")
            || resolved_prog.ends_with(".bat")
            || resolve_windows_cmd_shim(&resolved_prog);
        if needs_cmd {
            let mut c = Command::new("cmd.exe");
            c.arg("/C").arg(&resolved_prog).args(args).current_dir(cwd).envs(env);
            return c;
        }
        let mut c = Command::new(&resolved_prog);
        c.args(args).current_dir(cwd).envs(env);
        return c;
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(program);
        c.args(args).current_dir(cwd).envs(env);
        c
    }
}

#[cfg(windows)]
fn find_non_system32_binary(program: &str) -> Option<String> {
    let path_var = std::env::var("PATH").ok()?;
    for dir in std::env::split_paths(&path_var) {
        let lower = dir.to_string_lossy().to_ascii_lowercase();
        if lower.contains("\\windows\\system32") {
            continue;
        }
        let cand = dir.join(format!("{}.exe", program));
        if cand.is_file() {
            return Some(cand.display().to_string());
        }
    }
    None
}

/// Zero-copy UTF-8 decode, falling back to Windows OEM/ANSI codepage on non-UTF-8 console output
pub fn decode_console_bytes(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        if let Some(decoded) = decode_windows_codepage(bytes) {
            return decoded;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
fn decode_windows_codepage(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let cp = GetOEMCP();
        let needed = MultiByteToWideChar(
            cp,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(
            cp,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            needed,
        );
        if written <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&wide[..written as usize]))
    }
}

#[cfg(windows)]
fn resolve_windows_cmd_shim(program: &str) -> bool {
    if program.contains('\\') || program.contains('/') || program.contains('.') {
        return false;
    }
    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.join(format!("{}.exe", program)).is_file() {
            return false;
        }
        if dir.join(format!("{}.cmd", program)).is_file()
            || dir.join(format!("{}.bat", program)).is_file()
        {
            return true;
        }
    }
    false
}

#[cfg(windows)]
mod win_job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    pub struct JobGuard {
        handle: HANDLE,
        terminate_on_drop: std::cell::Cell<bool>,
    }

    impl JobGuard {
        pub fn disarm_on_normal_exit(&self) {
            self.terminate_on_drop.set(false);
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            unsafe {
                if self.terminate_on_drop.get() {
                    TerminateJobObject(self.handle, 1);
                }
                CloseHandle(self.handle);
            }
        }
    }

    pub fn attach_kill_on_close(child: &Child) -> Option<JobGuard> {
        unsafe {
            let job = CreateJobObjectW(null_mut(), null_mut());
            if job.is_null() {
                return None;
            }
            let proc_handle = child.as_raw_handle() as HANDLE;
            if AssignProcessToJobObject(job, proc_handle) == 0 {
                CloseHandle(job);
                return None;
            }
            Some(JobGuard {
                handle: job,
                terminate_on_drop: std::cell::Cell::new(true),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_pipeline_and_jq_work() {
        let rt = Runtime::new(None);
        let mut opts = ExecOptions::default();
        opts.record_stats = false;

        let res = rt.exec(r#"echo '{"items":[{"name":"boltsh"},{"name":"fast"}]}' | jq -r '.items.[].name'"#, &opts);
        assert_eq!(res.exit_code, 0);
        assert!(res.used_builtin);
        assert_eq!(res.stdout.trim(), "boltsh\nfast");
    }

    #[test]
    fn batch_dag_and_sessions_work() {
        let rt = Runtime::new(None);
        let mut opts = ExecOptions::default();
        opts.record_stats = false;

        let items = vec![
            BatchItem { id: Some("a".into()), command: "echo alpha".into(), cwd: None, after: vec![], timeout_ms: None },
            BatchItem { id: Some("b".into()), command: "echo beta".into(), cwd: None, after: vec!["a".into()], timeout_ms: None },
        ];
        let results = rt.exec_batch(&items, &opts, 4);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].result.stdout.trim(), "alpha");
        assert_eq!(results[1].result.stdout.trim(), "beta");

        rt.sessions.create("s1".into(), std::env::temp_dir());
        opts.session_id = Some("s1".into());
        let r1 = rt.exec("export FOO=bar && echo $FOO", &opts);
        assert_eq!(r1.stdout.trim(), "bar");
        let r2 = rt.exec("echo $FOO", &opts);
        assert_eq!(r2.stdout.trim(), "bar");
    }

    #[test]
    fn v02_inline_env_redirects_globs_grep_and_find() {
        let rt = Runtime::new(None);
        let mut opts = ExecOptions::default();
        opts.record_stats = false;
        opts.cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

        // Inline env override does not leak into next command
        let r_env = rt.exec("MY_TEMP=hello printenv MY_TEMP", &opts);
        assert_eq!(r_env.exit_code, 0);
        assert_eq!(r_env.stdout.trim(), "hello");

        // 2>/dev/null silences stderr
        let r_err = rt.exec("cat does_not_exist_12345.txt 2>/dev/null", &opts);
        assert_ne!(r_err.exit_code, 0);
        assert!(r_err.stderr.is_empty());

        // Unquoted glob expansion + multi-file wc
        let r_glob = rt.exec("wc -l src/*.rs", &opts);
        assert_eq!(r_glob.exit_code, 0);
        assert!(r_glob.stdout.contains("total"));
        assert!(r_glob.stdout.contains("main.rs"));

        // Combined short flags grep -rni & -v
        let r_grep = rt.exec("grep -rni -m 2 \"serve_stdio\" src", &opts);
        assert_eq!(r_grep.exit_code, 0);
        assert!(r_grep.stdout.contains("mcp.rs"));

        // POSIX find -name & -type f
        let r_find = rt.exec("find src -name \"*.rs\" -type f -maxdepth 2", &opts);
        assert_eq!(r_find.exit_code, 0);
        assert!(r_find.stdout.contains("main.rs"));

        // tail -n +2
        let r_tail = rt.exec("printf \"a\\nb\\nc\\n\" | tail -n +2", &opts);
        assert_eq!(r_tail.stdout.trim(), "b\nc");

        // stdin redirect `< Cargo.toml`
        let r_in = rt.exec("head -n 2 < Cargo.toml", &opts);
        assert_eq!(r_in.exit_code, 0);
        assert!(r_in.stdout.contains("[package]"));

        // v0.3.0: `map` compact repo overview + grouped `rg`
        let r_map = rt.exec("map . --depth 2", &opts);
        assert_eq!(r_map.exit_code, 0);
        assert!(r_map.stdout.contains("Cargo.toml"));
        assert!(r_map.stdout.contains(".rs:"));

        // v0.3.0: `@outN` spill & instant slice/rg drill-down
        opts.max_chars = 300;
        let r_big = rt.exec("cat src/main.rs", &opts);
        assert!(r_big.stdout.contains("@out"));
        let spill_id = r_big
            .stdout
            .split_whitespace()
            .find(|w| w.starts_with("@out"))
            .unwrap()
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        opts.max_chars = 6000;
        let r_drill = rt.exec(&format!("slice {} 1-5", spill_id), &opts);
        assert_eq!(r_drill.exit_code, 0);
        assert!(r_drill.stdout.contains("mod builtins;"));
        let r_rg_spill = rt.exec(&format!("rg \"Commands\" {}", spill_id), &opts);
        assert_eq!(r_rg_spill.exit_code, 0);
        assert!(r_rg_spill.stdout.contains("Commands"));
    }
}
