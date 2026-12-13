# Read a JSON value per line from a file or stdin. Rank services by total latency.
set -e
if [ "$#" -gt 1 ]; then
    echo 'Usage: jsh request-summary.jsh [FILE]' >&2
    exit 2
fi
from-ndjson --strict "${1:--}" \
    | summarize --by service count sum ms avg ms max ms stddev ms \
    | sort-by -r sum_ms \
    | take 5 \
    | to-table
