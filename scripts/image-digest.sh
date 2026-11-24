#!/bin/sh
# Prints the digest of the image that `docker buildx build --push --metadata-file <file>` pushed, read from that file,
# and fails unless it is a sha256 digest. Run by the release workflow straight after the push, so a push that reported
# no digest stops there with the reason, instead of passing `null` to the provenance attestation and the release notes.
#
# Usage: scripts/image-digest.sh <metadata file>
#
# Writes only the digest to standard output. On failure it writes a GitHub Actions `::error::` annotation and the
# metadata file's contents (or that it is missing) to standard error, and exits 1.

set -eu

if [ $# -ne 1 ]; then
    echo "usage: $0 <metadata file>" >&2
    exit 2
fi
metadata=$1

# printf, not echo: dash's echo would turn a `\n` in the value into a line break and split the annotation.
fail() {
    printf '::error title=Image digest missing::The multi-arch push did not report a digest: expected %s in "%s" of %s, found %s.\n' \
        'sha256:<64 hex digits>' containerimage.digest "$metadata" "$1" >&2
    if [ -f "$metadata" ]; then
        echo "Contents of $metadata:" >&2
        cat "$metadata" >&2
        echo >&2
    else
        echo "$metadata does not exist." >&2
    fi
    exit 1
}

[ -f "$metadata" ] || fail "no file"
# As JSON, so a missing key shows as null and a string keeps its quotes.
found=$(jq -c '."containerimage.digest"' "$metadata" 2>/dev/null) || fail "a file that is not a JSON object"
jq -e '."containerimage.digest" | type == "string" and test("^sha256:[0-9a-f]{64}$")' "$metadata" >/dev/null ||
    fail "$found"
jq -r '."containerimage.digest"' "$metadata"
