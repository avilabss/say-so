#!/bin/sh
# At the start if there is none of today, and then each night at 3:00 UTC.
trap exit TERM
while :; do
    [ -e "/backups/$(date -u +%F).tar.age" ] || backup || echo "no backup this time"
    sleep $((86400 - ($(date +%s) - 3 * 3600) % 86400)) &
    wait $!
done
