# The same PostgreSQL as in compose.yml, as pg_dump must not be older than the server. What is added gets unpacked for the target
# and never run here, so this builds for amd64 and arm64 from either
FROM --platform=$BUILDPLATFORM postgres:18-alpine AS tools
ARG TARGETARCH
RUN case $TARGETARCH in arm64) arch=aarch64 ;; amd64) arch=x86_64 ;; esac \
    && apk add --no-cache --initdb --no-scripts --root /tools --arch $arch \
        --keys-dir /usr/share/apk/keys/$arch --repositories-file /etc/apk/repositories age sqlite

FROM postgres:18-alpine
COPY --from=tools /tools/usr/ /usr/
COPY backup.sh /usr/local/bin/backup
COPY restore.sh /usr/local/bin/restore
COPY nightly.sh /usr/local/bin/nightly
ENTRYPOINT []
CMD ["nightly"]
