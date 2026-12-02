#!/bin/sh
# Fake provider CLI: replays recorded fixture lines. Prompt arrives on stdin.
# If the prompt contains SLOW, emit one line and then hang until killed; SLOWREPLY emits the
# rest after 20 s (a slow run that ends with a reply). `acp` runs the fake ACP server.
dir=$(dirname "$0")
[ "$1" = acp ] && exec "$dir/fake_agy_acp.sh" "$@"
case "$*" in *--verbose*) p=claude ;; *) p=antigravity ;; esac
case "$*" in *--resume*|*--conversation*) k=resume ;; *) k=new ;; esac
case "$*" in *--version*) echo "9.9.9 (fake)"; exit 0 ;; esac
prompt=$(cat)
case "$prompt" in
  *FAIL*) echo "fake failure" >&2; exit 3 ;;
  *SLOWREPLY*) head -n 1 "$dir/${p}_$k.jsonl"; sleep 20; tail -n +2 "$dir/${p}_$k.jsonl"; exit 0 ;;
  *SLOW*) head -n 1 "$dir/${p}_$k.jsonl"; exec sleep 30 ;;
esac
cat "$dir/${p}_$k.jsonl"
