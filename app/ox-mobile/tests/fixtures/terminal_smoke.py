#!/usr/bin/env python3
"""Run inside the host PTY opened by a paired OX Mobile terminal."""

import os
import select
import sys
import termios
import time
import tty

ESC = "\x1b["


def draw(text):
    sys.stdout.write(text)
    sys.stdout.flush()


def expect(expected):
    # Bound the whole step, even if the peer trickles bytes, with headroom for
    # slow simulator startup and a best-effort pre-input diagnostic capture.
    deadline = time.monotonic() + 90
    for choices in expected:
        remaining = max(0, deadline - time.monotonic())
        if not select.select([sys.stdin], [], [], remaining)[0]:
            raise RuntimeError("timed out waiting for terminal input")
        received = os.read(sys.stdin.fileno(), 1)
        if received not in choices:
            raise RuntimeError(f"expected one of {choices!r}, received {received!r}")


def main():
    if not sys.stdin.isatty() or not sys.stdout.isatty():
        sys.exit("terminal smoke requires a PTY on stdin and stdout")
    fd = sys.stdin.fileno()
    saved = termios.tcgetattr(fd)
    try:
        tty.setraw(fd)
        draw(
            f"{ESC}0m{ESC}2J{ESC}H{ESC}?25h"
            f"{ESC}31;44mRED{ESC}0m"
            f"{ESC}2;5H{ESC}32mGREEN{ESC}0m"
            f"{ESC}4;3HREADY{ESC}5;7H"
        )
        expect([(b'o',), (b'x',), (b'7',), (b'\r', b'\n')])
        draw(f"{ESC}4;3H{ESC}36mINPUT OK{ESC}0m{ESC}6;9H")
        # Leave the updated grid visible until the runner has observed it.
        expect([(b'q',)])
        return 0
    except RuntimeError as error:
        print(f"\r\nTerminal smoke failed: {error}", file=sys.stderr, flush=True)
        return 1
    finally:
        termios.tcsetattr(fd, termios.TCSANOW, saved)


if __name__ == "__main__":
    sys.exit(main())
