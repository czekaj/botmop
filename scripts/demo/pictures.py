"""Turn a recording into the pictures, GIF and video in docs/media.

Usage: pictures.py RECORDING FOLDER
"""

import base64
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image

from terminal import PLAIN, Terminal
from window import draw

COLUMNS = 90
# What each screen has to say. A screen that changed stops the retake, so a
# picture can't quietly show the wrong one.
SHOWS = {
    "list": ["8 worktrees", "Review 3 finished  ·  5.70 GB", "Turn on automatic cleanup", "1 of 3 days idle", "Open chat", "↑2"],
    "projects": ["10.0 GB", "60.0%"],
    "atlas": ["5 worktrees", "Review 2 finished  ·  4.20 GB", "esc all"],
    "card": ["Remove worktree   3.20 GB", "Choose folders   1.26 GB ready"],
    "review": ["Remove 2 worktrees · 4.20 GB?", "Branches stay."],
    "receipt": ["Cleaned", "2 folders removed  ·  1.26 GB freed"],
}
# The GIF and the video: a screen, how long it shows in milliseconds, its
# caption, and a key that is about to be pressed or was just pressed.
STORY = [
    ("list", 2800, "3 finished worktrees can free 5.70 GB", None, False),
    ("list", 1160, "Compare space by project", "p", False),
    ("projects", 3480, "Atlas uses 60% of the space", "p", True),
    ("projects", 1120, "Focus on Atlas", "Enter", False),
    ("atlas", 2400, "2 finished worktrees in Atlas", "Enter", True),
    ("atlas", 1080, "Inspect one worktree", "Enter", False),
    ("card", 3400, "Remove the worktree or clean just the folders", "Enter", True),
    ("card", 1040, "Return to the project", "Esc", False),
    ("atlas-again", 1920, "Review both finished worktrees", "w", False),
    ("review", 4000, "Check the paths before removing 4.20 GB", "w", True),
    ("review", 1560, "Go back without deleting anything", "Esc", False),
    ("atlas-kept", 1280, "Clear the project filter", "Esc", False),
    ("list-kept", 2400, "All 8 worktrees are still here", None, False),
]


def read(recording):
    screens = {}
    for line in Path(recording).read_text().splitlines():
        name, height, data = line.split()
        terminal = Terminal(COLUMNS, int(height))
        # The recording program adds a line before and after the session.
        session = base64.b64decode(data).split(b"\n", 1)[1]
        terminal.feed(session.split(b"\nScript done on ")[0])
        text = terminal.text()
        for part in SHOWS.get(name, []):
            if part not in text:
                raise SystemExit(f"The {name} screen doesn't show {part!r}:\n{text}")
        screens[name] = terminal.cells
    for name in {*SHOWS, *(scene[0] for scene in STORY)} - screens.keys():
        raise SystemExit(f"The recording has no {name} screen")
    return screens


def receipt(cells):
    """What Botmop left in the terminal, with some space around it."""
    used = [y for y, row in enumerate(cells) if any(char != " " for char, _ in row)]
    space = (" ", PLAIN)
    text = [[space] * 2 + row[:-2] for row in cells[used[0] : used[-1] + 1]]
    empty = [space] * COLUMNS
    return [empty] * 3 + text + [empty]


def animate(screens, folder):
    frames = [draw(screens[name], caption, key, pressed) for name, _, caption, key, pressed in STORY]
    times = [time for _, time, *_ in STORY]
    # One set of colors for the whole GIF, so nothing flickers.
    sheet = Image.new("RGB", (frames[0].width, sum(f.height for f in frames)))
    for n, frame in enumerate(frames):
        sheet.paste(frame, (0, n * frame.height))
    colors = sheet.quantize(256, dither=Image.Dither.NONE)
    first, *rest = [f.quantize(palette=colors, dither=Image.Dither.NONE) for f in frames]
    first.save(folder / "botmop.gif", save_all=True, append_images=rest, duration=times, loop=0, optimize=False)

    with tempfile.TemporaryDirectory() as temporary:
        entries = []
        for n, (frame, time) in enumerate(zip(frames, times)):
            frame.save(f"{temporary}/{n}.png")
            entries.append(f"file '{n}.png'\nduration {time / 1000}\n")
        # ffmpeg ignores the time of the last entry, so it is listed twice.
        entries.append(f"file '{len(frames) - 1}.png'\n")
        Path(temporary, "list.txt").write_text("".join(entries))
        subprocess.run(
            ["ffmpeg", "-v", "error", "-y", "-f", "concat", "-i", f"{temporary}/list.txt"]
            + ["-t", str(sum(times) / 1000), "-vf", "fps=25,format=yuv420p", "-c:v", "libx264"]
            + ["-crf", "18", "-preset", "slow", "-movflags", "+faststart", str(folder / "botmop.mp4")],
            check=True,
        )


if __name__ == "__main__":
    screens, folder = read(sys.argv[1]), Path(sys.argv[2])
    pictures = {
        "worktrees": screens["list"],
        "projects": screens["projects-short"],
        "review": screens["review"],
        "cleanup": receipt(screens["receipt"]),
    }
    for name, cells in pictures.items():
        draw(cells).save(folder / f"{name}.png", optimize=True)
    animate(screens, folder)
