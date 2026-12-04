"""Offline, interactive sample for nextty's system monitor and conversation panel."""

import curses
import sys
from dataclasses import dataclass
from math import cos, sin
from unicodedata import combining, east_asian_width


PAGES = ("CPU", "MEM", "DISK", "NETWORK", "PROCESS")
CORES = (18, 41, 28, 53, 32, 25, 65, 22, 38, 20, 46, 36, 29, 31, 25, 35)
# Plot title, unit, full scale, last sample, excursion.
PLOTS = (
    ("Total utilization", "%", 100, sum(CORES) / len(CORES), 15.5),
    ("Physical memory", "GiB", 16, 10.2, 0.8),
    ("Disk reads · nvme0n1", "MiB/s", 20, 6.4, 3.8),
    ("Receive rate · eth0", "MiB/s", 5, 1.7, 0.9),
)
PROCESSES = (("rustc", 2184, 23.8, 314), ("nextty", 1420, 4.1, 62),
             ("cargo", 2179, 1.7, 41), ("bash", 1422, 0.1, 6))
CALLS = {
    "agent": ("bounds, tests", "2/2 returned", (
        "Bounds · src/limits.rs:4",
        "The <= check allows attempt 3.",
        "Tests · tests/retry.rs:8",
        "Only attempts 0, 1 and 2 should pass.",
    )),
    "monitor": ("cargo test --test retry", "waiting", (
        "Pane 2 / command #18",
        "Waiting for exit · 12s of 30s",
        "Latest output: running 1 test",
    )),
}
CHAT = (
    ("user", "Why do retries exceed the limit?"),
    ("text", "I'll check the condition and the boundary test."),
    ("call", "agent"),
    ("text", "The condition allows one extra attempt. With a limit of 3, the fourth must fail."),
    ("user", "Wait for the boundary test in the terminal."),
    ("call", "monitor"),
)


def cells(s):
    return sum(0 if combining(c) else 2 if east_asian_width(c) in "WF" else 1 for c in s)


def fit(s, width):
    used = 0
    for i, c in enumerate(s):
        used += cells(c)
        if used > width:
            return s[:i]
    return s


def lines(text, width):
    """Visual lines and their offsets in the original editable text."""
    rows = []
    start = used = 0
    for i, c in enumerate(text):
        if c == "\n":
            rows.append((start, text[start:i]))
            start, used = i + 1, 0
        else:
            size = cells(c)
            if used + size > width:
                rows.append((start, text[start:i]))
                start, used = i, 0
            used += size
    return rows + [(start, text[start:])]


@dataclass
class Draft:
    text: str = ""
    pos: int = 0

    def locate(self, rows):
        r = next(i for i in reversed(range(len(rows))) if rows[i][0] <= self.pos)
        return r, cells(self.text[rows[r][0]:self.pos])

    def key(self, k, width):
        pos = self.pos
        if k in (curses.KEY_LEFT, curses.KEY_RIGHT):
            self.pos = max(0, min(len(self.text), pos + (1 if k == curses.KEY_RIGHT else -1)))
        elif k in (curses.KEY_UP, curses.KEY_DOWN, curses.KEY_HOME, curses.KEY_END):
            rows = lines(self.text, width)
            r, col = self.locate(rows)
            if k == curses.KEY_UP or k == curses.KEY_DOWN:
                r = max(0, min(len(rows) - 1, r + (1 if k == curses.KEY_DOWN else -1)))
                self.pos = rows[r][0] + len(fit(rows[r][1], col))
            else:
                self.pos = rows[r][0] + (len(rows[r][1]) if k == curses.KEY_END else 0)
        elif k in (curses.KEY_BACKSPACE, "\b", "\x7f"):
            self.pos = max(0, pos - 1)
            self.text = self.text[:self.pos] + self.text[pos:]
        elif k == curses.KEY_DC:
            self.text = self.text[:pos] + self.text[pos + 1:]
        elif k == "shift-enter" or isinstance(k, str) and len(k) == 1 and k.isprintable():
            c = "\n" if k == "shift-enter" else k
            self.text = self.text[:pos] + c + self.text[pos:]
            self.pos += 1


def read_key(screen):
    k = screen.get_wch()
    if k != "\x1b":
        return k
    # ncurses already decoded arrows and mouse events; recognize enhanced keyboard CSI.
    screen.nodelay(True)
    try:
        following = screen.get_wch()
        if following != "[":
            if isinstance(following, str):
                curses.unget_wch(following)
            else:
                curses.ungetch(following)
            return k
        seq = ""
        while True:
            c = screen.get_wch()
            if not isinstance(c, str):
                return None
            seq += c
            if "@" <= c <= "~":
                return {"13;2u": "shift-enter", "27;2;13~": "shift-enter",
                        "27u": "\x1b", "13u": "\r", "127u": "\x7f"}.get(seq)
    except curses.error:
        return k
    finally:
        screen.nodelay(False)


def trace(values, scale, width, height):
    dots = [[0] * width for _ in range(height)]
    bits = ((1, 2, 4, 64), (8, 16, 32, 128))
    previous = None
    for x in range(2 * width):
        at = x * (len(values) - 1) / (2 * width - 1)
        i = int(at)
        value = values[i] + (values[min(i + 1, len(values) - 1)] - values[i]) * (at - i)
        y = round((1 - value / scale) * (4 * height - 1))
        start = previous if previous is not None else y
        for py in range(min(start, y), max(start, y) + 1):
            dots[py // 4][x // 2] |= bits[x % 2][py % 4]
        previous = y
    return ["".join(chr(0x2800 + dot) if dot else " " for dot in row) for row in dots]


class Preview:
    def __init__(self, screen):
        self.screen = screen
        self.panel, self.page = 1, 0
        self.chat = list(CHAT)
        self.open_calls = set()
        self.selected, self.scroll = 2, 0
        self.target = None  # Message index for rewind; -1 for the ordinary composer.
        self.draft = Draft()
        self.inline = None
        self.reveal = False
        self.pens = {}
        for name, fg, bg, fallback in (
            ("ink", 253, 234, 7), ("muted", 247, 234, 7), ("rule", 240, 234, 7),
            ("accent", 151, 234, 2), ("wait", 180, 234, 3), ("error", 174, 234, 1),
            ("selected", 151, 237, 2),
        ):
            pen = 0
            if curses.has_colors():
                pair = len(self.pens) + 1
                curses.init_pair(pair, fg if curses.COLORS >= 256 else fallback,
                                 bg if curses.COLORS >= 256 else curses.COLOR_BLACK)
                pen = curses.color_pair(pair)
            if name == "selected" and not (curses.has_colors() and curses.COLORS >= 256):
                pen |= curses.A_REVERSE
            self.pens[name] = pen
        self.screen.bkgd(" ", self.pens["ink"])

    def put(self, x, y, s, tone="ink", width=None, bold=False):
        if y < 0 or y >= self.h or x < 0 or x >= self.w:
            return
        room = self.w - x - int(y == self.h - 1)
        text = fit(s, room if width is None else min(room, width))
        if text:
            self.screen.addstr(y, x, text, self.pens[tone] | (curses.A_BOLD if bold else 0))

    def rule(self, x, y, width):
        self.put(x, y, "─" * width, "rule")

    def tabs(self, x, y, labels, active, action):
        for i, label in enumerate(labels):
            title = f" {label} "
            width = cells(title)
            if x + width > self.w:
                break
            self.put(x, y, title, "selected" if active == i else "muted", bold=active == i)
            self.hits.append((x, y, width, action, i))
            x += width + 1

    def draw(self):
        self.h, self.w = self.screen.getmaxyx()
        self.hits, self.caret = [], None
        self.screen.erase()
        if self.w < 52 or self.h < 22:
            self.put(1, 1, "nextty · Panel preview")
            self.put(1, 3, "Resize the terminal to at least 52 × 22.", "muted")
        else:
            self.put(2, 0, "nextty", bold=True)
            self.tabs(11, 0, ("1  System monitor", "2  Agent"), self.panel, "panel")
            self.put(self.w - 10, 0, "Offline", "muted")
            self.rule(0, 1, self.w)
            if self.panel == 0:
                self.system()
            else:
                self.agent()
        curses.curs_set(int(self.caret is not None))
        if self.caret:
            self.screen.move(*self.caret)
        self.screen.refresh()

    def system(self):
        x, end = 3, self.w - 3
        width = end - x
        self.tabs(x, 3, PAGES, self.page, "page")
        if self.w >= 65:
            self.put(end - 4, 3, "Host", "muted")
        self.rule(x, 4, width)
        if self.page == 4:
            self.put(x, 6, "Processes", bold=True)
            self.put(end - 6, 6, "4 rows", "muted")
            fmt = "{:6}    {:16}  {:>7}  {:>8}"
            self.put(x, 8, fmt.format("PID", "COMMAND", "CPU % ↓", "RSS MiB"), "muted")
            for i, (name, pid, cpu, rss) in enumerate(PROCESSES):
                self.put(x, 10 + i, fmt.format(str(pid), name, f"{cpu:.1f}", rss))
            return
        title, unit, scale, reading, amplitude = PLOTS[self.page]
        self.put(x, 6, title, bold=True)
        now = f"{reading:.1f}{' ' if unit != '%' else ''}{unit}"
        self.put(end - len(now), 6, now, "accent", bold=True)
        columns = max(2, min(4, width // 23))
        core_rows = (len(CORES) + columns - 1) // columns
        height = min(10, self.h - 12 - (core_rows if self.page == 0 else 4))
        values = [min(scale, max(0, reading + amplitude * (
            sin(t / 7) + 0.4 * sin(t / 2.5) + 0.55 * (1 - cos(t / 15))
        ))) for t in range(-60, 1)]
        edge = x + 5
        self.put(x, 8, f"{scale:g}", "muted")
        self.put(x, 7 + height, "0", "muted")
        for i, row in enumerate(trace(values, scale, end - edge, height)):
            self.put(edge, 8 + i, row, "accent")
        self.rule(edge, 8 + height, end - edge)
        self.put(edge, 9 + height, "−60 s", "muted")
        self.put(end - 4, 9 + height, "now", "muted")
        y = 11 + height
        if self.page == 0:
            self.put(x, y, "Logical cores", bold=True)
            self.put(end - 2, y, str(len(CORES)), "muted")
            stride = width // columns
            for i, value in enumerate(CORES):
                left = x + (i % columns) * stride
                row = y + 1 + i // columns
                length = stride - 12
                fill = round(length * value / 100)
                self.put(left, row, f"cpu{i}", "muted")
                self.put(left + 6, row, "─" * length, "rule")
                self.put(left + 6, row, "━" * fill, "accent")
                self.put(left + 7 + length, row, f"{value:2}%", "ink")
        else:
            details = (
                (("RAM", "10.2 / 16.0 GiB"), ("Swap", "0.3 / 4.0 GiB")),
                (("Read", "6.4 MiB/s"), ("Write", "2.1 MiB/s"), ("Capacity  /", "89 / 512 GiB")),
                (("Receive  RX", "1.7 MiB/s"), ("Send  TX", "0.4 MiB/s")),
            )[self.page - 1]
            for i, (name, val) in enumerate(details):
                self.put(x, y + i, name, "muted")
                self.put(end - cells(val), y + i, val)

    def workspace(self, width):
        self.put(3, 3, "src/limits.rs", bold=True)
        for i, code in enumerate(("const MAX_ATTEMPTS: u8 = 3;", "",
                                  "pub fn can_retry(attempt: u8) -> bool {",
                                  "    attempt <= MAX_ATTEMPTS", "}"), 1):
            self.put(3, 5 + i, f"{i:2}", "muted")
            self.put(8, 5 + i, code, "ink", width - 10)
        middle = max(12, self.h // 2)
        self.rule(0, middle, width)
        self.put(3, middle + 1, "Terminal 02", "muted")
        self.put(3, middle + 3, "$ cargo test --test retry")
        self.put(3, middle + 4, "running 1 test", "muted")

    def agent(self):
        split = self.w // 2 - 1 if self.w >= 98 else 0
        if split:
            self.workspace(split)
            for row in range(2, self.h):
                self.put(split, row, "│", "rule")
        x, end = split + 3, self.w - 3
        width = end - x
        self.put(x, 3, "Agent", bold=True)
        self.put(x + 8, 3, "Retry limit", "muted")
        # Screen rows have an offset inside the transcript; only visible controls get hit targets.
        items = []
        cursor = None
        for i, (kind, text) in enumerate(self.chat):
            if kind == "user":
                active = i == self.target
                label = "Editing" if active else "↶"
                wrapped = lines(self.inline.text if active else text, width - 13)
                if active:
                    r, col = self.inline.locate(wrapped)
                    cursor = len(items) + r, x + 4 + col
                for n, (offset, part) in enumerate(wrapped):
                    items.append(("user", i, part, label if n == 0 else "", offset))
            elif kind == "call":
                title, status, detail = CALLS[text]
                items.append(("call", i, f"{text} {title}", status, 0))
                if i in self.open_calls:
                    for line in detail:
                        for _, part in lines(line, width - 4):
                            items.append(("detail", i, part, "", 0))
            else:
                for _, part in lines(text, width):
                    items.append((kind, i, part, "", 0))
            items.append(("", i, "", "", 0))

        composer = lines(self.draft.text, width - 3)
        cr, cc = self.draft.locate(composer)
        composer_h = min(len(composer), 3)
        bar = self.h - composer_h - 2
        top = 5
        size = bar - top
        anchor = cursor[0] if cursor else None
        if self.reveal and anchor is None:
            anchor = next((r for r, row in enumerate(items) if row[1] == self.selected), None)
        if anchor is not None:
            self.scroll = min(max(self.scroll, anchor - size + 1), anchor)
        self.reveal = False
        self.scroll = min(max(self.scroll, 0), max(0, len(items) - size))
        for r, (kind, i, text, status, offset) in enumerate(items[self.scroll:self.scroll + size]):
            y = top + r
            later = self.inline is not None and i > self.target
            picked = i == self.selected and self.target is None
            if kind == "user":
                active = i == self.target
                if status:
                    self.put(x, y, "You", "muted")
                    self.put(end - cells(status), y, status, "accent" if active or picked else "muted")
                    if not active:
                        self.hits.append((end - 4, y, 5, "rewind", i))
                self.put(x + 4, y, text, "selected" if active else "muted" if later else "ink")
                if active:
                    self.hits.append((x + 4, y, width - 12, "caret", (offset, text)))
            elif kind == "call":
                waiting = self.chat[i][1] == "monitor"
                self.put(x, y, "○" if waiting else "●", "muted" if later else "wait" if waiting else "accent")
                self.put(x + 2, y, text, "muted" if later else "ink", width - cells(status) - 6)
                self.put(end - cells(status), y, status, "ink" if picked else "muted")
                self.hits.append((x, y, width, "toggle", i))
            elif kind == "detail":
                self.put(x + 1, y, "│", "rule")
                self.put(x + 4, y, text, "muted")
            elif kind:
                self.put(x, y, text, "muted" if later or kind == "note" else "ink")
        if cursor:
            self.caret = top + cursor[0] - self.scroll, cursor[1]
        self.rule(x, bar, width)
        first = max(0, cr - composer_h + 1) if self.target == -1 else 0
        for n, (offset, part) in enumerate(composer[first:first + composer_h]):
            y = bar + n + 1
            self.put(x, y, ">" if not n else "", "accent" if self.target == -1 else "muted")
            self.put(x + 2, y, part, "muted" if self.inline else "ink")
            self.hits.append((x + 2, y, width - 2, "compose", (offset, part)))
        if self.target == -1:
            self.caret = bar + 1 + cr - first, x + 2 + cc
        self.edit_width = width - (3 if self.target == -1 else 13)

    def activate(self, action, value, dx=0):
        if action == "panel":
            self.panel = value
        elif action == "page":
            self.page = value
        elif action == "caret":
            offset, part = value
            self.inline.pos = offset + len(fit(part, dx))
        elif self.inline is None:
            if action == "compose":
                offset, part = value
                self.target = -1
                self.draft.pos = offset + len(fit(part, dx))
            else:
                self.selected = value
                if action == "rewind":
                    original = self.chat[value][1]
                    self.inline = Draft(original, len(original))
                    self.target = value
                elif action == "toggle":
                    self.target = None
                    self.open_calls.symmetric_difference_update({value})

    def send(self):
        draft = self.inline or self.draft
        if not draft.text.strip():
            return
        at = self.target if self.inline else len(self.chat)
        self.chat[at:] = [("user", draft.text), ("note", "Sent · Offline")]
        self.open_calls = {i for i in self.open_calls if i < at}
        if self.inline is None:
            self.draft = Draft()
        self.inline, self.target = None, None
        self.selected, self.reveal = at, True

    def run(self):
        curses.set_escdelay(35)
        curses.mousemask(curses.BUTTON1_PRESSED | curses.BUTTON1_RELEASED)
        curses.mouseinterval(0)
        # Ask supporting terminals to distinguish Shift+Enter from plain Enter.
        sys.stdout.write("\x1b[>1u")
        sys.stdout.flush()
        try:
            while True:
                self.draw()
                k = read_key(self.screen)
                if k == curses.KEY_MOUSE:
                    _, x, y, _, flags = curses.getmouse()
                    if flags & curses.BUTTON1_PRESSED:
                        for left, row, width, action, value in self.hits:
                            if y == row and left <= x < left + width:
                                self.activate(action, value, x - left)
                                break
                elif self.panel == 1 and self.target is not None:
                    if k == "\x1b":
                        self.inline, self.target = None, None
                    elif k in ("\n", "\r", curses.KEY_ENTER):
                        self.send()
                    elif self.w >= 52 and self.h >= 22:
                        (self.inline or self.draft).key(k, self.edit_width)
                elif k in ("q", "\x1b", "\x03"):
                    return
                elif k in ("1", "2"):
                    self.panel = int(k) - 1
                elif self.panel == 0 and k in (curses.KEY_LEFT, curses.KEY_RIGHT):
                    self.page = (self.page + (1 if k == curses.KEY_RIGHT else -1)) % len(PAGES)
                elif self.panel == 1:
                    if k in ("\t", curses.KEY_DOWN, curses.KEY_UP, curses.KEY_BTAB):
                        actions = [i for i, (kind, _) in enumerate(self.chat) if kind in ("user", "call")]
                        step = -1 if k in (curses.KEY_UP, curses.KEY_BTAB) else 1
                        self.selected = actions[(actions.index(self.selected) + step) % len(actions)]
                        self.reveal = True
                    elif k in ("\n", "\r", curses.KEY_ENTER):
                        action = "rewind" if self.chat[self.selected][0] == "user" else "toggle"
                        self.activate(action, self.selected)
                    elif k in (curses.KEY_PPAGE, curses.KEY_NPAGE):
                        self.scroll += (1 if k == curses.KEY_NPAGE else -1) * max(1, self.h - 10)
        finally:
            sys.stdout.write("\x1b[<u")
            sys.stdout.flush()


if __name__ == "__main__":
    try:
        curses.wrapper(lambda screen: Preview(screen).run())
    except KeyboardInterrupt:
        pass
