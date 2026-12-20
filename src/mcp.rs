use crate::distill;
use crate::runner::{BatchItem, ExecOptions, Runtime, DEFAULT_BATCH_MAX_CHARS};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

pub fn serve_stdio(rt: &Runtime) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {}", e) }
                });
                writeln!(out, "{}", err_resp)?;
                out.flush()?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications (no id) require no response
        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => {
                let client_proto = params
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": client_proto,
                        "capabilities": {
                            "tools": {}
                        },
                        "serverInfo": {
                            "name": "boltsh",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let (text, is_error) = dispatch_tool(rt, name, &args);
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": is_error
                    }
                })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {}", method) }
            }),
        };

        writeln!(out, "{}", response)?;
        out.flush()?;
    }

    Ok(())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "run",
            "description": "Fast Windows command runner. Cached built-ins: map, rg, fd, find, outline, slice, cat, head, tail, wc, jq, sed, awk, diff, fetch. Strips ANSI/noise, folds lockfiles, saves >6KB output as @outN.",
            "_meta": { "anthropic/alwaysLoad": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "timeout_ms": { "type": "integer" },
                    "max_chars": { "type": "integer" },
                    "session": { "type": "string" }
                },
                "required": ["command"]
            }
        },
        {
            "name": "run_batch",
            "description": "Run multiple commands in parallel in 1 turn (supports `after` deps). Enforces 8KB total output budget.",
            "_meta": { "anthropic/alwaysLoad": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "commands": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "command": { "type": "string" },
                                "cwd": { "type": "string" },
                                "after": { "type": "array", "items": { "type": "string" } },
                                "timeout_ms": { "type": "integer" }
                            },
                            "required": ["command"]
                        }
                    },
                    "cwd": { "type": "string" },
                    "concurrency": { "type": "integer" },
                    "timeout_ms": { "type": "integer" },
                    "max_chars": { "type": "integer" }
                },
                "required": ["commands"]
            }
        },
        {
            "name": "session",
            "description": "Stateful shell session preserving cd/export across calls.",
            "_meta": { "anthropic/alwaysLoad": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "exec", "list", "close"] },
                    "id": { "type": "string" },
                    "command": { "type": "string" },
                    "cwd": { "type": "string" }
                },
                "required": ["action"]
            }
        }
    ])
}

fn dispatch_tool(rt: &Runtime, name: &str, args: &Value) -> (String, bool) {
    match name {
        "run" => {
            let Some(cmd) = args.get("command").and_then(|v| v.as_str()) else {
                return ("error: missing required 'command' parameter".to_string(), true);
            };
            let mut opts = ExecOptions::default();
            if let Some(c) = args.get("cwd").and_then(|v| v.as_str()) {
                opts.cwd = PathBuf::from(c);
            }
            if let Some(t) = args.get("timeout_ms").and_then(|v| v.as_u64()) {
                opts.timeout_ms = t;
            }
            if let Some(m) = args.get("max_chars").and_then(|v| v.as_u64()) {
                opts.max_chars = m as usize;
            }
            if let Some(s) = args.get("session").and_then(|v| v.as_str()) {
                opts.session_id = Some(s.to_string());
            }
            let res = rt.exec(cmd, &opts);
            let mut body = String::new();
            if !res.stdout.is_empty() {
                body.push_str(&res.stdout);
            }
            if !res.stderr.is_empty() {
                if !body.is_empty() && !body.ends_with('\n') {
                    body.push('\n');
                }
                body.push_str("[stderr]\n");
                body.push_str(&res.stderr);
            }
            let meta = format!(
                "\n[{}|{:.1}ms|{}{}{}]",
                res.exit_code,
                res.duration_ms,
                if res.used_builtin { "bi" } else { "ext" },
                if res.cache_hits > 0 {
                    format!("|hit:{}", res.cache_hits)
                } else {
                    String::new()
                },
                if res.pipe_detached { "|cut" } else { "" }
            );
            body.push_str(&meta);
            (body, res.exit_code != 0)
        }
        "run_batch" => {
            let Some(cmds_val) = args.get("commands") else {
                return ("error: missing 'commands' array".to_string(), true);
            };
            let items: Vec<BatchItem> = match serde_json::from_value(cmds_val.clone()) {
                Ok(v) => v,
                Err(e) => return (format!("error parsing commands: {}", e), true),
            };
            let mut opts = ExecOptions::default();
            if let Some(c) = args.get("cwd").and_then(|v| v.as_str()) {
                opts.cwd = PathBuf::from(c);
            }
            if let Some(t) = args.get("timeout_ms").and_then(|v| v.as_u64()) {
                opts.timeout_ms = t;
            }
            let total_budget = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .map(|m| m as usize)
                .unwrap_or(DEFAULT_BATCH_MAX_CHARS);
            opts.max_chars = total_budget;
            let concurrency = args
                .get("concurrency")
                .and_then(|v| v.as_u64())
                .unwrap_or(8) as usize;

            let results = rt.exec_batch(&items, &opts, concurrency);
            let mut out = String::new();
            let mut any_err = false;
            for item in &results {
                if item.result.exit_code != 0 {
                    any_err = true;
                }
                out.push_str(&format!(
                    "== [{}] ({}|{}|{:.1}ms{}) ==\n",
                    item.id,
                    item.command_preview,
                    item.result.exit_code,
                    item.result.duration_ms,
                    if item.result.pipe_detached { "|cut" } else { "" }
                ));
                if !item.result.stdout.is_empty() {
                    out.push_str(&item.result.stdout);
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                if !item.result.stderr.is_empty() {
                    out.push_str("[err] ");
                    out.push_str(&item.result.stderr);
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            // Enforce strict total batch cap so 10-command batches never blow up LLM context
            if total_budget > 0 && out.len() > total_budget {
                let spill_id = rt.output_store.save(&out);
                out = distill::distill_text(&out, total_budget, "run_batch", Some(&spill_id));
            }
            (out, any_err)
        }
        "session" => {
            let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            match action {
                "create" => {
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("default")
                        .to_string();
                    let cwd = args
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| {
                            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                        });
                    let info = rt.sessions.create(id, cwd);
                    (
                        serde_json::to_string_pretty(&info).unwrap_or_default(),
                        false,
                    )
                }
                "list" => {
                    let list = rt.sessions.list();
                    (
                        serde_json::to_string_pretty(&list).unwrap_or_default(),
                        false,
                    )
                }
                "close" => {
                    let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("default");
                    let closed = rt.sessions.close(id);
                    (format!("closed={}", closed), !closed)
                }
                "exec" => {
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("default")
                        .to_string();
                    let Some(cmd) = args.get("command").and_then(|v| v.as_str()) else {
                        return ("error: action=exec requires 'command'".to_string(), true);
                    };
                    let mut opts = ExecOptions::default();
                    opts.session_id = Some(id);
                    let res = rt.exec(cmd, &opts);
                    let mut body = res.stdout;
                    if !res.stderr.is_empty() {
                        body.push_str("\n[stderr]\n");
                        body.push_str(&res.stderr);
                    }
                    (body, res.exit_code != 0)
                }
                _ => (
                    format!("error: unknown session action '{}'", action),
                    true,
                ),
            }
        }
        _ => (format!("error: unknown tool '{}'", name), true),
    }
}
