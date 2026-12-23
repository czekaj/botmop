"""Replay what a terminal received and return the screen it then showed.

This knows the control codes that Botmop writes. Any other one stops the
retake, because the picture could be wrong.
"""

import codecs
import re
import unicodedata

PLAIN = dict(fg=None, bg=None, bold=False, dim=False, reverse=False, underline=False)
# A control sequence with its parameters and final letter, a title or another
# operating system command, a short escape, or one character.
TOKEN = re.compile(r"\x1b\[([0-9;?<>=]*)([@-~])|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b([^\[\]])|([^\x1b])", re.S)
# Modes that change no picture: the cursor, pasting, focus, mouse and grouped updates.
IGNORED_MODES = {"25", "1000", "1002", "1003", "1004", "1006", "1015", "2004", "2026"}


class Terminal:
    def __init__(self, columns, rows):
        self.columns, self.rows = columns, rows
        self.main = self.cells = self.blank()
        self.x = self.y = 0
        self.style = dict(PLAIN)

    def blank(self):
        return [self.blank_row() for _ in range(self.rows)]

    def blank_row(self):
        return [(" ", dict(PLAIN)) for _ in range(self.columns)]

    def feed(self, data):
        text = codecs.decode(data, "utf-8")
        at = 0
        while at < len(text):
            token = TOKEN.match(text, at)
            if not token:
                raise SystemExit(f"The recording ends in the middle of {text[at:at + 20]!r}")
            at = token.end()
            parameters, final, short, char = token.groups()
            if final:
                self.control(parameters, final)
            elif char:
                self.write(char)
            elif short and short not in "78=>":
                raise SystemExit(f"Unknown escape {token.group()!r}")

    def write(self, char):
        if char == "\r":
            self.x = 0
        elif char == "\n":
            self.line_feed()
        elif char == "\b":
            self.x = max(0, self.x - 1)
        elif char >= " " and not unicodedata.combining(char) and unicodedata.category(char) != "Cf":
            if self.x == self.columns:
                self.x = 0
                self.line_feed()
            self.cells[self.y][self.x] = (char, dict(self.style))
            self.x += 1

    def line_feed(self):
        if self.y == self.rows - 1:
            self.cells.pop(0)
            self.cells.append(self.blank_row())
        else:
            self.y += 1

    def control(self, parameters, final):
        if parameters[:1] in ("?", ">", "<", "="):
            self.mode(parameters, final)
            return
        numbers = [int(n) if n else 0 for n in parameters.split(";")]
        first = max(1, numbers[0])
        if final == "H":
            column = numbers[1] if len(numbers) > 1 else 1
            self.y = min(self.rows, first) - 1
            self.x = min(self.columns, max(1, column)) - 1
        elif final == "A":
            self.y = max(0, self.y - first)
        elif final == "B":
            self.y = min(self.rows - 1, self.y + first)
        elif final == "C":
            self.x = min(self.columns - 1, self.x + first)
        elif final == "D":
            self.x = max(0, self.x - first)
        elif final == "G":
            self.x = min(self.columns, first) - 1
        elif final == "J" and numbers[0] == 2:
            for y in range(self.rows):
                self.cells[y] = self.blank_row()
        elif final in "JK" and numbers[0] == 0:
            self.cells[self.y][self.x :] = self.blank_row()[self.x :]
            if final == "J":
                for y in range(self.y + 1, self.rows):
                    self.cells[y] = self.blank_row()
        elif final == "m":
            self.look(numbers)
        elif final not in "hltnc":
            raise SystemExit(f"Unknown control code CSI {parameters}{final}")

    def mode(self, parameters, final):
        if final not in "hl" or parameters[0] != "?":
            return
        for mode in parameters[1:].split(";"):
            if mode == "1049":
                if final == "h":
                    self.saved = (self.x, self.y)
                    self.cells = self.blank()
                else:
                    self.cells = self.main
                    self.x, self.y = self.saved
            elif mode not in IGNORED_MODES:
                raise SystemExit(f"Unknown terminal mode {mode}")

    def look(self, numbers):
        style, codes = self.style, iter(numbers)
        for code in codes:
            if code == 0:
                style.update(PLAIN)
            elif code == 1:
                style["bold"] = True
            elif code == 2:
                style["dim"] = True
            elif code == 22:
                style["bold"] = style["dim"] = False
            elif code in (4, 24):
                style["underline"] = code == 4
            elif code in (7, 27):
                style["reverse"] = code == 7
            elif code in (38, 48):
                if next(codes) != 2:
                    raise SystemExit("Record in a terminal with full color")
                style["fg" if code == 38 else "bg"] = (next(codes), next(codes), next(codes))
            elif code == 39:
                style["fg"] = None
            elif code == 49:
                style["bg"] = None
            elif code != 59:
                raise SystemExit(f"Unknown text style {code}")

    def text(self):
        return "\n".join("".join(char for char, _ in row).rstrip() for row in self.cells)
