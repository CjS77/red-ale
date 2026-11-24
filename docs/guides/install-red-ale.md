<!-- SPDX-License-Identifier: GFDL-1.1-no-invariants-or-later -->
---
id: guide/install-red-ale
title: Install red-ale
summary: Install red-ale with the installer script, build it from source, or run the container image from GHCR, pinned by digest, with a folder of books mounted and the Configuration file kept in it.
related: guide/configure-red-ale, concept/configuration, concept/dates-and-time-zones, concept/books-and-files, method/book.open
---
red-ale is one program, `red-ale`, for Linux and macOS on x86_64 and aarch64. There are three ways to get it.

## The installer script

```
curl -fsSL https://github.com/CjS77/red-ale/releases/latest/download/install.sh | sh
```

The script downloads the release archive for your machine, checks its SHA-256, installs the binary at
`~/.local/bin/red-ale` and then runs `red-ale setup`, which registers red-ale's MCP server with the agent harnesses
it finds. `--no-setup` skips that last step.

## From source

You need Rust (rustup picks the toolchain), git and a C compiler such as gcc or clang. This installs to
`~/.cargo/bin`:

```
git clone https://github.com/CjS77/red-ale.git
cd red-ale
cargo install --path crates/red-ale
```

## The container image

Each release publishes an image for Linux, `linux/amd64` and `linux/arm64`, as `ghcr.io/cjs77/red-ale:<version>`.
Its release notes give the image's digest. Pin that digest rather than the version tag: the digest names exactly the
image you checked, and upgrading is then a change of digest in your configuration. The image holds only the static
`red-ale` binary, on a base with no shell. Its entrypoint is `red-ale`, so what follows the image is red-ale's own
command line.

An agent harness starts it as an MCP server over standard input and output like this:

```
docker run -i --rm --network none \
    --user "$(id -u):$(id -g)" \
    -e TZ=Europe/London \
    -v "$HOME/books:/data" \
    ghcr.io/cjs77/red-ale@sha256:<digest> \
    --config /data/red-ale.json mcp
```

Each option matters:

- `-i` keeps standard input open, which is the MCP connection. red-ale exits when it closes.
- `--network none`: red-ale needs no network, except to fetch online quotes, which then fail.
- `--user` runs red-ale as you. The image's own user (65532) cannot write a folder you own, and the lock file,
  backups and journal that red-ale writes beside a book should belong to you, as GnuCash's do.
- `-e TZ=…`: red-ale reads the local time zone as GnuCash does ([Dates and time zones](concept/dates-and-time-zones)),
  and a container's is UTC unless you say otherwise. Give the zone of the machine where you run GnuCash, so both agree
  on every date. The image carries the time zone database.
- `-v …:/data` mounts your books. Inside the container, open them by their path there:
  [book.open](method/book.open) with `{"path": "/data/home.gnucash"}`.
- `--config /data/red-ale.json` keeps the Configuration ([Configure red-ale](guide/configure-red-ale)) beside your
  books, so it outlives the container. It may come before the command, as here, or after it, but not both. Without
  it, red-ale uses `~/.config/red-ale/config.json` inside the container, which `--rm` throws away. `--no-config` keeps
  the Configuration in memory on purpose.

`red-ale setup` does not apply to the image: give your harness the `docker` command above as its MCP server's
command.

### Checking the image

Each image carries a provenance attestation tying it to the release workflow that built it. With the GitHub CLI:

```
gh attestation verify oci://ghcr.io/cjs77/red-ale:<version> -R CjS77/red-ale
```

`scripts/image-smoke-test.sh <image> [--config /tmp/c.json]` in red-ale's repository runs the image as above, without a
mount, and checks that `red-ale mcp` answers MCP's `initialize` and `tools/list`.
