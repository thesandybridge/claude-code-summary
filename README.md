# claude-code-summary

Rust CLI that scans your local Claude Code session files, filters by date range, feeds each session's conversation through the Anthropic API for AI-generated summaries, and outputs a grouped Markdown report.

## Requirements

- Rust toolchain (1.75+)
- `ANTHROPIC_API_KEY` environment variable set
- Claude Code sessions in `~/.claude/projects/` (default location)

## Install

```bash
git clone <this-repo>
cd claude-code-summary
cargo install --path .
```

## Usage

```bash
# Summarize all sessions from the past week
claude-code-summary --from 2026-02-13 --to 2026-02-20

# Dry run — just list matching sessions without hitting the API
claude-code-summary --from 2026-02-01 --to 2026-02-20 --dry-run

# Filter to a specific project
claude-code-summary --from 2026-02-01 --to 2026-02-20 --project-filter my-project

# Include sub-agent sessions
claude-code-summary --from 2026-02-01 --to 2026-02-20 --include-agents

# Custom output path and model
claude-code-summary --from 2026-02-01 --to 2026-02-20 \
    --output weekly-report.md \
    --model claude-sonnet-4-5-20250514

# Custom projects directory (non-default location)
claude-code-summary --from 2026-02-01 --to 2026-02-20 \
    --projects-dir /path/to/.claude/projects
```

## Options

| Flag | Default | Description |
|------|---------|-------------|
| `--from` | required | Start date (YYYY-MM-DD) |
| `--to` | required | End date inclusive (YYYY-MM-DD) |
| `--output` | `report.md` | Output file path |
| `--model` | `claude-sonnet-4-5-20250514` | Model for summarization |
| `--projects-dir` | `~/.claude/projects` | Session storage path |
| `--project-filter` | none | Filter to projects matching substring |
| `--include-agents` | false | Include `agent-*.jsonl` sub-agent sessions |
| `--max-context-tokens` | 4000 | Approx tokens per session sent for summarization |
| `--max-summary-tokens` | 1024 | Max response tokens per summary |
| `--dry-run` | false | List matching sessions without API calls |

## Output

Generates a Markdown report grouped by project:

```markdown
# Claude Code Session Summary

**Period:** 2026-02-13 to 2026-02-20
**Total sessions:** 12

## /home/user/my-project

_4 session(s)_

### 2026-02-14 09:30 UTC — a1b2c3d4-...

Messages: 24

Implemented OAuth flow for the user authentication module. Modified
`src/auth/oauth.rs` and `src/routes/callback.rs`. Added token refresh
logic and integration tests. Feature is complete and passing CI.

---
```

## How it works

1. Globs `~/.claude/projects/*/*.jsonl` for session files
2. Filters by file modification time against the date range
3. Parses JSONL to extract user/assistant message pairs
4. Truncates conversation to `--max-context-tokens` worth of content
5. Sends each session's conversation to the Anthropic API with a summarization prompt
6. Groups results by project directory and writes the Markdown report

## Cost estimate

Each session summary is a single API call with ~4k input tokens and ~1k output tokens. At Sonnet pricing, roughly $0.02/session. A week of 50 sessions ≈ $1.

## Notes

- Session discovery uses file modification time (`mtime`), not timestamps from within the JSONL. This is good enough for most cases but can drift if files are touched after the fact.
- The `--project-filter` matches against the encoded project directory name (e.g., `-home-user-my-project`). Use partial matches.
- Sub-agent sessions (`agent-*.jsonl`) are excluded by default since they're often noisy internal tool calls. Pass `--include-agents` if you want the full picture.
