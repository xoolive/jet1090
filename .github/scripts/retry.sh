#!/usr/bin/env bash
# Retry transient release-download failures. Preserve the final command's status.
set -euo pipefail

for attempt in 1 2 3; do
    if "$@"; then
        exit 0
    else
        status=$?
    fi
    if [[ "$attempt" == 3 ]]; then
        exit "$status"
    fi
    delay=$((attempt * 10))
    echo "Attempt $attempt failed (exit $status); retrying in ${delay}s" >&2
    sleep "$delay"
done
