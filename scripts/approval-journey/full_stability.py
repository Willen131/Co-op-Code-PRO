"""Run with desktop_stability.py --shell-desktop --rounds 20 --idle --extension scripts/approval-journey/full_stability.py."""
import combined
import desktop_panels


def setup(home, dist):
    fixture = combined.setup(home, dist)
    desktop_panels.setup(home, dist)
    return fixture


def before_tray(home):
    commands = combined.before_tray(home)
    panels = desktop_panels.before_tray(home)
    return dict(combined=commands, panels=panels)


def after_rebuild(home):
    return combined.after_rebuild(home)


def verify(home):
    return dict(combined=combined.verify(home), panels=desktop_panels.verify(home))
