#!/bin/sh
# Fake provider CLI: replays recorded fixture lines. Prompt arrives on stdin.
# If the prompt contains SLOW, emit one line and then hang until killed; SLOWREPLY emits the
# rest after 20 s (a slow run that ends with a reply). `acp` runs the fake ACP server.
# PARTIAL emits the whole reply but never ends the turn and ignores SIGTERM.
# `/context` with --no-session-persistence replays the recorded /context reply after 0.3 s
# and counts itself in `.context_calls` of the working directory.
dir=$(dirname "$0")
[ "$1" = acp ] && exec "$dir/fake_agy_acp.sh" "$@"
case "$*" in *--verbose*) p=claude ;; *) p=antigravity ;; esac
case "$*" in *--resume*|*--conversation*) k=resume ;; *) k=new ;; esac
[ "$1" = models ] && { echo "Fetching available models..."; printf 'fake-model-high\tFake Model (High)\nfake-model-low\tFake Model (Low)\n'; exit 0; }
case "$*" in *--version*) echo "9.9.9 (fake)"; exit 0 ;; esac
prompt=$(cat)
case "$prompt:$*" in "/context:"*--no-session-persistence*) echo >> .context_calls; sleep 0.3; cat "$dir/claude_context.jsonl"; exit 0 ;; esac
case "$prompt" in
  *FAIL*) echo "fake failure" >&2; exit 3 ;;
  *PARTIAL*) trap '' TERM; grep -v '"type":"result"' "$dir/${p}_$k.jsonl"; while :; do sleep 1; done ;;
  *SLOWREPLY*) head -n 1 "$dir/${p}_$k.jsonl"; sleep 20; tail -n +2 "$dir/${p}_$k.jsonl"; exit 0 ;;
  *SLOW*) head -n 1 "$dir/${p}_$k.jsonl"; exec sleep 30 ;;
esac
cat "$dir/${p}_$k.jsonl"
