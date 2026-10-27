#!/usr/bin/env bash
# Orchestration helper: run one worker agent headlessly inside a git worktree.
#   scripts/agent.sh <builder|reviewer> <TASK-ID> <worktree-dir> <prompt-file> [session-id]
# Writes the JSON event stream to $LOGDIR/<task>-<role>.jsonl and the final
# text (the report) to $LOGDIR/<task>-<role>.report.md. Pass a session id to
# continue a previous conversation (e.g. send review feedback to the builder).
set -euo pipefail
role="$1"; task="$2"; wt="$3"; prompt_file="$4"; session="${5:-}"
LOGDIR="${LOGDIR:-/tmp/opencode/autosched-logs}"
MODEL="${MODEL:-openrouter/deepseek/deepseek-v4.1-flash}"
mkdir -p "$LOGDIR"
stamp="$(date +%H%M%S)"
log="$LOGDIR/$task-$role-$stamp.jsonl"
report="$LOGDIR/$task-$role-$stamp.report.md"
args=(run --format json --auto --agent "autosched-$role" -m "$MODEL" --title "$task $role")
[[ -n "$session" ]] && args+=(--session "$session")
cd "$wt"
opencode "${args[@]}" "$(cat "$prompt_file")" > "$log" 2> "$log.stderr" || echo "opencode exited with $?" >> "$log.stderr"
python3 - "$log" "$report" <<'PY'
import json, sys
log, out = sys.argv[1], sys.argv[2]
texts, sid = [], None
for line in open(log, encoding="utf-8", errors="replace"):
    try: ev = json.loads(line)
    except Exception: continue
    sid = ev.get("sessionID", sid)
    if ev.get("type") == "text":
        texts.append(ev["part"].get("text", ""))
body = texts[-1] if texts else "(no text output)"
open(out, "w").write(f"<!-- session: {sid} -->\n{body}\n")
print(f"session={sid}\nreport={out}")
PY
