use crate::runner::{BatchItem, ExecOptions, Runtime};
use serde_json::json;
use tiny_http::{Header, Method, Response, Server};

const DASHBOARD_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>boltsh — Local Savings Dashboard</title>
<style>
  :root {
    --bg: #0b0e14;
    --card: #121722;
    --border: #20293d;
    --text: #e6edf7;
    --muted: #8b9bb4;
    --accent: #38bdf8;
    --green: #34d399;
    --amber: #fbbf24;
    --purple: #a78bfa;
  }
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    font-family: system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
    background: var(--bg);
    color: var(--text);
    line-height: 1.5;
    padding: 28px;
    max-width: 1180px;
    margin: 0 auto;
  }
  header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: 16px;
    margin-bottom: 24px;
    padding-bottom: 16px;
    border-bottom: 1px solid var(--border);
  }
  .brand { display: flex; align-items: center; gap: 12px; }
  .logo {
    width: 36px; height: 36px; border-radius: 10px;
    background: linear-gradient(135deg, #38bdf8, #818cf8);
    display: grid; place-items: center; font-weight: 800; color: #07101d; font-size: 18px;
  }
  h1 { font-size: 20px; font-weight: 700; letter-spacing: -0.02em; }
  .sub { color: var(--muted); font-size: 13px; }
  .controls { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
  select, button {
    background: var(--card);
    color: var(--text);
    border: 1px solid var(--border);
    padding: 7px 12px;
    border-radius: 8px;
    font-size: 13px;
    cursor: pointer;
  }
  button:hover, select:hover { border-color: var(--accent); }
  button.danger:hover { border-color: #f87171; color: #fca5a5; }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
    gap: 14px;
    margin-bottom: 22px;
  }
  .card {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 18px;
  }
  .kpi-label { color: var(--muted); font-size: 12px; text-transform: uppercase; letter-spacing: 0.06em; }
  .kpi-val { font-size: 28px; font-weight: 700; margin-top: 6px; font-variant-numeric: tabular-nums; }
  .kpi-sub { color: var(--muted); font-size: 12px; margin-top: 4px; }
  .c-accent { color: var(--accent); }
  .c-green { color: var(--green); }
  .c-amber { color: var(--amber); }
  .c-purple { color: var(--purple); }
  .split { display: grid; grid-template-columns: 1fr 1.4fr; gap: 16px; }
  @media (max-width: 820px) { .split { grid-template-columns: 1fr; } }
  h2 { font-size: 15px; font-weight: 600; margin-bottom: 14px; }
  .bar-row { margin-bottom: 12px; }
  .bar-head { display: flex; justify-content: space-between; font-size: 13px; margin-bottom: 4px; }
  .bar-track { height: 8px; background: #1a2234; border-radius: 99px; overflow: hidden; }
  .bar-fill { height: 100%; background: linear-gradient(90deg, #38bdf8, #34d399); border-radius: 99px; }
  table { width: 100%; border-collapse: collapse; font-size: 13px; }
  th, td { text-align: left; padding: 8px 6px; border-bottom: 1px solid var(--border); }
  th { color: var(--muted); font-weight: 500; font-size: 12px; }
  .pill {
    display: inline-block; padding: 2px 7px; border-radius: 99px;
    font-size: 11px; background: #1a2438; color: var(--accent);
  }
  .pill.warn { background: #2c2112; color: var(--amber); }
  .pill.hit { background: #102a22; color: var(--green); }
  .empty { color: var(--muted); font-size: 13px; padding: 16px 0; }
</style>
</head>
<body>
  <header>
    <div class="brand">
      <div class="logo">⚡</div>
      <div>
        <h1>boltsh Dashboard</h1>
        <div class="sub">100% local on 127.0.0.1 · Zero telemetry · No raw command arguments stored</div>
      </div>
    </div>
    <div class="controls">
      <select id="modelSel">
        <option value="gemini">Pricing: Gemini ($1.25 / 1M tok)</option>
        <option value="claude">Pricing: Claude ($3.00 / 1M tok)</option>
        <option value="gpt">Pricing: GPT ($2.50 / 1M tok)</option>
      </select>
      <button id="testBtn">Run Self-Test</button>
      <button id="refreshBtn">Refresh</button>
      <button id="resetBtn" class="danger">Reset Stats</button>
    </div>
  </header>

  <section class="grid">
    <div class="card">
      <div class="kpi-label">Time Saved</div>
      <div class="kpi-val c-accent" id="kTime">0.0 s</div>
      <div class="kpi-sub" id="kTimeSub">0 commands executed</div>
    </div>
    <div class="card">
      <div class="kpi-label">Est. Cost Saved</div>
      <div class="kpi-val c-green" id="kCost">$0.000</div>
      <div class="kpi-sub" id="kTokens">0 tokens saved</div>
    </div>
    <div class="card">
      <div class="kpi-label">Context Trimmed</div>
      <div class="kpi-val c-purple" id="kTrim">0 KB</div>
      <div class="kpi-sub" id="kTurns">0 agent turns avoided via batching</div>
    </div>
    <div class="card">
      <div class="kpi-label">Built-in &amp; Cache</div>
      <div class="kpi-val c-amber" id="kBuiltin">0%</div>
      <div class="kpi-sub" id="kHangs">0 orphan-pipe hangs prevented</div>
    </div>
  </section>

  <section class="split">
    <div class="card">
      <h2>Category Breakdown</h2>
      <div id="catBars" class="empty">No data yet. Run commands with boltsh!</div>
    </div>
    <div class="card">
      <h2>Recent Anonymized Traces</h2>
      <div style="overflow-x:auto">
        <table>
          <thead>
            <tr><th>Tool</th><th>Category</th><th>Time</th><th>Trimmed</th><th>Flags</th></tr>
          </thead>
          <tbody id="recentBody">
            <tr><td colspan="5" class="empty">Waiting for commands...</td></tr>
          </tbody>
        </table>
      </div>
    </div>
  </section>

<script>
let lastData = null;

function fmtMs(ms) {
  if (ms >= 60000) return (ms / 60000).toFixed(1) + ' min';
  if (ms >= 1000) return (ms / 1000).toFixed(2) + ' s';
  return ms.toFixed(1) + ' ms';
}
function fmtBytes(b) {
  if (b >= 1048576) return (b / 1048576).toFixed(2) + ' MB';
  if (b >= 1024) return (b / 1024).toFixed(1) + ' KB';
  return b + ' B';
}

function render(data) {
  lastData = data;
  const s = data.summary;
  const model = document.getElementById('modelSel').value;
  const cost = model === 'claude' ? s.cost_saved.claude_usd
             : model === 'gpt' ? s.cost_saved.gpt_usd
             : s.cost_saved.gemini_usd;

  document.getElementById('kTime').textContent = fmtMs(s.time_saved_ms);
  const cmdLbl = s.total_commands === 1 ? 'cmd' : 'cmds';
  const callLbl = s.total_calls === 1 ? 'call' : 'calls';
  document.getElementById('kTimeSub').textContent = `${s.total_commands} ${cmdLbl} across ${s.total_calls} ${callLbl}`;
  document.getElementById('kCost').textContent = '$' + cost.toFixed(4);
  document.getElementById('kTokens').textContent = `~${s.tokens_saved_est.toLocaleString()} tokens saved`;
  document.getElementById('kTrim').textContent = fmtBytes(s.bytes_trimmed);
  const turnLbl = s.turns_saved === 1 ? 'turn' : 'turns';
  document.getElementById('kTurns').textContent = `${s.turns_saved} ${turnLbl} avoided via run_batch`;
  const pct = s.total_calls ? Math.round((s.builtin_calls / s.total_calls) * 100) : 0;
  document.getElementById('kBuiltin').textContent = `${pct}%`;
  const hangLbl = s.pipe_hangs_prevented === 1 ? 'hang' : 'hangs';
  document.getElementById('kHangs').textContent = `${s.cache_hits} cache hits · ${s.pipe_hangs_prevented} ${hangLbl} cut`;

  const catEl = document.getElementById('catBars');
  if (!s.by_category.length) {
    catEl.innerHTML = '<div class="empty">No data yet. Run commands with boltsh!</div>';
  } else {
    const maxCalls = Math.max(...s.by_category.map(c => c.calls), 1);
    catEl.innerHTML = s.by_category.map(c => {
      const w = Math.max(4, Math.round((c.calls / maxCalls) * 100));
      return `<div class="bar-row">
        <div class="bar-head"><span><strong>${c.category}</strong> (${c.calls})</span><span style="color:var(--muted)">saved ${fmtMs(c.time_saved_ms)}</span></div>
        <div class="bar-track"><div class="bar-fill" style="width:${w}%"></div></div>
      </div>`;
    }).join('');
  }

  const tb = document.getElementById('recentBody');
  if (!s.recent.length) {
    tb.innerHTML = '<tr><td colspan="5" class="empty">Waiting for commands...</td></tr>';
  } else {
    tb.innerHTML = s.recent.slice(0, 20).map(ev => {
      const trimmed = Math.max(0, ev.raw_bytes - ev.emitted_bytes);
      const flags = [];
      if (ev.used_builtin) flags.push('<span class="pill">builtin</span>');
      if (ev.cache_hit) flags.push('<span class="pill hit">cache</span>');
      if (ev.pipe_detached) flags.push('<span class="pill warn">pipe-cut</span>');
      if (ev.batch_size > 1) flags.push(`<span class="pill">x${ev.batch_size}</span>`);
      return `<tr>
        <td><code>${ev.tool}</code></td>
        <td>${ev.category}</td>
        <td>${ev.duration_ms.toFixed(1)} ms</td>
        <td>${trimmed > 0 ? fmtBytes(trimmed) : '—'}</td>
        <td>${flags.join(' ')}</td>
      </tr>`;
    }).join('');
  }
}

async function load() {
  const res = await fetch('/api/stats');
  const data = await res.json();
  render(data);
}

document.getElementById('modelSel').addEventListener('change', () => { if (lastData) render(lastData); });
document.getElementById('testBtn').addEventListener('click', async () => {
  const btn = document.getElementById('testBtn');
  btn.textContent = 'Running...';
  await fetch('/api/selftest', { method: 'POST' });
  await load();
  btn.textContent = 'Run Self-Test';
});
document.getElementById('refreshBtn').addEventListener('click', load);
document.getElementById('resetBtn').addEventListener('click', async () => {
  if (!confirm('Reset all local boltsh stats?')) return;
  await fetch('/api/reset', { method: 'POST' });
  load();
});

load();
setInterval(load, 4000);
</script>
</body>
</html>
"##;

pub fn serve_dashboard(rt: &Runtime, port: u16, open_browser: bool) -> Result<(), String> {
    let bind_addr = format!("127.0.0.1:{}", port);
    let server = Server::http(&bind_addr)
        .or_else(|_| Server::http("127.0.0.1:0"))
        .map_err(|e| format!("failed to bind local dashboard server: {}", e))?;

    let actual_addr = server.server_addr().to_string();
    let url = format!("http://{}", actual_addr);
    eprintln!("boltsh local dashboard running at {}", url);
    eprintln!("Press Ctrl+C to stop. (Localhost-only, zero telemetry.)");

    if open_browser {
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("cmd.exe")
                .args(["/C", "start", "", &url])
                .spawn();
        }
    }

    for request in server.incoming_requests() {
        let path = request.url().split('?').next().unwrap_or("/");
        match (request.method(), path) {
            (&Method::Get, "/") | (&Method::Get, "/index.html") => {
                let header = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
                let resp = Response::from_string(DASHBOARD_HTML).with_header(header);
                let _ = request.respond(resp);
            }
            (&Method::Get, "/api/stats") => {
                let summary = rt.stats.summary();
                let (entries, bytes, hits, misses) = rt.file_cache.stats();
                let payload = json!({
                    "summary": summary,
                    "ram_cache": {
                        "entries": entries,
                        "bytes": bytes,
                        "hits": hits,
                        "misses": misses
                    }
                });
                let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
                let resp = Response::from_string(payload.to_string()).with_header(header);
                let _ = request.respond(resp);
            }
            (&Method::Post, "/api/selftest") => {
                let opts = ExecOptions::default();
                let items = vec![
                    BatchItem { id: Some("echo".into()), command: "echo boltsh-ok | tr a-z A-Z".into(), cwd: None, after: vec![], timeout_ms: None },
                    BatchItem { id: Some("jq".into()), command: r#"echo '{"status":"healthy","engine":"boltsh"}' | jq -r '.engine'"#.into(), cwd: None, after: vec![], timeout_ms: None },
                    BatchItem { id: Some("sys".into()), command: "whoami && hostname && date".into(), cwd: None, after: vec![], timeout_ms: None },
                ];
                let _ = rt.exec_batch(&items, &opts, 4);
                let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
                let resp = Response::from_string(r#"{"ok":true}"#).with_header(header);
                let _ = request.respond(resp);
            }
            (&Method::Post, "/api/reset") => {
                let _ = rt.stats.reset();
                let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
                let resp = Response::from_string(r#"{"ok":true}"#).with_header(header);
                let _ = request.respond(resp);
            }
            _ => {
                let resp = Response::from_string("Not Found").with_status_code(404);
                let _ = request.respond(resp);
            }
        }
    }

    Ok(())
}
