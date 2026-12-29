#!/bin/sh
# Both databases and the symbols in one file that only the owner of BACKUP_KEY's other half can read.
set -eo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
file=/backups/$(date -u +%F).tar.age

# Waits up to 30 seconds while Say So writes, which takes it milliseconds. Not `.backup`, which also copies what is left of deleted
# reports in unused parts of the file
sqlite3 /data/say-so.db ".timeout 30000" "vacuum into '$work/say-so.db'"
# What someone wanted deleted while it was still on its way to GlitchTip: forget.sh only waits for a moment. Failing at this is no
# reason to have no backup
deleted=$(sqlite3 /data/say-so.db ".timeout 30000" "select id from deleted")
if [ -n "$deleted" ]; then
    # By its input, as a command has room for a few thousand only
    printf '%s\n' 'create temp table deleted(id uuid);' 'copy deleted from stdin;' "$deleted" '\.' \
        'delete from issue_events_issueevent where event_id in (select id from deleted);' | psql -q -v ON_ERROR_STOP=1 \
        || echo "GlitchTip may still have reports that were to be deleted" >&2
fi
pg_dump --format=custom postgres > "$work/glitchtip.dump"
cp -rp /data/symbols "$work"
tar -cz -C "$work" --exclude '.tmp*' . | age -r "$BACKUP_KEY" > "$file.part"
mv "$file.part" "$file"
echo "wrote $file, $(du -h "$file" | cut -f 1)"

# A week, for a machine that fetches them and was off. Not longer, as they still have reports that were deleted since
find /backups -name '*.tar.age' -mtime +6 -delete
