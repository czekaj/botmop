#!/bin/sh
# Run a command only on a system that is thrown away afterwards.
# Keep the conditions in step with src/disposable.rs.
if [ -e /.dockerenv ] || [ -e /run/.containerenv ] ||
  { [ "${GITHUB_ACTIONS:-}" = true ] && [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; }; then
  exec "$@"
fi
echo "Stopped: Botmop can delete folders, so tests and development builds run only in a container. Use scripts/test.sh." >&2
exit 1
