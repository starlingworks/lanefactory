#!/bin/sh
# A fake Codex CLI for the session tests; never contacts anything. `login` as the first
# argument exits 0 (logged in). Otherwise it plays `codex exec`, with the FAKE_* variables of
# fake-runtime.sh and these differences:
#   - the step's MCP server is the one of the `-c mcp_servers.lane.*` arguments
#   - there is no hook and no stop after an accepted result: every line of the script is
#     sent, "!" and "!!" lines alike
#   - without FAKE_STREAM it writes a thread.started and a turn.completed line
#   - FAKE_TORN ends stdout with half a turn.completed line
[ "$1" = login ] && exit 0

if [ -n "$FAKE_RECORD" ]; then
    for a in "$@"; do printf '%s\n' "$a"; done > "$FAKE_RECORD/args"
    env > "$FAKE_RECORD/env"
    pwd > "$FAKE_RECORD/cwd"
fi
[ -n "$FAKE_IGNORE_TERM" ] && trap '' TERM
if [ -n "$FAKE_CHILD" ]; then
    sleep 300 &
    echo $! > "$FAKE_CHILD"
fi
if [ -n "$FAKE_WAIT_FOR" ]; then
    while [ ! -e "$FAKE_WAIT_FOR" ]; do sleep 0.02; done
fi

# The value of the lane server's key $1 in the `-c` arguments that follow it, without its
# quotes (the test values hold no quotes or backslashes).
lane_val() {
    key="mcp_servers.lane.$1="
    shift
    while [ $# -gt 1 ]; do
        if [ "$1" = -c ]; then
            case "$2" in
                "$key"*)
                    val=${2#"$key"}
                    val=${val#\"}
                    printf '%s\n' "${val%\"}"
                    return
                    ;;
            esac
        fi
        shift
    done
}

step=$(lane_val env.LANEFACTORY_STEP "$@")
reviewer=$(lane_val env.LANEFACTORY_REVIEWER "$@")
if [ -z "$FAKE_MCP" ] && [ -n "$FAKE_MCP_DIR" ]; then
    if [ -n "$reviewer" ] && [ -f "$FAKE_MCP_DIR/$step.$reviewer" ]; then
        FAKE_MCP=$FAKE_MCP_DIR/$step.$reviewer
    elif [ -f "$FAKE_MCP_DIR/$step" ]; then
        FAKE_MCP=$FAKE_MCP_DIR/$step
    elif [ -f "$FAKE_MCP_DIR/default" ]; then
        FAKE_MCP=$FAKE_MCP_DIR/default
    fi
fi
if [ -n "$FAKE_STREAM_DIR" ]; then
    if [ -n "$reviewer" ] && [ -f "$FAKE_STREAM_DIR/$step.$reviewer" ]; then
        FAKE_STREAM=$FAKE_STREAM_DIR/$step.$reviewer
    elif [ -f "$FAKE_STREAM_DIR/$step" ]; then
        FAKE_STREAM=$FAKE_STREAM_DIR/$step
    fi
fi

if [ -n "$FAKE_MCP" ]; then
    out=${FAKE_MCP_OUT:-/dev/null}
    pipes=$(mktemp -d)
    mkfifo "$pipes/in" "$pipes/out"
    env LANEFACTORY_HOME="$(lane_val env.LANEFACTORY_HOME "$@")" \
        LANEFACTORY_BUILD="$(lane_val env.LANEFACTORY_BUILD "$@")" \
        LANEFACTORY_STEP="$step" \
        LANEFACTORY_TOKEN="$(lane_val env.LANEFACTORY_TOKEN "$@")" \
        LANEFACTORY_INSTRUCTIONS="$(lane_val env.LANEFACTORY_INSTRUCTIONS "$@")" \
        ${reviewer:+LANEFACTORY_REVIEWER="$reviewer"} \
        "$(lane_val command "$@")" mcp-server < "$pipes/in" > "$pipes/out" &
    server=$!
    exec 3> "$pipes/in" 4< "$pipes/out"
    head=
    while IFS= read -r req || [ -n "$req" ]; do
        case "$req" in
            '!'*)
                cmd=${req#!}
                FAKE_STEP=$step sh -c "${cmd#!}" < /dev/null >&2
                head=$(git rev-parse HEAD 2> /dev/null)
                continue
                ;;
        esac
        [ -n "$head" ] && req=$(printf '%s\n' "$req" | sed "s/@HEAD@/$head/g")
        printf '%s\n' "$req" >&3
        case "$req" in *'"id":'*) ;; *) continue ;; esac
        IFS= read -r resp <&4
        printf '%s\n' "$resp" >> "$out"
    done < "$FAKE_MCP"
    exec 3>&- 4<&-
    wait "$server"
    rm -rf "$pipes"
fi

if [ -n "$FAKE_STREAM" ]; then
    cat "$FAKE_STREAM"
else
    printf '%s\n' '{"type":"thread.started","thread_id":"0199a213-0000-7000-8000-000000000001"}' \
        '{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":50,"output_tokens":70,"reasoning_output_tokens":30}}'
fi
[ -n "$FAKE_TORN" ] && printf '%s' '{"type":"turn.completed","usage":{"input_tokens":'
[ -n "$FAKE_SLEEP" ] && sleep "$FAKE_SLEEP"
exit "${FAKE_EXIT:-0}"
