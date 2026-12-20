# boltsh ⚡

**Fast, low-token native Windows command runner, cached built-in toolkit, smart output distiller, 3-tool MCP server, and 100% local savings dashboard — in one standalone Rust `.exe`.**

---

## Why `boltsh`?

AI coding agents on Windows lose time and burn quota for three reasons:
1. **Slow per-command PowerShell startup (~150–350 ms each)** repeated across dozens of tool calls.
2. **Windows orphan-pipe hangs (25–60 s)** when a spawned command leaves a background grandchild holding `stdout`/`stderr` open.
3. **Token bloat** from sequential exploratory turns, ANSI escape noise, `Compiling`/`Downloading` chatter, lockfile diffs, and oversized logs or HTML pages entering conversation history.

`boltsh` keeps a single native Rust binary running over MCP stdio with 35+ in-memory built-ins, a live-invalidated **64 MB RAM cache**, **150 ms orphan-pipe detachment**, **semantic output compression + `@outN` spill drill-down**, and a **100% local savings dashboard**.

---

## Key Features

- **Ultra-lean 3-tool MCP server (`boltsh mcp`)**: Strictly `run`, `run_batch`, and `session` (~370 tokens total schema overhead) with parallel DAG execution (`after` dependencies) and an enforced `8 KB` batch budget.
- **35+ in-process built-ins + 64 MB RAM cache**: `map`, `rg` (grouped output), `grep`, `fd`, `find`, `outline`, `slice`, `cat`, `head`, `tail`, `wc`, `jq`, `sed`, `awk`, `diff`, `sort`, `uniq`, `cut`, `tr`, `tee`, `ls`, `stat`, `sha256sum`, `fetch`, and core shell utilities with automatic `PATH` fallback and Windows OEM codepage decoding.
- **Windows orphan-pipe guard**: External processes use Win32 Job Objects + a **150 ms** post-exit pipe drain window so background grandchildren never hang your agent.
- **Semantic token compression & `@outN` spill buffer**:
  - Strips ANSI codes and `\r` progress bar overwrites
  - Collapses `Compiling`/`Downloading` build chatter and repeated lines (`[xN]`)
  - Folds noisy lockfile diffs (`Cargo.lock`, `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`)
  - Saves full outputs >6 KB as `@out1`..`@out32` so agents inspect exact ranges via `slice @out1 A-B` or `rg "err" @out1` in `0.05 ms` without re-running commands.
- **Smart web distillation (`fetch <url>`)**: SSRF-guarded HTML-to-Markdown with 1-hour local cache and instant `--section`, `--query`, `--find`, and `--lines` drill-down.
- **100% local dashboard (`boltsh ui` / `boltsh stats`)**: Runs strictly on `127.0.0.1` with zero telemetry and no raw command arguments stored.
- **One-command multi-client installer (`boltsh install`)**: Auto-detects Antigravity, Claude Code, Claude Desktop, Cursor, Windsurf, and Codex CLI, adds `boltsh` to User `PATH`, creates a Start Menu shortcut, backs up configs (`*.boltsh.bak`), supports `--dry-run`, and cleanly reverses via `boltsh uninstall`.

---

## Quick Start

### Option 1: Download prebuilt binary (Windows 10/11)

Download `boltsh-windows-x86_64.exe` from [GitHub Releases](https://github.com/Potrix578/boltsh/releases), verify against `SHA256SUMS.txt`, and run:

```powershell
Get-FileHash .\boltsh-windows-x86_64.exe -Algorithm SHA256
.\boltsh-windows-x86_64.exe install --dry-run --with-rules
.\boltsh-windows-x86_64.exe install --with-rules
```

### Option 2: Build from source (Windows 10/11)

```powershell
cargo test
cargo build --release

# Run self-check & live benchmark
.\target\release\boltsh.exe doctor

# Preview & install MCP server + low-token agent rules
.\target\release\boltsh.exe install --dry-run --with-rules
.\target\release\boltsh.exe install --with-rules
```

Restart your AI client (or reload MCP servers), then open the local dashboard anytime via the Start Menu (**`boltsh Dashboard`**) or:

```powershell
boltsh ui
boltsh stats
```

---

## CLI Reference

| Command | Description |
| --- | --- |
| `boltsh mcp [--root <dir>]` | Start the 3-tool MCP server over stdio |
| `boltsh run "<cmd>" [--cwd <dir>] [--max-chars N] [--raw] [-q]` | Execute a command/pipeline directly |
| `boltsh batch "<cmd1>" "<cmd2>" ...` | Execute multiple commands concurrently |
| `boltsh doctor` | Run live Windows micro-benchmark, RAM cache, pipe-hang, and client checks |
| `boltsh ui [--port 4390] [--no-open]` | Launch the local `127.0.0.1` savings dashboard |
| `boltsh stats [--json] [--reset]` | View or reset local savings metrics |
| `boltsh install [--dry-run] [--with-rules] [--only <clients>]` | Install binary, `PATH`, Start Menu shortcut, MCP configs, and rules |
| `boltsh uninstall [--dry-run] [--only <clients>]` | Cleanly remove MCP entries, rules, `PATH`, and Start Menu shortcut |

---

## Security & Opt-Outs

- **`--root <dir>` / `BOLTSH_ROOT`**: Restricts built-in file operations and `cwd` inside the target directory (note: external binaries run under your normal Windows user token; use a VM/container/Sandbox for untrusted code).
- **`BOLTSH_NO_BUILTIN`**: Comma-separated built-in names (or `1` / `*`) to bypass built-ins and delegate to native `PATH` executables (automatically skipping `System32` MS-DOS traps like `find.exe`/`sort.exe`).
- **`BOLTSH_QUIET=1`**: Suppresses the interactive timing footnote on `stderr`.

## License

MIT — see [LICENSE](LICENSE).
