#!/usr/bin/env bash
ij=$1; cd "$(dirname "$0")"
for f in [0-9]*.http; do
  [ "$f" = 14-lib.http ] && continue
  echo "=================== $f"; cat "$f"
  : >log.jsonl; rm -rf saved rep
  python3 ../tests/ijhttp/server.py 8765 log.jsonl & s=$!; sleep 1
  timeout 60 "$ij" "$f" --env ci --env-file http-client.env.json --report=rep >cli.txt 2>&1; echo "--- exit $?"
  cat cli.txt | head -80
  echo "--- requests"; grep -v /health log.jsonl
  echo "--- junit"; cat rep/*.xml 2>/dev/null
  echo "--- saved"; for x in saved/*; do [ -f "$x" ] && { echo "$x:"; cat "$x"; echo; }; done
  kill $s; wait $s 2>/dev/null
done
exit 0
