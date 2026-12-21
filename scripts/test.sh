#!/bin/sh
# Run every check in a disposable container. Botmop deletes folders, so the
# container gets a copy of the source, no host folders and no network.
# Pass a command to replace the default checks.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
# Each run builds and runs an image of its own, so a run started at the same
# time from another copy of the repository can't swap its code in. Removing
# the image at the end keeps the build cache, so the next build stays fast.
image="botmop-test:run-$$-$(date +%s)"
trap 'docker rmi "$image" >/dev/null 2>&1 || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
docker build --file "$root/tests/Dockerfile" --tag "$image" "$root"
status=0
docker run --rm --pull never --network none --cap-drop ALL \
  --security-opt no-new-privileges "$image" "$@" || status=$?
exit "$status"
