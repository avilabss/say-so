#!/bin/sh
# Both databases and the symbols in one file that only the owner of BACKUP_KEY's other half can read.
set -eo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
file=/backups/$(date -u +%F).tar.age

# Waits up to 30 seconds while Say So writes, which takes it milliseconds
sqlite3 /data/say-so.db ".timeout 30000" ".backup $work/say-so.db"
pg_dump --format=custom postgres > "$work/glitchtip.dump"
cp -rp /data/symbols "$work"
tar -cz -C "$work" --exclude '.tmp*' . | age -r "$BACKUP_KEY" > "$file.part"
mv "$file.part" "$file"
echo "wrote $file, $(du -h "$file" | cut -f 1)"

# A week, for a machine that fetches them and was off. Reports are promised to be gone after 90 days, so not longer
find /backups -name '*.tar.age' -mtime +6 -delete
