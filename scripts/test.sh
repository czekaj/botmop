#!/bin/sh
# Run every check in a disposable container. Botmop deletes folders, so the
# container gets a copy of the source, no host folders and no network.
# Pass a command to replace the default checks.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
previous=$(docker images --quiet botmop-test)
docker build --file "$root/tests/Dockerfile" --tag botmop-test "$root"
# Rebuilding leaves the old image behind without a name.
if [ -n "$previous" ] && [ "$previous" != "$(docker images --quiet botmop-test)" ]; then
  docker rmi "$previous" >/dev/null 2>&1 || true
fi
exec docker run --rm --network none --cap-drop ALL \
  --security-opt no-new-privileges botmop-test "$@"
