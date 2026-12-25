use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use tokio::sync::Mutex;

pub struct Metrics {
    started: Instant,
    by_tool: Mutex<BTreeMap<(String, String), u64>>,
    pub http_requests: AtomicU64,
    pub worker_jobs_done: AtomicU64,
    pub worker_errors: AtomicU64,
    pub resource_reads: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            by_tool: Mutex::new(BTreeMap::new()),
            http_requests: AtomicU64::new(0),
            worker_jobs_done: AtomicU64::new(0),
            worker_errors: AtomicU64::new(0),
            resource_reads: AtomicU64::new(0),
        }
    }

    pub async fn record_tool(&self, tool: &str, outcome: &str) {
        let safe_tool = if tool.starts_with("memtrace_") && tool.len() <= 32 {
            tool.to_string()
        } else {
            "other".to_string()
        };
        let safe_outcome = match outcome {
            "ok" | "error" | "invalid_params" => outcome,
            _ => "error",
        };
        let mut g = self.by_tool.lock().await;
        *g.entry((safe_tool, safe_outcome.to_string())).or_insert(0) += 1;
    }

    pub async fn render_prometheus(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP memtrace_tool_calls_total Total MCP/REST tool invocations by tool and outcome.\n");
        out.push_str("# TYPE memtrace_tool_calls_total counter\n");
        {
            let g = self.by_tool.lock().await;
            for ((tool, outcome), count) in g.iter() {
                out.push_str(&format!("memtrace_tool_calls_total{{tool=\"{tool}\",outcome=\"{outcome}\"}} {count}\n"));
            }
        }
        out.push_str("# HELP memtrace_http_requests_total Total HTTP requests handled.\n");
        out.push_str("# TYPE memtrace_http_requests_total counter\n");
        out.push_str(&format!("memtrace_http_requests_total {}\n", self.http_requests.load(Ordering::Relaxed)));
        out.push_str("# HELP memtrace_worker_jobs_processed_total Background jobs successfully processed.\n");
        out.push_str("# TYPE memtrace_worker_jobs_processed_total counter\n");
        out.push_str(&format!("memtrace_worker_jobs_processed_total {}\n", self.worker_jobs_done.load(Ordering::Relaxed)));
        out.push_str("# HELP memtrace_worker_errors_total Background worker loop errors.\n");
        out.push_str("# TYPE memtrace_worker_errors_total counter\n");
        out.push_str(&format!("memtrace_worker_errors_total {}\n", self.worker_errors.load(Ordering::Relaxed)));
        out.push_str("# HELP memtrace_resource_reads_total Successful MCP resource reads.\n");
        out.push_str("# TYPE memtrace_resource_reads_total counter\n");
        out.push_str(&format!("memtrace_resource_reads_total {}\n", self.resource_reads.load(Ordering::Relaxed)));
        out.push_str("# HELP memtrace_uptime_seconds Process uptime in seconds.\n");
        out.push_str("# TYPE memtrace_uptime_seconds gauge\n");
        out.push_str(&format!("memtrace_uptime_seconds {}\n", self.started.elapsed().as_secs_f64()));
        out
    }
}
