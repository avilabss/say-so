# Builds for amd64 and arm64 from either, without emulating the other
FROM --platform=$BUILDPLATFORM tonistiigi/xx:1.8.0 AS xx

FROM --platform=$BUILDPLATFORM rust:1-alpine AS build
RUN apk add --no-cache clang cmake lld make musl-dev
COPY --from=xx / /
ARG TARGETPLATFORM
RUN xx-apk add --no-cache musl-dev g++
WORKDIR /src
COPY . .
# The library that makes Swift's names readable is C++, and the build wouldn't find a compiler for the other processor
RUN export "CXX_$(xx-cargo --print-target-triple | tr - _)=xx-clang++" \
    && xx-cargo build --release --locked \
    && cp target/$(xx-cargo --print-target-triple)/release/say-so-server / \
    && xx-verify --static /say-so-server \
    && mkdir /data

FROM scratch
COPY --from=build /say-so-server /
# A new volume takes its owner from here. 65532 is the usual number for nobody in particular
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
# SQLite sorts long periods in a file, and nothing else in here can be written to
ENV SQLITE_TMPDIR=/data
ENV SAY_SO_DATA=/data SAY_SO_PUBLIC=0.0.0.0:8080 SAY_SO_PRIVATE=0.0.0.0:8081
ENTRYPOINT ["/say-so-server"]
