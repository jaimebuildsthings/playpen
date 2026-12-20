#!/bin/sh
# Run the tests that need no container and report line coverage per crate.
# Needs cargo-llvm-cov. On Linux this includes the fence's own code, which is
# not built elsewhere.
#
#   ./coverage.sh               print the report
#   ./coverage.sh --badge FILE  also write the total as an SVG badge
set -eu
cd "$(dirname "$0")"

badge=
if [ "${1:-}" = --badge ]; then
  badge=${2:?"--badge needs a file name"}
fi

mkdir -p target
reports=target/coverage-totals
: > "$reports"

# crate NAME MANIFEST [WHICH TESTS...]
crate() {
  name=$1 manifest=$2
  shift 2
  cargo llvm-cov --locked --no-report --manifest-path "$manifest" "$@"
  # The report's last row: regions, functions and lines, each as count, missed, cover.
  cargo llvm-cov report --summary-only --manifest-path "$manifest" |
    awk -v name="$name" '$1 == "TOTAL" { print name, $8, $9 }' >> "$reports"
}

for manifest in Cargo.toml gateway/Cargo.toml file-fence/Cargo.toml; do
  cargo llvm-cov clean --workspace --manifest-path "$manifest"
done
crate pen Cargo.toml --bins --test cli --test launch
crate gateway gateway/Cargo.toml
crate file-fence file-fence/Cargo.toml

awk '
  function row(name, lines, missed) { printf "%-12s %6d %6d %6.1f%%\n", name, lines, missed, 100 * (lines - missed) / lines }
  BEGIN { printf "\n%-12s %6s %6s %7s\n", "crate", "lines", "missed", "cover" }
  { row($1, $2, $3); lines += $2; missed += $3 }
  END { if (NR != 3) exit 1; row("total", lines, missed) }
' "$reports"

if [ -n "$badge" ]; then
  awk '
    { lines += $2; missed += $3 }
    END {
      cover = int(100 * (lines - missed) / lines)
      color = cover >= 80 ? "#3fb950" : cover >= 60 ? "#d29922" : "#f85149"
      print "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"104\" height=\"20\" role=\"img\" aria-label=\"coverage: " cover "%\">"
      print "<rect width=\"104\" height=\"20\" rx=\"3\" fill=\"#555\"/>"
      print "<path d=\"M64 0h37a3 3 0 0 1 3 3v14a3 3 0 0 1-3 3H64z\" fill=\"" color "\"/>"
      print "<g fill=\"#fff\" font-family=\"Verdana,DejaVu Sans,sans-serif\" font-size=\"11\" text-anchor=\"middle\">"
      print "<text x=\"32\" y=\"14\">coverage</text><text x=\"84\" y=\"14\">" cover "%</text></g></svg>"
    }
  ' "$reports" > "$badge"
fi
