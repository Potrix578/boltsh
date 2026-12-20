mod builtins;
mod cache;
mod distill;
mod installer;
mod mcp;
mod parser;
mod runner;
mod stats;
mod ui;

use clap::{Parser, Subcommand};
use runner::{BatchItem, ExecOptions, Runtime, DEFAULT_MAX_CHARS};
use std::io::IsTerminal;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "boltsh",
    version,
    about = "Fast native Windows command runner, cached built-ins, smart distiller, MCP server & local dashboard"
)]
struct Cli {
    /// Optional workspace fence restricting built-in FS operations to this root directory
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the 3-tool MCP server (run, run_batch, session) over stdio
    Mcp,
    /// Execute a command or pipeline directly
    Run {
        /// Command line string to execute
        command: String,
        /// Optional working directory
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Timeout in milliseconds
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
        /// Max output chars before smart distillation (0 = unlimited)
        #[arg(long, default_value_t = DEFAULT_MAX_CHARS)]
        max_chars: usize,
        /// Disable smart distillation and emit raw stdout
        #[arg(long)]
        raw: bool,
        /// Suppress interactive timing footnote on stderr
        #[arg(short, long)]
        quiet: bool,
    },
    /// Execute multiple commands concurrently in parallel
    Batch {
        /// Commands to execute in parallel
        commands: Vec<String>,
        /// Optional working directory
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Max parallel workers
        #[arg(long, default_value_t = 8)]
        concurrency: usize,
    },
    /// Run self-check and live Windows speedup benchmark
    Doctor,
    /// Display local time, token, and cost savings summary
    Stats {
        /// Emit raw JSON summary
        #[arg(long)]
        json: bool,
        /// Reset local stats log
        #[arg(long)]
        reset: bool,
    },
    /// Start the 100% local savings web dashboard on 127.0.0.1
    Ui {
        /// Local port to bind (default 4390)
        #[arg(long, default_value_t = 4390)]
        port: u16,
        /// Do not auto-open browser window
        #[arg(long)]
        no_open: bool,
    },
    /// Install boltsh MCP server and optional rules for detected AI clients
    Install {
        /// Preview actions without modifying any files
        #[arg(long)]
        dry_run: bool,
        /// Also write agent usage rules
        #[arg(long)]
        with_rules: bool,
        /// Comma-separated client IDs (antigravity,claude-code,claude-desktop,cursor,windsurf,codex)
        #[arg(long, value_delimiter = ',')]
        only: Option<Vec<String>>,
    },
    /// Cleanly remove boltsh MCP entries and rules from AI clients
    Uninstall {
        /// Preview actions without modifying any files
        #[arg(long)]
        dry_run: bool,
        /// Comma-separated client IDs to uninstall from
        #[arg(long, value_delimiter = ',')]
        only: Option<Vec<String>>,
    },
}

fn main() {
    let cli = Cli::parse();
    let rt = Runtime::new(cli.root);

    match cli.command {
        Commands::Mcp => {
            if let Err(e) = mcp::serve_stdio(&rt) {
                eprintln!("boltsh mcp error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Run {
            command,
            cwd,
            timeout_ms,
            max_chars,
            raw,
            quiet,
        } => {
            let mut opts = ExecOptions::default();
            if let Some(c) = cwd {
                opts.cwd = c;
            }
            opts.timeout_ms = timeout_ms;
            opts.max_chars = if raw { 0 } else { max_chars };
            opts.disable_distill = raw;

            let res = rt.exec(&command, &opts);
            print!("{}", res.stdout);
            if !res.stderr.is_empty() {
                eprint!("{}", res.stderr);
            }
            let quiet_env = std::env::var("BOLTSH_QUIET").ok().as_deref() == Some("1");
            if !quiet && !quiet_env && std::io::stderr().is_terminal() {
                eprintln!(
                    "[boltsh: {:.2}ms | {}{}{}]",
                    res.duration_ms,
                    if res.used_builtin { "builtin" } else { "external" },
                    if res.cache_hits > 0 {
                        format!(" | cache_hits={}", res.cache_hits)
                    } else {
                        String::new()
                    },
                    if res.pipe_detached {
                        " | pipe_detached"
                    } else {
                        ""
                    }
                );
            }
            std::process::exit(res.exit_code);
        }
        Commands::Batch {
            commands,
            cwd,
            concurrency,
        } => {
            let mut opts = ExecOptions::default();
            if let Some(c) = cwd {
                opts.cwd = c;
            }
            let items: Vec<BatchItem> = commands
                .into_iter()
                .enumerate()
                .map(|(i, cmd)| BatchItem {
                    id: Some(format!("cmd_{}", i + 1)),
                    command: cmd,
                    cwd: None,
                    after: Vec::new(),
                    timeout_ms: None,
                })
                .collect();
            let results = rt.exec_batch(&items, &opts, concurrency);
            let mut exit = 0;
            for r in results {
                if r.result.exit_code != 0 {
                    exit = r.result.exit_code;
                }
                println!(
                    "=== [{}] exit={} {:.2}ms ===",
                    r.id, r.result.exit_code, r.result.duration_ms
                );
                print!("{}", r.result.stdout);
                if !r.result.stderr.is_empty() {
                    eprint!("{}", r.result.stderr);
                }
            }
            std::process::exit(exit);
        }
        Commands::Doctor => {
            installer::run_doctor(&rt);
        }
        Commands::Stats { json, reset } => {
            if reset {
                if let Err(e) = rt.stats.reset() {
                    eprintln!("failed to reset stats: {}", e);
                    std::process::exit(1);
                }
                println!("Local boltsh stats reset.");
                return;
            }
            let summary = rt.stats.summary();
            if json {
                println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());
            } else {
                println!("boltsh Local Savings Summary");
                println!("----------------------------");
                println!("Total calls / commands : {} / {}", summary.total_calls, summary.total_commands);
                println!("Built-in calls         : {} ({} cache hits)", summary.builtin_calls, summary.cache_hits);
                println!("Pipe hangs prevented   : {}", summary.pipe_hangs_prevented);
                println!("Est. time saved        : {:.2} s", summary.time_saved_ms / 1000.0);
                println!("Context trimmed        : {} KB", summary.bytes_trimmed / 1024);
                println!("Est. tokens saved      : ~{}", summary.tokens_saved_est);
                println!(
                    "Est. API cost saved    : Gemini ${:.4} | Claude ${:.4} | GPT ${:.4}",
                    summary.cost_saved.gemini_usd,
                    summary.cost_saved.claude_usd,
                    summary.cost_saved.gpt_usd
                );
            }
        }
        Commands::Ui { port, no_open } => {
            if let Err(e) = ui::serve_dashboard(&rt, port, !no_open) {
                eprintln!("boltsh ui error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Install {
            dry_run,
            with_rules,
            only,
        } => {
            if let Err(e) = installer::run_install(dry_run, with_rules, only.as_deref()) {
                eprintln!("boltsh install error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Uninstall { dry_run, only } => {
            if let Err(e) = installer::run_uninstall(dry_run, only.as_deref()) {
                eprintln!("boltsh uninstall error: {}", e);
                std::process::exit(1);
            }
        }
    }
}
