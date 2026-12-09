"""What is left of the E13a suite: Settings' tabs reached through the Slint inspection port
(`drive.App`), for tests/diagnostics_smoke.py and tests/journal_smoke.py. The backend-breakage
cases are now the walk kit's `backend` set (walks/README.md)."""
import time


def labels(a):
    return [e.get("accessibleLabel") or "" for e in a.tree()]


def see_notice(a, wait=0):
    """W7c item 10: what the server records is shown over the window until the person presses
    OK on it, as a person would here."""
    end = time.time() + wait
    while True:
        if a.find(label="What your Nexus server records", role="Text"):
            a.press("OK")
            time.sleep(0.5)
            return True
        if time.time() >= end:
            return False
        time.sleep(0.3)


def settings_tab(a, tab, shows):
    see_notice(a, wait=1)
    if not a.find(label="Close settings", role="Button"):
        a.press("Settings")
        time.sleep(1.5)
    for attempt in range(10):
        if any(l == shows for l in labels(a)):
            return
        found = [e for e in a.find(label=tab) if any(n.get("typeName") == "Chip" for n in e.get("typeNamesAndIds", []))] or a.find(label=tab, role="Text")
        if not found:
            # A narrow window: the row of tabs scrolls sideways, by its arrow.
            more = a.find(label="Show more", role="Button")
            if more:
                a.click(more[0]["handle"])
            time.sleep(0.8)
            continue
        more = a.find(label="Show more", role="Button")
        if more and found[-1]["absolutePosition"]["x"] + 60 > more[0]["absolutePosition"]["x"]:
            # Under the row's arrow: scroll the row along first.
            a.click(more[0]["handle"])
            time.sleep(0.8)
            continue
        a.click(found[-1]["handle"])
        time.sleep(1)
    raise RuntimeError(f"the {tab} tab didn't open")
