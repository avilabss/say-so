#!/bin/sh
# Reads a decrypted backup from its input. README.md says how to call it.
set -eo pipefail
if [ -e /data/say-so.db ]; then
    echo "There is a database already. Restore into an empty setup, or remove its volumes first." >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xz -C "$work"

pg_restore --dbname=postgres --no-owner --exit-on-error --single-transaction "$work/glitchtip.dump"
# With their times, which say when they were last needed
cp -rp "$work/symbols" /data/
cp "$work/say-so.db" /data/
# The user that Say So runs as
chown -R 65532:65532 /data
echo "restored"
