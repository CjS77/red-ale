#!/bin/sh
# Smoke test for the release container image: started the way an agent starts it (stdio, no network, nothing
# mounted), `red-ale mcp` must answer `initialize` and `tools/list`. Run by the release workflow before the image is
# pushed, and by hand against any local tag.
#
# Usage: scripts/image-smoke-test.sh <image> [red-ale arguments to put before `mcp`, such as --config /tmp/c.json]
#
# The MCP stdio transport is one JSON-RPC message per line; red-ale exits when its standard input closes.

set -eu

if [ $# -lt 1 ]; then
    echo "usage: $0 <image> [red-ale arguments before mcp]" >&2
    exit 2
fi
image=$1
shift

out=$(
    printf '%s\n' \
        '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"image-smoke-test","version":"0"}}}' \
        '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
        '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' |
        timeout 60 docker run -i --rm --network none "$image" "$@" mcp
)

server=$(printf '%s\n' "$out" | jq -r 'select(.id == 1) | .result.serverInfo.name // empty')
tools=$(printf '%s\n' "$out" | jq -r 'select(.id == 2) | .result.tools | length')

if [ "$server" != "red-ale" ] || [ "${tools:-0}" -eq 0 ]; then
    echo "image smoke test failed: serverInfo.name='$server', tools='$tools'" >&2
    printf '%s\n' "$out" >&2
    exit 1
fi
echo "$image: initialize answered by $server, tools/list gave $tools tools"
