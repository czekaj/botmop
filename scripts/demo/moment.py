"""Draw moments of a run that scripts/demo/working.sh recorded.

Usage: moment.py RECORDING PATTERN PICTURE.png
       moment.py RECORDING PATTERN VIDEO.gif|VIDEO.mp4 [SPEED]
       moment.py RECORDING

The picture is the first screen with that pattern. A GIF or video starts there
and goes on to the end. With only a recording, it prints every screen.
"""

import base64
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from terminal import Terminal
from window import draw

FRAMES = 10  # in a second of a GIF or video


def moments(recording):
    """Each time the terminal received something, with its screen then."""
    _, width, height, times, screen = Path(recording).read_text().split()
    screen = base64.b64decode(screen)
    terminal = Terminal(int(width), int(height))
    # The recording program adds a line before the session.
    now, at, held = 0.0, screen.index(b"\n") + 1, b""
    for line in base64.b64decode(times).decode().splitlines():
        delay, size = line.split()
        now += float(delay)
        held += screen[at : at + int(size)]
        at += int(size)
        ready = whole(held)
        terminal.feed(held[:ready])
        held = held[ready:]
        yield now, terminal


def whole(data):
    """How much of it ends before a control code or letter that was cut off."""
    end = len(data)
    escape = data.rfind(b"\x1b")
    code = rb"\x1b(\[[0-9;?<>=]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[^\[\]])"
    if escape >= 0 and not re.match(code, data[escape:]):
        end = escape
    while end:
        try:
            data[:end].decode()
            break
        except UnicodeDecodeError:
            end -= 1
    return end


def film(recording, pattern, out, speed):
    began, shown, frames = None, None, []
    for now, terminal in moments(recording):
        if began is None:
            if not re.search(pattern, terminal.text()):
                continue
            began = now
        # What was on the screen until now fills the frames up to here.
        while shown is not None and len(frames) < (now - began) / speed * FRAMES:
            frames.append(shown)
        if "◆ botmop" in terminal.text():
            shown = [list(row) for row in terminal.cells]
    if began is None:
        raise SystemExit(f"No screen has {pattern!r}")
    frames += [shown] * FRAMES * 3
    with tempfile.TemporaryDirectory() as folder:
        for n, cells in enumerate(frames):
            draw(cells).save(f"{folder}/{n:05}.png")
        still = "split[a][b];[a]palettegen=max_colors=128[p];[b][p]paletteuse=dither=none"
        how = ["-vf", f"scale=960:-1:flags=lanczos,{still}"]
        if out.endswith(".mp4"):
            how = ["-vf", "format=yuv420p", "-c:v", "libx264", "-crf", "20", "-movflags", "+faststart"]
        subprocess.run(
            ["ffmpeg", "-v", "error", "-y", "-framerate", str(FRAMES), "-i", f"{folder}/%05d.png", *how, out],
            check=True,
        )


if __name__ == "__main__":
    if len(sys.argv) == 2:
        last = None
        for now, terminal in moments(sys.argv[1]):
            if terminal.text() != last:
                last = terminal.text()
                print(f"=== {now:.2f}\n{last}")
        sys.exit()
    recording, pattern, out = sys.argv[1:4]
    if not out.endswith(".png"):
        film(recording, pattern, out, float(sys.argv[4]) if len(sys.argv) > 4 else 1)
        sys.exit()
    for _, terminal in moments(recording):
        if re.search(pattern, terminal.text()):
            draw(terminal.cells).save(out, optimize=True)
            sys.exit()
    raise SystemExit(f"No screen has {pattern!r}")
