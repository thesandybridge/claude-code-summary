# claude-code-summary

Summarizes your Claude Code sessions over a date range and generates a self-contained HTML report with charts.

## Features

- Discovers all Claude Code session files in `~/.claude/projects`
- Summarizes each session using the Anthropic API (concurrently)
- Generates a self-contained HTML report with:
  - Activity over time (bar chart)
  - Sessions by project (horizontal bar chart)
  - Paginated session list with summary excerpts
  - Per-session detail pages with prev/next navigation
- Saves a `.json` data file alongside the HTML so you can regenerate without re-summarizing
- Opens the report in your browser automatically when done

## Install

```sh
cargo install --path .
```

Or run directly:

```sh
cargo run -- --from 2026-02-01 --to 2026-02-20
```

## Usage

```
claude-code-summary --from <YYYY-MM-DD> --to <YYYY-MM-DD> [OPTIONS]
```

### Options

| Flag | Default | Description |
|------|---------|-------------|
| `--from` | — | Start date (YYYY-MM-DD) |
| `--to` | — | End date inclusive (YYYY-MM-DD) |
| `--output` | `report.html` | Output path for the HTML report |
| `--from-json` | — | Regenerate HTML from a saved `.json` report (skips summarization) |
| `--model` | `claude-sonnet-4-20250514` | Anthropic model for summarization |
| `--concurrency` | `5` | Number of sessions to summarize in parallel |
| `--max-context-tokens` | `4000` | Max tokens of session context sent per summary request |
| `--max-summary-tokens` | `1024` | Max tokens for each summary response |
| `--projects-dir` | `~/.claude/projects` | Path to Claude Code projects directory |
| `--project-filter` | — | Only include sessions matching this project path substring |
| `--include-agents` | false | Include sub-agent sessions (`agent-*.jsonl`) |
| `--no-open` | false | Don't open the report in a browser when done |
| `--dry-run` | false | List matching sessions without summarizing |

### Examples

Summarize the last week:
```sh
claude-code-summary --from 2026-02-13 --to 2026-02-20
```

Filter to one project:
```sh
claude-code-summary --from 2026-02-01 --to 2026-02-20 --project-filter my-app
```

Regenerate the HTML from a previously saved report (no API calls):
```sh
claude-code-summary --from-json report.json --output report.html
```

Dry run to preview matching sessions:
```sh
claude-code-summary --from 2026-02-01 --to 2026-02-20 --dry-run
```

## Requirements

- Rust 1.75+
- `ANTHROPIC_API_KEY` environment variable set
- `xdg-open` for auto-opening the browser (standard on Linux)

## Output files

Each run produces two files (same base name as `--output`):

- `report.html` — self-contained HTML report (no external dependencies except Chart.js CDN)
- `report.json` — raw session data; use with `--from-json` to regenerate HTML instantly
