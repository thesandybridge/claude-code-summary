use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use futures::stream::{self, StreamExt};
use clap::Parser;
use glob::glob;
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "claude-code-summary")]
#[command(about = "Summarize Claude Code sessions across agents for a date range")]
struct Cli {
    #[arg(long, help = "Start date (YYYY-MM-DD); not needed with --from-json")]
    from: Option<String>,

    #[arg(long, help = "End date inclusive (YYYY-MM-DD); not needed with --from-json")]
    to: Option<String>,

    #[arg(long, help = "Regenerate HTML from a previously saved .json report (skips summarization)")]
    from_json: Option<PathBuf>,

    #[arg(long, help = "Path to ~/.claude/projects (auto-detected if omitted)")]
    projects_dir: Option<PathBuf>,

    #[arg(long, default_value = "claude-sonnet-4-20250514", help = "Model for summarization")]
    model: String,

    #[arg(long, default_value = "report.html", help = "Output path for the HTML report")]
    output: PathBuf,

    #[arg(long, help = "Do not open the report in a browser when done")]
    no_open: bool,

    #[arg(long, default_value_t = 4000, help = "Max tokens per session to send for summarization")]
    max_context_tokens: usize,

    #[arg(long, default_value_t = 1024, help = "Max tokens for summary response")]
    max_summary_tokens: u32,

    #[arg(long, help = "Filter to sessions matching this project path substring")]
    project_filter: Option<String>,

    #[arg(long, help = "Include sub-agent sessions (agent-*.jsonl)")]
    include_agents: bool,

    #[arg(long, default_value_t = 5, help = "Number of sessions to summarize concurrently")]
    concurrency: usize,

    #[arg(long, help = "Dry run: list matching sessions without summarizing")]
    dry_run: bool,
}

#[derive(Debug, Clone)]
struct SessionInfo {
    path: PathBuf,
    project: String,
    session_id: String,
    is_agent: bool,
    modified: DateTime<Utc>,
    message_count: usize,
    excerpt: String,
}

#[derive(Debug, Serialize)]
struct AnthropicRequest {
    model: String,
    max_tokens: u32,
    messages: Vec<AnthropicMessage>,
    system: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct AnthropicMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct AnthropicResponse {
    content: Vec<ContentBlock>,
}

#[derive(Debug, Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SessionLine {
    #[serde(rename = "type")]
    msg_type: Option<String>,
    role: Option<String>,
    message: Option<MessageContent>,
}

#[derive(Debug, Deserialize)]
struct MessageContent {
    role: Option<String>,
    content: Option<serde_json::Value>,
}

fn discover_sessions(
    projects_dir: &PathBuf,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    project_filter: &Option<String>,
    include_agents: bool,
) -> Vec<SessionInfo> {
    let mut sessions = Vec::new();

    let pattern = format!("{}/*/*.jsonl", projects_dir.display());
    let entries: Vec<PathBuf> = glob(&pattern)
        .expect("Failed to glob projects dir")
        .filter_map(|e| e.ok())
        .collect();

    for path in entries {
        let filename = path.file_name().unwrap().to_string_lossy().to_string();

        let is_agent = filename.starts_with("agent-");
        if is_agent && !include_agents {
            continue;
        }

        let metadata = match fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };

        let modified: DateTime<Utc> = metadata.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH).into();
        if modified < from || modified > to {
            continue;
        }

        let project = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        if let Some(filter) = project_filter {
            if !project.contains(filter) {
                continue;
            }
        }

        let session_id = filename.trim_end_matches(".jsonl").to_string();

        let (message_count, excerpt) = extract_session_preview(&path);

        if message_count == 0 {
            continue;
        }

        sessions.push(SessionInfo {
            path,
            project,
            session_id,
            is_agent,
            modified,
            message_count,
            excerpt,
        });
    }

    sessions.sort_by(|a, b| a.modified.cmp(&b.modified));
    sessions
}

fn extract_session_preview(path: &PathBuf) -> (usize, String) {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return (0, String::new()),
    };

    let reader = BufReader::new(file);
    let mut count = 0;
    let mut first_user_msg = String::new();

    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => continue,
        };

        if line.trim().is_empty() {
            continue;
        }

        let parsed: Result<SessionLine, _> = serde_json::from_str(&line);
        if let Ok(entry) = parsed {
            let role = entry.role.as_deref()
                .or_else(|| entry.message.as_ref().and_then(|m| m.role.as_deref()));

            if role == Some("user") || role == Some("assistant") {
                count += 1;
            }

            if role == Some("user") && first_user_msg.is_empty() {
                if let Some(msg) = &entry.message {
                    if let Some(content) = &msg.content {
                        first_user_msg = extract_text_from_content(content);
                    }
                }
            }
        }
    }

    let preview = if first_user_msg.len() > 200 {
        format!("{}...", &first_user_msg[..200])
    } else {
        first_user_msg
    };

    (count, preview)
}

fn extract_text_from_content(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(arr) => {
            arr.iter()
                .filter_map(|item| {
                    if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                        item.get("text").and_then(|t| t.as_str()).map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        _ => String::new(),
    }
}

fn extract_conversation_for_summary(path: &PathBuf, max_chars: usize) -> String {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return String::new(),
    };

    let reader = BufReader::new(file);
    let mut messages = Vec::new();
    let mut total_chars = 0;

    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => continue,
        };

        if line.trim().is_empty() {
            continue;
        }

        let parsed: Result<SessionLine, _> = serde_json::from_str(&line);
        if let Ok(entry) = parsed {
            let role = entry.role.as_deref()
                .or_else(|| entry.message.as_ref().and_then(|m| m.role.as_deref()));

            let text = entry.message.as_ref()
                .and_then(|m| m.content.as_ref())
                .map(|c| extract_text_from_content(c))
                .unwrap_or_default();

            if text.is_empty() {
                continue;
            }

            match role {
                Some("user") => {
                    let truncated = truncate_str(&text, 500);
                    let formatted = format!("USER: {}", truncated);
                    total_chars += formatted.len();
                    if total_chars > max_chars {
                        break;
                    }
                    messages.push(formatted);
                }
                Some("assistant") => {
                    let truncated = truncate_str(&text, 1000);
                    let formatted = format!("ASSISTANT: {}", truncated);
                    total_chars += formatted.len();
                    if total_chars > max_chars {
                        break;
                    }
                    messages.push(formatted);
                }
                _ => {}
            }
        }
    }

    messages.join("\n\n")
}

fn truncate_str(s: &str, max_len: usize) -> String {
    if s.len() > max_len {
        format!("{}...[truncated]", &s[..max_len])
    } else {
        s.to_string()
    }
}

async fn summarize_session(
    client: &reqwest::Client,
    api_key: &str,
    model: &str,
    session: &SessionInfo,
    conversation: &str,
    max_tokens: u32,
) -> Result<String, String> {
    let request = AnthropicRequest {
        model: model.to_string(),
        max_tokens,
        system: "You are summarizing a Claude Code session transcript. \
                 Produce a concise summary covering: \
                 1) What was the goal/task \
                 2) Key actions taken (files modified, commands run, decisions made) \
                 3) Outcome/status (completed, in-progress, blocked) \
                 Keep it to 3-6 sentences. Be specific about file names, features, and bugs. \
                 Do not use markdown headers. Just plain prose."
            .to_string(),
        messages: vec![AnthropicMessage {
            role: "user".to_string(),
            content: format!(
                "Summarize this Claude Code session:\n\nProject: {}\nSession ID: {}\nDate: {}\n\n---\n\n{}",
                session.project,
                session.session_id,
                session.modified.format("%Y-%m-%d %H:%M UTC"),
                conversation
            ),
        }],
    };

    let response = client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&request)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("API error {}: {}", status, body));
    }

    let resp: AnthropicResponse = response
        .json()
        .await
        .map_err(|e| format!("Parse error: {}", e))?;

    let text = resp
        .content
        .iter()
        .filter(|b| b.block_type == "text")
        .filter_map(|b| b.text.as_ref())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");

    Ok(text)
}

fn decode_project_path(encoded: &str) -> String {
    encoded.replace('-', "/")
}


#[derive(Debug, Serialize, Deserialize)]
struct SavedSession {
    id: String,
    project: String,
    project_decoded: String,
    date: String,      // "2026-02-12 14:30 UTC"
    date_day: String,  // "2026-02-12"  (for activity chart)
    message_count: usize,
    is_agent: bool,
    summary: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedReport {
    from: String,
    to: String,
    sessions: Vec<SavedSession>,
}

fn build_saved_report(
    sessions: &[SessionInfo],
    summaries: &HashMap<String, String>,
    from: &str,
    to: &str,
) -> SavedReport {
    SavedReport {
        from: from.to_string(),
        to: to.to_string(),
        sessions: sessions
            .iter()
            .map(|s| SavedSession {
                id: s.session_id.clone(),
                project: s.project.clone(),
                project_decoded: decode_project_path(&s.project),
                date: s.modified.format("%Y-%m-%d %H:%M UTC").to_string(),
                date_day: s.modified.format("%Y-%m-%d").to_string(),
                message_count: s.message_count,
                is_agent: s.is_agent,
                summary: summaries.get(&s.session_id).cloned().unwrap_or_default(),
            })
            .collect(),
    }
}

fn generate_html_report(saved: &SavedReport) -> String {
    let from = &saved.from;
    let to = &saved.to;
    let total_messages: usize = saved.sessions.iter().map(|s| s.message_count).sum();

    // Activity by day — fill every date in range so there are no gaps
    let mut by_day: BTreeMap<String, usize> = BTreeMap::new();
    if let (Ok(from_date), Ok(to_date)) = (
        NaiveDate::parse_from_str(from, "%Y-%m-%d"),
        NaiveDate::parse_from_str(to, "%Y-%m-%d"),
    ) {
        let num_days = (to_date - from_date).num_days() + 1;
        for i in 0..num_days {
            let d = from_date + Duration::days(i);
            by_day.insert(d.format("%Y-%m-%d").to_string(), 0);
        }
    }
    for session in &saved.sessions {
        *by_day.entry(session.date_day.clone()).or_default() += 1;
    }

    // By project: (session_count, message_count)
    let mut by_project: HashMap<String, (usize, usize)> = HashMap::new();
    for session in &saved.sessions {
        let e = by_project.entry(session.project.clone()).or_default();
        e.0 += 1;
        e.1 += session.message_count;
    }
    let mut project_list: Vec<_> = by_project.iter().collect();
    project_list.sort_by(|a, b| b.1.0.cmp(&a.1.0));

    // Build sessions JSON
    let sessions_json: Vec<serde_json::Value> = saved
        .sessions
        .iter()
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "project": s.project,
                "project_decoded": s.project_decoded,
                "date": s.date,
                "message_count": s.message_count,
                "is_agent": s.is_agent,
                "summary": s.summary
            })
        })
        .collect();

    let json_data = serde_json::json!({
        "period": { "from": from, "to": to },
        "stats": {
            "total_sessions": saved.sessions.len(),
            "total_messages": total_messages,
            "total_projects": by_project.len()
        },
        "activity": {
            "labels": by_day.keys().collect::<Vec<_>>(),
            "data": by_day.values().collect::<Vec<_>>()
        },
        "projects": {
            "labels": project_list.iter().map(|(k, _)| decode_project_path(k)).collect::<Vec<_>>(),
            "counts": project_list.iter().map(|(_, v)| v.0).collect::<Vec<_>>(),
            "messages": project_list.iter().map(|(_, v)| v.1).collect::<Vec<_>>()
        },
        "sessions": sessions_json
    });

    // Escape </script> to prevent XSS when embedding in a script tag
    let json_str = serde_json::to_string(&json_data)
        .unwrap()
        .replace("</", "<\\/");

    // Dynamic chart height: at least 200px, 32px per project entry
    let projects_chart_height = std::cmp::max(200, project_list.len() * 32);

    HTML_TEMPLATE
        .replace("__DATA_JSON__", &json_str)
        .replace("__FROM__", from)
        .replace("__TO__", to)
        .replace("__PROJECTS_CHART_HEIGHT__", &projects_chart_height.to_string())
}

const HTML_TEMPLATE: &str = r####"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Claude Code Sessions &mdash; __FROM__ to __TO__</title>
  <script src="https://cdn.jsdelivr.net/npm/chart.js@4.4.0/dist/chart.umd.min.js"></script>
  <style>
    :root {
      --bg: #0d1117;
      --surface: #161b22;
      --border: #21262d;
      --accent: #7c3aed;
      --accent-dim: rgba(124, 58, 237, 0.12);
      --accent-light: #a78bfa;
      --text: #e6edf3;
      --muted: #7d8590;
      --blue: #58a6ff;
    }
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body {
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      background: var(--bg);
      color: var(--text);
      min-height: 100vh;
      font-size: 14px;
      line-height: 1.5;
    }
    .container { max-width: 1100px; margin: 0 auto; padding: 2rem 1.5rem; }

    /* Header */
    .header { margin-bottom: 2rem; padding-bottom: 1.5rem; border-bottom: 1px solid var(--border); }
    .header h1 { font-size: 1.375rem; font-weight: 600; letter-spacing: -0.01em; }
    .period { color: var(--muted); font-size: 0.875rem; margin-top: 0.25rem; }

    /* Stats */
    .stats { display: grid; grid-template-columns: repeat(3, 1fr); gap: 1rem; margin-bottom: 1.5rem; }
    .stat { background: var(--surface); border: 1px solid var(--border); border-radius: 8px; padding: 1.25rem 1.5rem; }
    .stat-value { font-size: 2rem; font-weight: 700; line-height: 1; letter-spacing: -0.02em; }
    .stat-label { color: var(--muted); font-size: 0.8125rem; margin-top: 0.375rem; }

    /* Charts */
    .charts { display: grid; grid-template-columns: 3fr 2fr; gap: 1rem; margin-bottom: 2rem; align-items: start; }
    .chart-card { background: var(--surface); border: 1px solid var(--border); border-radius: 8px; padding: 1.25rem; }
    .chart-label { font-size: 0.75rem; font-weight: 600; color: var(--muted); text-transform: uppercase; letter-spacing: 0.06em; margin-bottom: 1rem; }

    /* Section label */
    .section-label { font-size: 0.75rem; font-weight: 600; color: var(--muted); text-transform: uppercase; letter-spacing: 0.06em; margin-bottom: 0.75rem; }

    /* Session list cards */
    .session-list { display: flex; flex-direction: column; gap: 0.5rem; }
    .slc {
      background: var(--surface);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 0.875rem 1rem;
      cursor: pointer;
      transition: border-color 0.12s, background 0.12s;
    }
    .slc:hover { border-color: var(--accent-light); background: rgba(124,58,237,0.06); }
    .slc:focus { outline: 2px solid var(--accent-light); outline-offset: 2px; }
    .slc-top { display: flex; align-items: center; gap: 0.5rem; margin-bottom: 0.375rem; flex-wrap: wrap; }
    .project-tag {
      background: var(--accent-dim);
      color: var(--accent-light);
      padding: 1px 7px;
      border-radius: 4px;
      font-size: 0.75rem;
      font-weight: 500;
      white-space: nowrap;
    }
    .slc-date { color: var(--muted); font-size: 0.8125rem; }
    .slc-excerpt {
      font-size: 0.875rem;
      line-height: 1.6;
      color: var(--text);
      margin-bottom: 0.375rem;
      display: -webkit-box;
      -webkit-line-clamp: 2;
      -webkit-box-orient: vertical;
      overflow: hidden;
    }
    .slc-excerpt.dim { color: var(--muted); font-style: italic; }
    .slc-bottom { display: flex; align-items: center; justify-content: space-between; }
    .slc-msgs { font-size: 0.8125rem; color: var(--muted); }
    .slc-arrow { color: var(--muted); }
    .slc:hover .slc-arrow { color: var(--accent-light); }

    /* Pagination */
    .pagination { display: flex; align-items: center; gap: 1rem; margin-top: 1rem; justify-content: center; }
    .pg-btn {
      background: var(--surface);
      border: 1px solid var(--border);
      color: var(--text);
      padding: 0.375rem 0.875rem;
      border-radius: 6px;
      cursor: pointer;
      font-size: 0.875rem;
    }
    .pg-btn:hover:not(:disabled) { border-color: var(--accent-light); color: var(--accent-light); }
    .pg-btn:disabled { opacity: 0.35; cursor: not-allowed; }
    .pg-info { color: var(--muted); font-size: 0.875rem; }

    /* Badge */
    .badge { background: rgba(167,139,250,0.15); color: var(--accent-light); padding: 1px 6px; border-radius: 4px; font-size: 0.6875rem; font-weight: 500; }

    /* Session detail page */
    #session-view { display: none; }

    .nav-bar {
      display: flex;
      align-items: center;
      justify-content: space-between;
      margin-bottom: 2rem;
      padding-bottom: 1.25rem;
      border-bottom: 1px solid var(--border);
      gap: 1rem;
      flex-wrap: wrap;
    }
    .nav-btn {
      background: var(--surface);
      border: 1px solid var(--border);
      color: var(--text);
      padding: 0.375rem 0.875rem;
      border-radius: 6px;
      cursor: pointer;
      font-size: 0.875rem;
      white-space: nowrap;
    }
    .nav-btn:hover:not(:disabled) { border-color: var(--accent-light); color: var(--accent-light); }
    .nav-btn:disabled { opacity: 0.35; cursor: not-allowed; }
    .session-nav { display: flex; align-items: center; gap: 0.5rem; }
    .nav-pos { color: var(--muted); font-size: 0.8125rem; padding: 0 0.25rem; white-space: nowrap; }

    .session-detail { max-width: 800px; }
    .sdh-project { font-size: 0.8125rem; color: var(--muted); margin-bottom: 0.25rem; }
    .sdh-project .prefix { opacity: 0.7; }
    .sdh-date { font-size: 1.375rem; font-weight: 600; letter-spacing: -0.01em; margin-bottom: 0.75rem; }
    .sdh-meta { display: flex; align-items: center; gap: 0.5rem; font-size: 0.8125rem; color: var(--muted); margin-bottom: 2rem; flex-wrap: wrap; }
    .sdh-sep { opacity: 0.35; }
    .sdh-id { font-family: ui-monospace, "SFMono-Regular", monospace; font-size: 0.75rem; opacity: 0.7; }
    .sdh-summary { line-height: 1.85; font-size: 0.9375rem; color: var(--text); }
    .no-summary { color: var(--muted); font-style: italic; }

    @media (max-width: 700px) {
      .charts { grid-template-columns: 1fr; }
      .stats { grid-template-columns: 1fr; }
    }
  </style>
</head>
<body>
<div class="container">

  <!-- Overview page -->
  <div id="overview">
    <header class="header">
      <h1>Claude Code Sessions</h1>
      <p class="period">__FROM__ &mdash; __TO__</p>
    </header>

    <div class="stats" id="stats"></div>

    <div class="charts">
      <div class="chart-card">
        <div class="chart-label">Activity</div>
        <canvas id="activityChart" height="110"></canvas>
      </div>
      <div class="chart-card">
        <div class="chart-label">By Project</div>
        <canvas id="projectsChart" height="__PROJECTS_CHART_HEIGHT__"></canvas>
      </div>
    </div>

    <p class="section-label" id="sessions-label"></p>
    <div class="session-list" id="session-list"></div>
    <div class="pagination" id="pagination"></div>
  </div>

  <!-- Session detail page -->
  <div id="session-view"></div>

</div>
<script>
const DATA = __DATA_JSON__;
const PAGE_SIZE = 15;
let currentPage = 0;
let chartsInitialized = false;

// Newest-first for the paginated list; keep DATA.sessions order for prev/next
const SESSIONS = [...DATA.sessions].reverse();

function navigate(hash) {
  window.location.hash = hash ? '#' + hash : '';
}

function router() {
  const hash = window.location.hash.slice(1);
  if (hash.startsWith('session/')) {
    showSession(decodeURIComponent(hash.slice('session/'.length)));
  } else {
    showOverview();
  }
}

// ── Overview ────────────────────────────────────────────────────────────────

function showOverview() {
  document.getElementById('overview').style.display = '';
  document.getElementById('session-view').style.display = 'none';
  if (!chartsInitialized) {
    initStats();
    initCharts();
    chartsInitialized = true;
  }
  renderSessionList();
}

function initStats() {
  const el = document.getElementById('stats');
  [
    { value: DATA.stats.total_sessions, label: 'Sessions' },
    { value: DATA.stats.total_projects, label: 'Projects' },
    { value: DATA.stats.total_messages, label: 'Messages' },
  ].forEach(s => {
    const d = document.createElement('div');
    d.className = 'stat';
    const v = document.createElement('div'); v.className = 'stat-value'; v.textContent = s.value;
    const l = document.createElement('div'); l.className = 'stat-label'; l.textContent = s.label;
    d.appendChild(v); d.appendChild(l);
    el.appendChild(d);
  });
}

function initCharts() {
  Chart.defaults.color = '#7d8590';
  Chart.defaults.borderColor = 'rgba(33,38,45,0.8)';

  new Chart(document.getElementById('activityChart'), {
    type: 'bar',
    data: {
      labels: DATA.activity.labels,
      datasets: [{ data: DATA.activity.data, backgroundColor: 'rgba(124,58,237,0.5)', borderColor: 'rgba(167,139,250,0.75)', borderWidth: 1, borderRadius: 3 }]
    },
    options: {
      responsive: true,
      plugins: { legend: { display: false } },
      scales: {
        x: { grid: { color: 'rgba(33,38,45,0.8)' }, ticks: { maxTicksLimit: 10, color: '#7d8590' } },
        y: { grid: { color: 'rgba(33,38,45,0.8)' }, ticks: { stepSize: 1, color: '#7d8590' }, beginAtZero: true }
      }
    }
  });

  new Chart(document.getElementById('projectsChart'), {
    type: 'bar',
    data: {
      labels: DATA.projects.labels,
      datasets: [{ data: DATA.projects.counts, backgroundColor: 'rgba(88,166,255,0.5)', borderColor: 'rgba(88,166,255,0.75)', borderWidth: 1, borderRadius: 3 }]
    },
    options: {
      indexAxis: 'y',
      responsive: true,
      plugins: { legend: { display: false } },
      scales: {
        x: { grid: { color: 'rgba(33,38,45,0.8)' }, ticks: { stepSize: 1, color: '#7d8590' }, beginAtZero: true },
        y: { grid: { color: 'rgba(33,38,45,0.8)' }, ticks: { color: '#7d8590' } }
      }
    }
  });
}

function renderSessionList() {
  const total = SESSIONS.length;
  const totalPages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  currentPage = Math.max(0, Math.min(currentPage, totalPages - 1));
  const start = currentPage * PAGE_SIZE;
  const pageItems = SESSIONS.slice(start, start + PAGE_SIZE);

  document.getElementById('sessions-label').textContent =
    'Sessions' + (totalPages > 1 ? ' — page ' + (currentPage + 1) + ' of ' + totalPages : '');

  const listEl = document.getElementById('session-list');
  listEl.innerHTML = '';

  pageItems.forEach(s => {
    const parts = s.project_decoded.split('/').filter(Boolean);
    const projectName = parts[parts.length - 1] || s.project_decoded;
    const excerpt = s.summary ? s.summary.slice(0, 200) + (s.summary.length > 200 ? '…' : '') : '';

    const card = document.createElement('div');
    card.className = 'slc';
    card.setAttribute('tabindex', '0');
    card.setAttribute('role', 'button');

    const top = document.createElement('div'); top.className = 'slc-top';
    const tag = document.createElement('span'); tag.className = 'project-tag'; tag.textContent = projectName;
    const date = document.createElement('span'); date.className = 'slc-date'; date.textContent = s.date;
    top.appendChild(tag); top.appendChild(date);
    if (s.is_agent) { const b = document.createElement('span'); b.className = 'badge'; b.textContent = 'agent'; top.appendChild(b); }
    card.appendChild(top);

    const ex = document.createElement('p');
    ex.className = 'slc-excerpt' + (excerpt ? '' : ' dim');
    ex.textContent = excerpt || 'No summary available.';
    card.appendChild(ex);

    const bot = document.createElement('div'); bot.className = 'slc-bottom';
    const msgs = document.createElement('span'); msgs.className = 'slc-msgs'; msgs.textContent = s.message_count + ' messages';
    const arrow = document.createElement('span'); arrow.className = 'slc-arrow'; arrow.textContent = '→';
    bot.appendChild(msgs); bot.appendChild(arrow);
    card.appendChild(bot);

    const id = s.id;
    card.addEventListener('click', () => navigate('session/' + encodeURIComponent(id)));
    card.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); navigate('session/' + encodeURIComponent(id)); } });
    listEl.appendChild(card);
  });

  const pgEl = document.getElementById('pagination');
  pgEl.innerHTML = '';
  if (totalPages > 1) {
    const prev = mkBtn('← Previous', currentPage === 0, () => { currentPage--; renderSessionList(); document.getElementById('session-list').scrollIntoView({ behavior: 'smooth', block: 'start' }); });
    const info = document.createElement('span'); info.className = 'pg-info'; info.textContent = (currentPage + 1) + ' / ' + totalPages;
    const next = mkBtn('Next →', currentPage >= totalPages - 1, () => { currentPage++; renderSessionList(); document.getElementById('session-list').scrollIntoView({ behavior: 'smooth', block: 'start' }); });
    pgEl.appendChild(prev); pgEl.appendChild(info); pgEl.appendChild(next);
  }
}

function mkBtn(label, disabled, onClick) {
  const b = document.createElement('button');
  b.className = 'pg-btn'; b.textContent = label; b.disabled = disabled;
  if (!disabled) b.addEventListener('click', onClick);
  return b;
}

// ── Session detail ───────────────────────────────────────────────────────────

function showSession(id) {
  document.getElementById('overview').style.display = 'none';
  const sv = document.getElementById('session-view');
  sv.style.display = 'block'; sv.innerHTML = '';

  const session = DATA.sessions.find(s => s.id === id);
  if (!session) { navigate(''); return; }

  const idx = SESSIONS.findIndex(s => s.id === id);
  const prev = idx > 0 ? SESSIONS[idx - 1] : null;
  const next = idx < SESSIONS.length - 1 ? SESSIONS[idx + 1] : null;

  // Nav bar
  const navBar = document.createElement('div'); navBar.className = 'nav-bar';

  const backBtn = document.createElement('button');
  backBtn.className = 'nav-btn'; backBtn.textContent = '← Overview';
  backBtn.addEventListener('click', () => navigate(''));
  navBar.appendChild(backBtn);

  const sessionNav = document.createElement('div'); sessionNav.className = 'session-nav';
  const prevBtn = document.createElement('button'); prevBtn.className = 'nav-btn'; prevBtn.textContent = '← Prev'; prevBtn.disabled = !prev;
  if (prev) prevBtn.addEventListener('click', () => navigate('session/' + encodeURIComponent(prev.id)));
  const navPos = document.createElement('span'); navPos.className = 'nav-pos'; navPos.textContent = (idx + 1) + ' / ' + SESSIONS.length;
  const nextBtn = document.createElement('button'); nextBtn.className = 'nav-btn'; nextBtn.textContent = 'Next →'; nextBtn.disabled = !next;
  if (next) nextBtn.addEventListener('click', () => navigate('session/' + encodeURIComponent(next.id)));
  sessionNav.appendChild(prevBtn); sessionNav.appendChild(navPos); sessionNav.appendChild(nextBtn);
  navBar.appendChild(sessionNav);
  sv.appendChild(navBar);

  // Detail
  const detail = document.createElement('div'); detail.className = 'session-detail';

  const parts = session.project_decoded.split('/').filter(Boolean);
  const name = parts[parts.length - 1] || session.project_decoded;
  const prefix = parts.slice(0, -1).join('/');

  const proj = document.createElement('div'); proj.className = 'sdh-project';
  if (prefix) { const ps = document.createElement('span'); ps.className = 'prefix'; ps.textContent = prefix + '/'; proj.appendChild(ps); }
  proj.appendChild(document.createTextNode(name));
  detail.appendChild(proj);

  const dateEl = document.createElement('div'); dateEl.className = 'sdh-date'; dateEl.textContent = session.date;
  detail.appendChild(dateEl);

  const meta = document.createElement('div'); meta.className = 'sdh-meta';
  meta.appendChild(document.createTextNode(session.message_count + ' messages'));
  const sep = document.createElement('span'); sep.className = 'sdh-sep'; sep.textContent = '·'; meta.appendChild(sep);
  const idSpan = document.createElement('span'); idSpan.className = 'sdh-id'; idSpan.textContent = session.id.slice(0, 16) + '…'; meta.appendChild(idSpan);
  if (session.is_agent) { const b = document.createElement('span'); b.className = 'badge'; b.textContent = 'agent'; meta.appendChild(b); }
  detail.appendChild(meta);

  const summaryP = document.createElement('p');
  summaryP.className = session.summary ? 'sdh-summary' : 'no-summary';
  summaryP.textContent = session.summary || 'No summary available.';
  detail.appendChild(summaryP);

  sv.appendChild(detail);
  window.scrollTo({ top: 0, behavior: 'instant' });
}

// ── Init ─────────────────────────────────────────────────────────────────────
window.addEventListener('hashchange', router);
router();
</script>
</body>
</html>
"####;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // --from-json: regenerate HTML from a saved report, no API calls needed
    if let Some(json_path) = &cli.from_json {
        let json = fs::read_to_string(json_path)
            .map_err(|e| format!("Could not read {}: {}", json_path.display(), e))?;
        let saved: SavedReport = serde_json::from_str(&json)
            .map_err(|e| format!("Could not parse {}: {}", json_path.display(), e))?;
        let html = generate_html_report(&saved);
        fs::write(&cli.output, &html)?;
        eprintln!("HTML report written to {}", cli.output.display());
        if !cli.no_open {
            open_in_browser(&cli.output);
        }
        return Ok(());
    }

    let from = cli.from.as_deref().unwrap_or_else(|| {
        eprintln!("Error: --from is required (or use --from-json to regenerate from a saved report).");
        std::process::exit(1);
    });
    let to = cli.to.as_deref().unwrap_or_else(|| {
        eprintln!("Error: --to is required (or use --from-json to regenerate from a saved report).");
        std::process::exit(1);
    });

    let api_key = std::env::var("ANTHROPIC_API_KEY").ok();

    if api_key.is_none() && !cli.dry_run {
        eprintln!("Error: ANTHROPIC_API_KEY not set. Use --dry-run to list sessions without summarizing.");
        std::process::exit(1);
    }

    let from_date = NaiveDate::parse_from_str(from, "%Y-%m-%d")
        .expect("Invalid --from date. Use YYYY-MM-DD.");
    let to_date = NaiveDate::parse_from_str(to, "%Y-%m-%d")
        .expect("Invalid --to date. Use YYYY-MM-DD.");

    let from_dt = Utc.from_utc_datetime(&from_date.and_hms_opt(0, 0, 0).unwrap());
    let to_dt = Utc.from_utc_datetime(&to_date.and_hms_opt(23, 59, 59).unwrap());

    let projects_dir = cli.projects_dir.unwrap_or_else(|| {
        let home = dirs::home_dir().expect("Could not determine home directory");
        home.join(".claude").join("projects")
    });

    if !projects_dir.exists() {
        eprintln!("Projects directory not found: {}", projects_dir.display());
        eprintln!("Specify --projects-dir or ensure Claude Code has been used on this machine.");
        std::process::exit(1);
    }

    eprintln!("Scanning {} ...", projects_dir.display());

    let sessions = discover_sessions(
        &projects_dir,
        from_dt,
        to_dt,
        &cli.project_filter,
        cli.include_agents,
    );

    eprintln!("Found {} session(s) in range {} to {}", sessions.len(), from, to);

    if sessions.is_empty() {
        eprintln!("No sessions found. Check your date range and projects directory.");
        return Ok(());
    }

    if cli.dry_run {
        eprintln!("\n--- Dry Run: Matching Sessions ---\n");
        for s in &sessions {
            let decoded = decode_project_path(&s.project);
            let agent = if s.is_agent { " [agent]" } else { "" };
            eprintln!(
                "  {} | {} | {} msgs{} | {}",
                s.modified.format("%Y-%m-%d %H:%M"),
                decoded,
                s.message_count,
                agent,
                if s.excerpt.is_empty() { "(no preview)" } else { &s.excerpt[..s.excerpt.len().min(80)] }
            );
        }
        return Ok(());
    }

    let api_key = api_key.unwrap();
    let client = reqwest::Client::new();
    let mut summaries: HashMap<String, String> = HashMap::new();

    let pb = ProgressBar::new(sessions.len() as u64);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{bar:40.cyan/blue}] {pos}/{len} sessions ({eta})"
        )
        .unwrap()
        .progress_chars("█▓░"),
    );

    let max_chars = cli.max_context_tokens * 4;
    let concurrency = cli.concurrency;
    let max_summary_tokens = cli.max_summary_tokens;

    let results: Vec<(String, Result<String, String>)> = stream::iter(sessions.iter())
        .map(|session| {
            let client = client.clone();
            let api_key = api_key.clone();
            let model = cli.model.clone();
            let session = session.clone();
            let pb = pb.clone();
            async move {
                let conversation = extract_conversation_for_summary(&session.path, max_chars);
                if conversation.is_empty() {
                    pb.inc(1);
                    return (session.session_id, Ok(String::new()));
                }
                let result = summarize_session(
                    &client,
                    &api_key,
                    &model,
                    &session,
                    &conversation,
                    max_summary_tokens,
                )
                .await;
                pb.inc(1);
                (session.session_id, result)
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    pb.finish_with_message("Done");

    for (session_id, result) in results {
        match result {
            Ok(summary) if summary.is_empty() => {}
            Ok(summary) => {
                summaries.insert(session_id, summary);
            }
            Err(e) => {
                eprintln!("\nWarning: Failed to summarize {}: {}", session_id, e);
                summaries.insert(session_id, format!("_Error generating summary: {}_", e));
            }
        }
    }

    let saved = build_saved_report(&sessions, &summaries, from, to);

    let json_path = cli.output.with_extension("json");
    fs::write(&json_path, serde_json::to_string_pretty(&saved)?)?;
    eprintln!("Data saved to {}", json_path.display());

    let html = generate_html_report(&saved);
    fs::write(&cli.output, &html)?;
    eprintln!("HTML report written to {}", cli.output.display());

    if !cli.no_open {
        open_in_browser(&cli.output);
    }

    Ok(())
}

fn open_in_browser(path: &PathBuf) {
    let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
    if let Err(e) = std::process::Command::new("xdg-open")
        .arg(abs.as_os_str())
        .spawn()
    {
        eprintln!("Could not open browser: {}", e);
    }
}
