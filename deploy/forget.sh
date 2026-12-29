#!/bin/sh
# Deletes one report, by the number that the app showed: ./forget.sh 5f0c...
# Backups made before still have it: those here for a week, those on another machine for as long as that one keeps them.
set -eu
cd "$(dirname "$0")"
# Apple's systems and GTK may break the number over two lines with a hyphen, and people may copy that
set -- "$(printf %s "${1:-}" | tr -d '[:space:]-')"
# The whole of it, as it becomes part of a command for the database. grep would look at each line alone
case $1 in *[!0123456789abcdef]*) set -- "" ;; esac
if [ ${#1} -ne 32 ]; then
    echo "usage: $0 <the report's number, 32 of 0-9 a-f>" >&2
    exit 1
fi
private=$(docker compose port say-so 8081)
answer=$(curl -s -o /dev/null -w '%{http_code}' -X DELETE "http://$private/reports/$1")
case $answer in
    204) echo "Say So: deleted" ;;
    404) echo "Say So: not there. If it arrives later, it won't be kept" ;;
    *) echo "Say So: failed ($answer)" >&2; exit 1 ;;
esac
# GlitchTip itself can only delete all reports of a problem at once. It takes a few seconds to write down what it just got. If it
# takes longer, the nightly backup deletes it
tries=8
while [ $tries -gt 0 ]; do
    deleted=$(docker compose exec -T postgres psql -U postgres -v ON_ERROR_STOP=1 -c \
        "delete from issue_events_issueevent where event_id = '$1'")
    if [ "$deleted" != "DELETE 0" ]; then echo "GlitchTip: deleted"; exit; fi
    sleep 2
    tries=$((tries - 1))
done
echo "GlitchTip: not there. Each night for a month, it is looked for again"
