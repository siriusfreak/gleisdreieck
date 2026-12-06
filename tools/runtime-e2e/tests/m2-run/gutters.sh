#!/usr/bin/env bash
# gutters.sh <port> <ws> <rel>...: doc_open + plugin_language_visuals gutter actions for each file.
set -euo pipefail
port="$1"; ws="$2"; shift 2
for rel in "$@"; do
  doc=$(curl -fsS -X POST -H 'content-type: application/json' --data-binary "{\"cmd\":\"doc_open\",\"args\":{\"path\":\"$ws/$rel\"}}" "http://127.0.0.1:$port/invoke")
  id=$(printf '%s' "$doc" | python3 -c 'import json,sys; d=json.load(sys.stdin)["data"]; print(d["id"])')
  lang=$(printf '%s' "$doc" | python3 -c 'import json,sys; d=json.load(sys.stdin)["data"]; print(d.get("language"))')
  echo "== $rel (doc $id, language $lang)"
  curl -fsS -X POST -H 'content-type: application/json' --data-binary "{\"cmd\":\"plugin_language_visuals\",\"args\":{\"doc\":$id}}" "http://127.0.0.1:$port/invoke" |
    python3 -c '
import json,sys
d=json.load(sys.stdin)
if not d.get("ok"): print("  ERROR", d); sys.exit()
for pid,a in d["data"].get("gutterActions",[]):
  print("  L%d" % (a["line"]+1), a.get("icon"), "|", a["tooltip"], "|", a["command"], a.get("argument"))'
done
