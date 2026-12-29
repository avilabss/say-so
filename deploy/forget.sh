#!/bin/sh
# Deletes one report, by the number that the app showed: ./forget.sh 5f0c...
# Copies of it are left in the backups until those are a week old.
set -eu
cd "$(dirname "$0")"
if ! echo "${1:-}" | grep -qxE '[0-9a-f]{32}'; then
    echo "usage: $0 <the report's number, 32 of 0-9 a-f>" >&2
    exit 1
fi
private=$(docker compose port say-so 8081)
answer=$(curl -s -o /dev/null -w '%{http_code}' -X DELETE "http://$private/reports/$1")
case $answer in
    204) echo "Say So: deleted" ;;
    404) echo "Say So: not there" ;;
    *) echo "Say So: failed ($answer)" >&2; exit 1 ;;
esac
# GlitchTip itself can only delete all reports of a problem at once
echo "GlitchTip: $(docker compose exec -T postgres psql -U postgres -c "delete from issue_events_issueevent where event_id = '$1'")"
