#!/usr/bin/env bash
# Stemming precision probe: for words that stemming may merge with unrelated
# words, count top-10 results that do not contain the word family at all.
# Usage: tools/fts-lab/precision.sh <vault> [extra fts-lab args...]
set -euo pipefail
B=${FTS_LAB:-./target/release/fts-lab}
V=$1; shift
for pair in "university:universit" "organs:organ[^i]" "news:news" "relativity:relativit" "general:general" "policies:polic[iy]"; do
  q=${pair%%:*}; re=${pair#*:}
  printf "%-11s" "$q"
  for e in plain porter vaultdb tantivy; do
    paths=$("$B" search "$V" "$q" --engine "$e" "$@" 2>/dev/null | grep -E '^ +-?[0-9]' \
      | sed -E 's/^ +-?[0-9.]+  (.*\.md):[0-9]+-[0-9]+.*/\1/')
    n=$(printf "%s\n" "$paths" | grep -c . || true); bad=0
    while IFS= read -r p; do
      [ -z "$p" ] && continue
      grep -qiE "\b$re" "$V/$p" || bad=$((bad + 1))
    done <<< "$paths"
    printf "  %-8s %2d/%-2d off" "$e" "$bad" "$n"
  done
  echo
done
