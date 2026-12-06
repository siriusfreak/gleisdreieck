#!/usr/bin/env bash
# host-call.sh <port> <command> [json-args]   → POST /invoke {cmd, args}; prints the JSON answer
# host-call.sh <port> GET <path>              → e.g. GET '/log?grep=gleisdreieck', GET '/events?since=0'
# host-call.sh <port> POST <path> [json]      → e.g. POST /resync, POST /wait '{"type":"diagnostics"}'
# host-call.sh <port> ASYNC <command> [json]   → {"ok":true,"pending":N}; the answer: GET '/result?id=N'
#                                                (plugin commands that open a prompt block until it is answered)
# Exit status 1 when the answer has "ok": false.
set -euo pipefail
[ $# -ge 2 ] || { echo "usage: host-call.sh <port> <command> [json-args] | GET <path> | POST <path> [json]" >&2; exit 2; }
port="$1"; shift
base="http://127.0.0.1:$port"
empty='{}'
case "$1" in
    GET) out="$(curl -fsS "$base$2")" ;;
    ASYNC)
        args="${3:-$empty}"
        out="$(curl -fsS -X POST -H 'content-type: application/json' --data-binary "{\"cmd\":\"$2\",\"args\":$args,\"async\":true}" "$base/invoke")"
        ;;
    POST) out="$(curl -fsS -X POST -H 'content-type: application/json' --data-binary "${3:-$empty}" "$base$2")" ;;
    *)
        args="${2:-$empty}"
        out="$(curl -fsS -X POST -H 'content-type: application/json' --data-binary "{\"cmd\":\"$1\",\"args\":$args}" "$base/invoke")"
        ;;
esac
printf '%s\n' "$out"
case "$out" in *'"ok":false'*) exit 1 ;; esac
