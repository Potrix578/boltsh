use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatEvent {
    pub timestamp_unix: i64,
    pub category: String,
    pub tool: String,
    pub duration_ms: f64,
    pub baseline_est_ms: f64,
    pub raw_bytes: usize,
    pub emitted_bytes: usize,
    pub cache_hit: bool,
    pub used_builtin: bool,
    pub batch_size: u32,
    pub pipe_detached: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryBreakdown {
    pub category: String,
    pub calls: u64,
    pub time_saved_ms: f64,
    pub bytes_trimmed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEstimate {
    pub gemini_usd: f64,
    pub claude_usd: f64,
    pub gpt_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsSummary {
    pub total_calls: u64,
    pub total_commands: u64,
    pub builtin_calls: u64,
    pub cache_hits: u64,
    pub pipe_hangs_prevented: u64,
    pub actual_ms_total: f64,
    pub baseline_ms_total: f64,
    pub time_saved_ms: f64,
    pub raw_bytes_total: u64,
    pub emitted_bytes_total: u64,
    pub bytes_trimmed: u64,
    pub turns_saved: u64,
    pub tokens_saved_est: u64,
    pub cost_saved: CostEstimate,
    pub by_category: Vec<CategoryBreakdown>,
    pub recent: Vec<StatEvent>,
}

pub struct StatsStore {
    path: PathBuf,
    write_lock: Mutex<()>,
}

impl StatsStore {
    pub fn new() -> Self {
        let dir = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("boltsh");
        let _ = fs::create_dir_all(&dir);
        Self {
            path: dir.join("stats.jsonl"),
            write_lock: Mutex::new(()),
        }
    }

    pub fn log_path(&self) -> &PathBuf {
        &self.path
    }

    pub fn record(&self, event: StatEvent) {
        let _guard = self.write_lock.lock();
        if let Ok(line) = serde_json::to_string(&event) {
            if let Ok(mut fh) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                let _ = writeln!(fh, "{}", line);
            }
        }
    }

    pub fn reset(&self) -> std::io::Result<()> {
        let _guard = self.write_lock.lock();
        if self.path.exists() {
            fs::write(&self.path, "")?;
        }
        Ok(())
    }

    pub fn summary(&self) -> StatsSummary {
        let mut events = Vec::new();
        if let Ok(content) = fs::read_to_string(&self.path) {
            for line in content.lines() {
                if let Ok(ev) = serde_json::from_str::<StatEvent>(line) {
                    events.push(ev);
                }
            }
        }

        let mut total_calls = 0u64;
        let mut total_commands = 0u64;
        let mut builtin_calls = 0u64;
        let mut cache_hits = 0u64;
        let mut pipe_hangs_prevented = 0u64;
        let mut actual_ms_total = 0.0f64;
        let mut baseline_ms_total = 0.0f64;
        let mut raw_bytes_total = 0u64;
        let mut emitted_bytes_total = 0u64;
        let mut turns_saved = 0u64;
        let mut cat_map: HashMap<String, (u64, f64, u64)> = HashMap::new();

        for ev in &events {
            total_calls += 1;
            total_commands += ev.batch_size.max(1) as u64;
            if ev.used_builtin {
                builtin_calls += 1;
            }
            if ev.cache_hit {
                cache_hits += 1;
            }
            if ev.pipe_detached {
                pipe_hangs_prevented += 1;
            }
            actual_ms_total += ev.duration_ms;
            baseline_ms_total += ev.baseline_est_ms;
            raw_bytes_total += ev.raw_bytes as u64;
            emitted_bytes_total += ev.emitted_bytes as u64;
            if ev.batch_size > 1 {
                turns_saved += (ev.batch_size - 1) as u64;
            }
            let saved_ms = (ev.baseline_est_ms - ev.duration_ms).max(0.0);
            let trimmed = ev.raw_bytes.saturating_sub(ev.emitted_bytes) as u64;
            let entry = cat_map.entry(ev.category.clone()).or_insert((0, 0.0, 0));
            entry.0 += 1;
            entry.1 += saved_ms;
            entry.2 += trimmed;
        }

        let time_saved_ms = (baseline_ms_total - actual_ms_total).max(0.0);
        let bytes_trimmed = raw_bytes_total.saturating_sub(emitted_bytes_total);
        // Output distillation tokens + avoided multi-turn prompt replay (~12k tok/turn)
        let tokens_saved_est = (bytes_trimmed / 4) + (turns_saved * 12_000);
        let m_tok = tokens_saved_est as f64 / 1_000_000.0;

        let cost_saved = CostEstimate {
            gemini_usd: m_tok * 1.25,
            claude_usd: m_tok * 3.00,
            gpt_usd: m_tok * 2.50,
        };

        let mut by_category: Vec<CategoryBreakdown> = cat_map
            .into_iter()
            .map(|(category, (calls, time_saved_ms, bytes_trimmed))| CategoryBreakdown {
                category,
                calls,
                time_saved_ms,
                bytes_trimmed,
            })
            .collect();
        by_category.sort_by(|a, b| b.calls.cmp(&a.calls));

        let recent_start = events.len().saturating_sub(50);
        let mut recent = events[recent_start..].to_vec();
        recent.reverse();

        StatsSummary {
            total_calls,
            total_commands,
            builtin_calls,
            cache_hits,
            pipe_hangs_prevented,
            actual_ms_total,
            baseline_ms_total,
            time_saved_ms,
            raw_bytes_total,
            emitted_bytes_total,
            bytes_trimmed,
            turns_saved,
            tokens_saved_est,
            cost_saved,
            by_category,
            recent,
        }
    }
}
