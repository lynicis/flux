#!/usr/bin/env bash
# Compare captured flux benchmark tables. Emits markdown. Never exits non-zero.
# Usage: bench-compare.sh <base1> <base2> <head1> <head2>
set -uo pipefail
B1="${1:?}" B2="${2:?}" H1="${3:?}" H2="${4:?}"

parse() {
  awk -F'|' '
    /^\|/ {
      l=$2; m=$3
      gsub(/^[ \t]+|[ \t]+$/, "", l); gsub(/^[ \t]+|[ \t]+$/, "", m)
      if (l == "" || l == "Command" || m ~ /^---/) next
      sub(/ *ms$/, "", m)
      if (m !~ /^[0-9.]+$/) next
      printf "%s\t%s\n", l, m
    }' "$1"
}

mean() {  # $1 $2 = two passes, $3 = row label -> mean of the two medians
  local a b
  a=$(parse "$1" | awk -F'\t' -v L="$3" '$1==L{print $2}')
  b=$(parse "$2" | awk -F'\t' -v L="$3" '$1==L{print $2}')
  awk -v a="${a:-}" -v b="${b:-}" 'BEGIN{ if (a==""||b=="") print ""; else printf "%.4f", (a+b)/2 }'
}

row() {  # $1=row $2=baseline row $3=A1 $4=A2 $5=B1 $6=B2
  local fa fb ma mb ra rb dr dm verdict
  fa=$(mean "$3" "$4" "$1"); fb=$(mean "$5" "$6" "$1")
  ma=$(mean "$3" "$4" "$2"); mb=$(mean "$5" "$6" "$2")
  if [ -z "$fa" ] || [ -z "$fb" ] || [ -z "$ma" ] || [ -z "$mb" ]; then
    printf '| `%s` | – | – | – | – | – | – | data missing |\n' "$1"; return
  fi
  ra=$(awk -v m="$ma" -v f="$fa" 'BEGIN{printf "%.2f", m/f}')
  rb=$(awk -v m="$mb" -v f="$fb" 'BEGIN{printf "%.2f", m/f}')
  dr=$(awk -v a="$ra" -v b="$rb" 'BEGIN{printf "%+.1f", (b/a-1)*100}')
  dm=$(awk -v a="$fa" -v b="$fb" 'BEGIN{printf "%+.1f", (b/a-1)*100}')
  verdict=$(awk -v dr="$dr" -v dm="$dm" 'BEGIN{ print (dr < -10 && dm > 10) ? "⚠️ possible regression" : "ok" }')
  printf '| `%s` | %sx | %sx | %s%% | %s ms | %s ms | %s%% | %s |\n' \
    "$1" "$ra" "$rb" "$dr" "$fa" "$fb" "$dm" "$verdict"
}

echo "| Row | base ratio | head ratio | Δ ratio | base median | head median | Δ median | verdict |"
echo "| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |"
for spec in \
  "flux get|flutter pub get" \
  "flux get (no .dart_tool)|flutter pub get (no .dart_tool)" \
  "flux get --offline|flutter pub get"; do
  r="${spec%%|*}"; b="${spec##*|}"
  row "$r" "$b" "$B1" "$B2" "$H1" "$H2"
done

echo
echo "**Noise floor (base pass 1 vs base pass 2 — same binary, same tree):**"
echo
echo "| Row | ratio p1 | ratio p2 | Δ ratio |"
echo "| --- | ---: | ---: | ---: |"
for spec in "flux get|flutter pub get" "flux get --offline|flutter pub get"; do
  r="${spec%%|*}"; b="${spec##*|}"
  f1=$(mean "$B1" "$B1" "$r"); m1=$(mean "$B1" "$B1" "$b")
  f2=$(mean "$B2" "$B2" "$r"); m2=$(mean "$B2" "$B2" "$b")
  if [ -z "$f1" ] || [ -z "$m1" ] || [ -z "$f2" ] || [ -z "$m2" ]; then
    printf '| `%s` | – | – | – |\n' "$r"; continue
  fi
  ra=$(awk -v m="$m1" -v f="$f1" 'BEGIN{printf "%.2f", m/f}')
  rb=$(awk -v m="$m2" -v f="$f2" 'BEGIN{printf "%.2f", m/f}')
  dr=$(awk -v a="$ra" -v b="$rb" 'BEGIN{printf "%+.1f", (b/a-1)*100}')
  printf '| `%s` | %sx | %sx | %s%% |\n' "$r" "$ra" "$rb" "$dr"
done
echo
echo "_A Δ ratio outside the noise floor on **both** the ratio and the raw median is worth investigating; a ratio-only move usually means the runner's disk got slower for \`flutter pub get\`._"
exit 0
