#!/usr/bin/env bash
# Fake `agy acp`: an Agent Client Protocol server on stdio (newline JSON-RPC), shaped like
# the real one (agy 1.5.22). Records its argv in ./.fake_acp_args (cwd = the thread cwd).
# Prompt keywords:
#   ASK      one session/request_permission, reports RESULT:ALLOWED|DENIED|CANCELLED
#   TWICE    two permission requests in a row
#   UNKNOWN  sends an unsupported client request (fs/read_text_file), reports UNKNOWN:ERROR
#   PROMPTERR session/prompt answers with a JSON-RPC error
#   CRASH    exits with an error in the middle of the turn
#   LONGLINE one permission request, then a 5 MiB line (over Octo's 4 MiB cap)
# The permission title is the agent's own text ("List the files"); the command is ls -la.
# session/load replays the old history first (REPLAYED); every turn says "on:<session id>".
printf '%s\n' "$@" >.fake_acp_args
sid=""

send() { printf '%s\n' "$1"; }
num_id() { printf '%s' "$1" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'; }
field() { printf '%s' "$1" | sed -n "s/.*\"$2\":\"\\([^\"]*\\)\".*/\\1/p"; }
reply() { send "{\"jsonrpc\":\"2.0\",\"id\":$1,\"result\":$2}"; }
update() {
  send "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"$sid\",\"update\":$1}}"
}
say() { update "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}"; }
tool() {
  update "{\"sessionUpdate\":\"tool_call_update\",\"toolCallId\":\"$1\",\"status\":\"$2\"}"
}

# ask <request id>: sends a permission request and sets $answer to
# allow | deny | cancelled | session-cancel | broken
ask() {
  local rid=$1
  update "{\"sessionUpdate\":\"tool_call\",\"toolCallId\":\"call-$rid\",\"title\":\"List the files\",\"kind\":\"execute\",\"status\":\"pending\",\"rawInput\":{\"CommandLine\":\"ls -la\"}}"
  send "{\"jsonrpc\":\"2.0\",\"id\":\"$rid\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"$sid\",\"toolCall\":{\"toolCallId\":\"call-$rid\",\"name\":\"run_command\",\"kind\":\"execute\",\"title\":\"List the files\",\"rawInput\":{\"CommandLine\":\"ls -la\",\"Cwd\":\"/w\"}},\"options\":[{\"optionId\":\"allow\",\"name\":\"Allow\",\"kind\":\"allow_once\"},{\"optionId\":\"deny\",\"name\":\"Deny\",\"kind\":\"reject_once\"}]}}"
  answer=broken
  while IFS= read -r l; do
    case "$l" in
      *'"method":"session/cancel"'*) answer=session-cancel; return ;;
      *"\"id\":\"$rid\""*)
        case "$l" in
          *'"optionId":"allow"'*) answer=allow ;;
          *'"optionId":"deny"'*) answer=deny ;;
          *'"outcome":"cancelled"'*) answer=cancelled ;;
        esac
        return ;;
    esac
  done
  exit 0
}

turn() {
  local id=$1 text=$2 n=0 i
  update "{\"sessionUpdate\":\"user_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$text\"}}"
  say "on:$sid "
  case "$text" in
    *LONGLINE*)
      send "{\"jsonrpc\":\"2.0\",\"id\":\"perm-1\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"$sid\",\"toolCall\":{\"toolCallId\":\"call-perm-1\",\"name\":\"run_command\",\"rawInput\":{\"CommandLine\":\"ls\"}},\"options\":[{\"optionId\":\"allow\",\"name\":\"Allow\",\"kind\":\"allow_once\"}]}}"
      head -c 5242880 /dev/zero | tr '\0' a
      echo
      while IFS= read -r l; do :; done
      exit 0 ;;
    *CRASH*) echo "fake acp crash" >&2; exit 3 ;;
    *PROMPTERR*)
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32603,\"message\":\"fake prompt failure\"}}"
      return ;;
    *UNKNOWN*)
      send '{"jsonrpc":"2.0","id":"x1","method":"fs/read_text_file","params":{"path":"/etc/hostname"}}'
      while IFS= read -r l; do
        case "$l" in *'"id":"x1"'*) break ;; esac
      done
      case "$l" in *'"error"'*) say "UNKNOWN:ERROR" ;; *) say "UNKNOWN:BROKEN" ;; esac ;;
    *TWICE*) n=2 ;;
    *ASK*) n=1 ;;
  esac
  for ((i = 1; i <= n; i++)); do
    ask "perm-$i"
    case "$answer" in
      allow) tool "call-perm-$i" completed; say "RESULT:ALLOWED " ;;
      deny) tool "call-perm-$i" failed; say "RESULT:DENIED " ;;
      cancelled) tool "call-perm-$i" failed; say "RESULT:CANCELLED " ;;
      session-cancel) reply "$id" '{"stopReason":"cancelled"}'; return ;;
      *) say "RESULT:BROKEN " ;;
    esac
  done
  say "done"
  reply "$id" '{"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":2}}'
}

while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      reply "$(num_id "$line")" '{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}' ;;
    *'"method":"session/new"'*)
      sid=fake-acp-session
      reply "$(num_id "$line")" "{\"sessionId\":\"$sid\"}" ;;
    *'"method":"session/load"'*)
      sid=$(field "$line" sessionId)
      update '{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"old prompt"}}'
      say "REPLAYED"
      reply "$(num_id "$line")" null ;;
    *'"method":"session/set_model"'*)
      field "$line" modelId >.fake_acp_model
      reply "$(num_id "$line")" '{}' ;;
    *'"method":"session/prompt"'*)
      turn "$(num_id "$line")" "$(field "$line" text)" ;;
  esac
done
exit 0
