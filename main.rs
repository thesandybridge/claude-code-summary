use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use clap::Parser;
use glob::glob;
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "claude-code-summary")]
#[command(about = "Summarize Claude Code sessions across agents for a date range")]
struct Cli {
    #[arg(long, help = "Start date (YYYY-MM-DD)")]
    from: String,

    #[arg(long, help = "End date inclusive (YYYY-MM-DD)")]
    to: String,

    #[arg(long, help = "Path to ~/.claude/projects (auto-detected if omitted)")]
    projects_dir: Option<PathBuf>,

    #[arg(long, default_value = "claude-sonnet-4-5-20250514", help = "Model for summarization")]
    model: String,

    #[arg(long, default_value = "report.md", help = "Output file path")]
    output: PathBuf,

    #[arg(long, default_value_t = 4000, help = "Max tokens per session to send for summarization")]
    max_context_tokens: usize,

    #[arg(long, default_value_t = 1024, help = "Max tokens for summary response")]
    max_summary_tokens: u32,

    #[arg(long, help = "Filter to sessions matching this project path substring")]
    project_filter: Option<String>,

    #[arg(long, help = "Include sub-agent sessions (agent-*.jsonl)")]
    include_agents: bool,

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

fn generate_report(
    sessions: &[SessionInfo],
    summaries: &HashMap<String, String>,
    from: &str,
    to: &str,
) -> String {
    let mut report = String::new();
    report.push_str(&format!("# Claude Code Session Summary\n\n"));
    report.push_str(&format!("**Period:** {} to {}\n\n", from, to));
    report.push_str(&format!("**Total sessions:** {}\n\n", sessions.len()));

    let mut by_project: HashMap<&str, Vec<&SessionInfo>> = HashMap::new();
    for session in sessions {
        by_project.entry(&session.project).or_default().push(session);
    }

    let mut projects: Vec<_> = by_project.keys().collect();
    projects.sort();

    for project in projects {
        let project_sessions = &by_project[project];
        let decoded = decode_project_path(project);

        report.push_str(&format!("## {}\n\n", decoded));
        report.push_str(&format!("_{} session(s)_\n\n", project_sessions.len()));

        for session in project_sessions {
            let date = session.modified.format("%Y-%m-%d %H:%M UTC");
            let agent_tag = if session.is_agent { " 🤖 (sub-agent)" } else { "" };

            report.push_str(&format!("### {} — {}{}\n\n", date, session.session_id, agent_tag));
            report.push_str(&format!("Messages: {}\n\n", session.message_count));

            if let Some(summary) = summaries.get(&session.session_id) {
                report.push_str(&format!("{}\n\n", summary));
            } else {
                report.push_str("_Summary unavailable._\n\n");
            }

            report.push_str("---\n\n");
        }
    }

    report
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    let api_key = std::env::var("ANTHROPIC_API_KEY").ok();

    if api_key.is_none() && !cli.dry_run {
        eprintln!("Error: ANTHROPIC_API_KEY not set. Use --dry-run to list sessions without summarizing.");
        std::process::exit(1);
    }

    let from_date = NaiveDate::parse_from_str(&cli.from, "%Y-%m-%d")
        .expect("Invalid --from date. Use YYYY-MM-DD.");
    let to_date = NaiveDate::parse_from_str(&cli.to, "%Y-%m-%d")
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

    eprintln!("Found {} session(s) in range {} to {}", sessions.len(), cli.from, cli.to);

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

    for session in &sessions {
        let conversation = extract_conversation_for_summary(&session.path, max_chars);

        if conversation.is_empty() {
            pb.inc(1);
            continue;
        }

        match summarize_session(
            &client,
            &api_key,
            &cli.model,
            session,
            &conversation,
            cli.max_summary_tokens,
        )
        .await
        {
            Ok(summary) => {
                summaries.insert(session.session_id.clone(), summary);
            }
            Err(e) => {
                eprintln!("\nWarning: Failed to summarize {}: {}", session.session_id, e);
                summaries.insert(
                    session.session_id.clone(),
                    format!("_Error generating summary: {}_", e),
                );
            }
        }

        pb.inc(1);
    }

    pb.finish_with_message("Done");

    let report = generate_report(&sessions, &summaries, &cli.from, &cli.to);
    fs::write(&cli.output, &report)?;

    eprintln!("\nReport written to {}", cli.output.display());

    Ok(())
}
