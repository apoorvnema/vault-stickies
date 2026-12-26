"""Windows only: a sticky can still be moved after a quick click on its title bar.

Starts the real app on a throwaway notes folder and uses real mouse input, so
don't touch the mouse while it runs. For CI: it replaces the app's settings.

    python tests/drag_windows.py target/debug/vault-stickies.exe
"""
import ctypes
import json
import os
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes

user32 = ctypes.windll.user32
user32.FindWindowW.restype = wintypes.HWND
user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))  # real pixels
MOUSE_MOVE, LEFT_DOWN, LEFT_UP = 1, 2, 4
BY = (60, 40)


def mouse(flag):
    user32.mouse_event(flag, 0, 0, 0, 0)


def move_to(x, y):
    user32.SetCursorPos(x, y)
    mouse(MOUSE_MOVE)


def find(title):
    for _ in range(120):
        hwnd = user32.FindWindowW(None, title)
        if hwnd and user32.IsWindowVisible(wintypes.HWND(hwnd)):
            return wintypes.HWND(hwnd)
        time.sleep(0.5)
    sys.exit(f"The sticky {title!r} didn't open.")


def position(hwnd):
    r = wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(r))
    return r.left, r.top


def drag(hwnd):
    """Drags the sticky by its title bar; returns how far it went."""
    x, y = position(hwnd)
    move_to(x + 100, y + 15)
    time.sleep(0.05)
    mouse(LEFT_DOWN)
    time.sleep(0.2)
    for i in range(1, 7):
        move_to(x + 100 + BY[0] * i // 6, y + 15 + BY[1] * i // 6)
        time.sleep(0.03)
    mouse(LEFT_UP)
    time.sleep(0.3)
    nx, ny = position(hwnd)
    return nx - x, ny - y


def quick_click(hwnd):
    x, y = position(hwnd)
    move_to(x + 100, y + 15)
    time.sleep(0.05)
    mouse(LEFT_DOWN)
    mouse(LEFT_UP)
    time.sleep(0.7)  # longer than a double-click


def main():
    notes = tempfile.mkdtemp()
    with open(os.path.join(notes, "Drag test.md"), "w") as f:
        f.write("Drag test\n")
    cfg = os.path.join(os.environ["APPDATA"], "dev.vaultstickies.app")
    os.makedirs(cfg, exist_ok=True)
    with open(os.path.join(cfg, "settings.json"), "w") as f:
        geom = {"x": 100, "y": 100, "w": 300, "h": 320}
        json.dump({"folder": notes, "open": ["Drag test.md"], "geoms": {"Drag test.md": geom}}, f)
    app = subprocess.Popen([sys.argv[1], "--hidden"])
    try:
        hwnd = find("Drag test")
        for _ in range(30):  # until the page inside has loaded
            time.sleep(1)
            if drag(hwnd) != (0, 0):
                break
        else:
            sys.exit("The sticky never moved, even before the quick clicks.")
        for n in range(1, 4):
            quick_click(hwnd)
            went = drag(hwnd)
            print(f"after quick click {n}: moved by {went}")
            if went == (0, 0):
                sys.exit("The sticky is stuck: it no longer moves after a quick click.")
    finally:
        app.kill()


main()
