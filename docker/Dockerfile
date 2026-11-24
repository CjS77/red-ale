# The container image published with each release (.github/workflows/release.yml, job `image`). It packages the static
# musl binaries the release has already built; it compiles nothing, so `docker build` needs a context the workflow
# prepares:
#
#   <context>/linux/amd64/red-ale
#   <context>/linux/arm64/red-ale
#   <context>/LICENSE
#
# The base is distroless `static` (nonroot variant): no shell or package manager, but it carries what red-ale reads
# from the system: tzdata, so `TZ=Europe/London` works as it does on a host (crates/red-ale-service/src/zone.rs), CA
# certificates for online quotes, a writable /tmp, and the non-root user 65532 with its home. Pinned by digest; a
# change of base is a deliberate edit here.

FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab

ARG TARGETOS
ARG TARGETARCH

COPY --chmod=0755 ${TARGETOS}/${TARGETARCH}/red-ale /usr/local/bin/red-ale
# GPL-3.0: the licence travels with the binary.
COPY LICENSE /usr/share/doc/red-ale/LICENSE

# red-ale refuses to start without a home for its default Configuration file. Docker derives HOME from /etc/passwd,
# which has no entry for a `--user` given on the command line; setting it here keeps a bare `docker run <image> mcp`
# working for any user. Callers that keep their settings beside their books mount a folder and pass
# `--config /data/red-ale.json` before the command.
ENV HOME=/home/nonroot
USER 65532:65532

ENTRYPOINT ["/usr/local/bin/red-ale"]
CMD ["--help"]
