#!/bin/sh
# Retake the pictures in docs/media from the current code. Botmop runs only in
# the test container. The pictures are drawn on this computer from what the
# container printed.
# Pass a folder to write somewhere else.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
folder=${1:-$here/../../docs/media}
command -v ffmpeg > /dev/null || { echo "Install ffmpeg first." >&2; exit 1; }
python3 -c 'import PIL' || { echo "Install Pillow first: python3 -m pip install pillow" >&2; exit 1; }
recording=$(mktemp)
trap 'rm -f "$recording"' EXIT
"$here/../test.sh" sh scripts/demo/record.sh > "$recording"
mkdir -p "$folder"
PYTHONDONTWRITEBYTECODE=1 python3 "$here/pictures.py" "$recording" "$folder"
echo "The pictures are in $folder"
