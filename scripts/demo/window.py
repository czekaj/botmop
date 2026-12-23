"""Draw a terminal screen as a window, in the style of docs/media."""

from functools import lru_cache
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

CELL_WIDTH, CELL_HEIGHT = 16, 34
BASELINE = 25  # from the top of a cell
BAR = 68  # the title bar
TOP, BOTTOM = BAR + 8, 12  # the bar and space above and below the text
BACKGROUND, TEXT = (16, 21, 29), (232, 236, 244)
BAR_COLOR, BAR_EDGE = (25, 33, 45), (52, 63, 79)
MUTED, ACCENT = (155, 170, 192), (94, 229, 196)
BUTTONS = [(45, (255, 100, 94)), (81, (255, 194, 76)), (117, (66, 207, 116))]

# Regular and bold, each as a file and its place in it. macOS has the first
# pair. The second one is its closest relative on Linux.
MONO = [
    [("/System/Library/Fonts/Menlo.ttc", 0), ("/System/Library/Fonts/Menlo.ttc", 1)],
    [("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0), ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf", 0)],
]
TITLE = [
    [("/System/Library/Fonts/Helvetica.ttc", 0), ("/System/Library/Fonts/Helvetica.ttc", 1)],
    [("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0), ("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf", 0)],
]
# Has the symbols that Menlo lacks.
SYMBOLS = [
    [("/System/Library/Fonts/Apple Symbols.ttf", 0)] * 2,
    [("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0)] * 2,
]

# The chart's shades as two-pixel squares. Fonts leave gaps between them.
SHADES = {
    "█": lambda x, y: True,
    "▓": lambda x, y: x % 2 == 0 or y % 2 == 1,
    "▒": lambda x, y: (x + y) % 2 == 1,
    "░": lambda x, y: x % 2 == 0 and y % 2 == 1,
    "▥": lambda x, y: x % 2 == 0,
}


@lru_cache(None)
def font(family, bold, size):
    for pair in {"mono": MONO, "title": TITLE, "symbols": SYMBOLS}[family]:
        path, index = pair[bold]
        if Path(path).exists():
            return ImageFont.truetype(path, size, index=index)
    raise SystemExit("No font to draw with. On Linux, install the DejaVu fonts.")


@lru_cache(None)
def has(char):
    """A font draws every character it lacks the same way."""
    shapes = [font("mono", False, 27).getmask(c) for c in (char, "\U000fffff")]
    return shapes[0].size != shapes[1].size or bytes(shapes[0]) != bytes(shapes[1])


def draw_text(canvas, x, y, char, style):
    front, back = style["fg"] or TEXT, style["bg"]
    if style["reverse"]:
        front, back = back or BACKGROUND, front
    if style["dim"]:
        front = tuple((a + b) // 2 for a, b in zip(front, back or BACKGROUND))
    if back:
        canvas.rectangle([x, y, x + CELL_WIDTH - 1, y + CELL_HEIGHT - 1], fill=back)
    if char in SHADES:
        for down in range(CELL_HEIGHT // 2):
            for across in range(CELL_WIDTH // 2):
                if SHADES[char](across, down):
                    left, top = x + across * 2, y + down * 2
                    canvas.rectangle([left, top, left + 1, top + 1], fill=front)
    elif char == "━":
        # Neither font has it. The thin line next to it is in the middle too.
        middle = y + CELL_HEIGHT // 2
        canvas.rectangle([x, middle - 2, x + CELL_WIDTH - 1, middle + 2], fill=front)
    elif char != " ":
        family = "mono" if has(char) else "symbols"
        canvas.text((x, y + BASELINE), char, font=font(family, style["bold"], 27), fill=front, anchor="ls")
    if style["underline"]:
        canvas.rectangle([x, y + BASELINE + 3, x + CELL_WIDTH - 1, y + BASELINE + 4], fill=front)


def draw(cells, caption=None, key=None, pressed=False):
    """The window, with a caption in place of its title and a key at the right
    that is about to be pressed or was just pressed."""
    width = len(cells[0]) * CELL_WIDTH
    picture = Image.new("RGB", (width, TOP + len(cells) * CELL_HEIGHT + BOTTOM), BACKGROUND)
    canvas = ImageDraw.Draw(picture)
    canvas.rectangle([0, 0, width, BAR - 1], fill=BAR_COLOR)
    canvas.rectangle([0, BAR, width, BAR], fill=BAR_EDGE)
    for x, color in BUTTONS:
        # Four times the size, then smaller again, for a smooth edge.
        dot = Image.new("L", (96, 96))
        ImageDraw.Draw(dot).ellipse([8, 8, 87, 87], fill=255)
        dot = dot.resize((24, 24), Image.LANCZOS)
        picture.paste(color, (x - 12, 22), dot)
    canvas.text(
        (width / 2, 43), caption or "botmop", anchor="ms",
        font=font("title", bool(caption), 26 if caption else 24), fill=TEXT if caption else MUTED,
    )
    if key:
        label = font("mono", True, 27)
        left = width - 38 - 18 - label.getlength(key) - 18
        canvas.rounded_rectangle([left, 12, width - 38, 55], radius=8, fill=ACCENT if pressed else (45, 60, 77))
        canvas.text((left + 18, 43), key, font=label, fill=BACKGROUND if pressed else (174, 231, 218), anchor="ls")
    for row, line in enumerate(cells):
        for column, (char, style) in enumerate(line):
            draw_text(canvas, column * CELL_WIDTH, TOP + row * CELL_HEIGHT, char, style)
    return picture
