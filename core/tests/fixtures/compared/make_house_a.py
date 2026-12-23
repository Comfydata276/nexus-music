#!/usr/bin/env python3
"""Writes house_a.json: House A of the comparisons cases, every play written out.

Run once, by hand: `python3 make_house_a.py > house_a.json`. It holds sections 1.1 to 1.3
of the cases and knows nothing of the app's code. No test runs it; the tests read the file.
All names are made up.
"""
import json
from datetime import datetime, timedelta, timezone

UTC = timezone.utc
HOUR = 3_600_000


def ms(year, month, day, hour=0, minute=0, second=0, milli=0):
    at = datetime(year, month, day, hour, minute, second, tzinfo=UTC)
    return int(at.timestamp()) * 1000 + milli


# ---- 1. The people --------------------------------------------------------------------
# `notice` is which notice the person was told by; it makes no difference to who is compared.
PEOPLE = [
    # key, shown, email, switched on, held, recording, in comparisons, notice
    ("robin", "Robin", "kestrel@example.test", True, False, "accepted", True, "newer"),
    ("sam", "Sam", "teapot@example.test", True, False, "on", True, "newer"),
    ("priya", "Priya", "marble@example.test", True, False, "accepted", True, "older"),
    ("alex", "Alex", "gravel@example.test", True, False, "accepted", False, "newer"),
    ("kim", "Kim", "lantern.nine@example.test", True, False, "off", True, "newer"),
    ("lee", "Lee", "walnut@example.test", True, False, "accepted", True, "newer"),
    ("jo", "Jo", "compass@example.test", True, False, "accepted", True, "newer"),
]

# ---- 1.1 The songs --------------------------------------------------------------------
ARTISTS = {
    "ar1": "Juniper Static", "ar2": "Paper Harbour", "ar3": "The Low Tides", "ar4": "Old Copper",
    "ar5": "Marrow Lane", "ar6": "Velvet Quarry", "ar7": "Night Bus Choir", "ar8": "Fennel",
    "ar9": "Kiln Choir", "ar10": "Harrow Street", "ar11": "Rook & Rye",
}
# The cases call this recording id `mb-v`. A stored recording id that is not a UUID is dropped
# when the play is read, so the file writes it as one ("mb-v" in hexadecimal, then zeros).
MB_V = "6d622d76-0000-4000-8000-000000000000"
SONGS = [
    ("s1", "Glass Lantern", "Glasswork", ["ar1"], None),
    ("s2", "Slow Ferry", "Glasswork", ["ar1"], None),
    ("s21", "Postcard Weather", "Glasswork", ["ar1"], None),
    ("s22", "Kettle Hymn", "Glasswork", ["ar1"], None),
    ("s4", "Nine Candles", "Two Rooms", ["ar2", "ar1"], None),
    ("s3", "Harbour Lights", "Paper Harbour", ["ar2"], None),
    ("s18", "Mooring", "Paper Harbour", ["ar2"], None),
    ("s18b", "Mooring", "Quayside Songs", ["ar2"], None),
    ("s5", "Low Water", "Tide Tables", ["ar3"], None),
    ("s14", "Salt Road", "Tide Tables", ["ar3"], None),
    ("s15", "Undertow", "Tide Tables", ["ar3"], None),
    ("s6", "Copper Rain", "Patina", ["ar4"], None),
    ("s19", "Verdigris", "Patina", ["ar4"], MB_V),
    ("s19b", "Verdigris (Remastered)", "Patina, Again", ["ar4"], MB_V),
    ("s7", "Winter Keys", "Marrow Lane", ["ar5"], None),
    ("s8", "Quarry Song", "Open Cut", ["ar6"], None),
    ("s16", "Blue Shale", "Open Cut", ["ar6"], None),
    ("s17", "Open Cut", "Open Cut", ["ar6"], None),
    ("s13", "Last Stop", "Timetable", ["ar7"], None),
    ("s10", "Depot", "Timetable", ["ar7"], None),
    ("s11", "Green Fronds", "Fennel", ["ar8"], None),
    ("s12", "Ash Glaze", "Raku", ["ar9"], None),
    ("s23", "Bisque", "Raku", ["ar9"], None),
    ("s24", "Number Forty", "House Numbers", ["ar10"], None),
    ("s25", "Tally", "Ledger", ["ar11"], None),
]

# ---- 1.2 The counted plays, less those that 1.3 gives a time of their own ---------------
# person: (time heard, {song: plays})
COUNTED = {
    "robin": (200_000, {"s1": 12, "s2": 5, "s21": 2, "s22": 1, "s4": 4, "s3": 4, "s18": 2,
                        "s5": 4 - 1, "s14": 3, "s15": 3, "s6": 5, "s19": 3, "s7": 7, "s8": 2,
                        "s16": 2, "s17": 1}),
    "sam": (180_000, {"s1": 16, "s2": 8, "s3": 5, "s5": 20 - 1, "s6": 1, "s7": 12, "s13": 6,
                      "s10": 4, "s11": 8}),
    "priya": (60_000, {"s1": 3 - 1, "s3": 1, "s6": 7, "s19b": 2, "s7": 8, "s8": 2, "s11": 6,
                       "s12": 9 - 1, "s23": 5, "s24": 7}),
    "alex": (120_000, {"s1": 10, "s5": 40, "s15": 5, "s25": 15}),
    "kim": (200_000, {"s6": 55}),
    "lee": (180_000, {"s8": 49}),
    "jo": (180_000, {}),
}
OLD_FORM = {("sam", "s1"), ("sam", "s2")}
EAST = 600  # +10 h

# ---- 1.3 Plays that must not count, and plays on the edges ------------------------------
# person, song, start, recorded offset, time heard, how many. No start: any December day.
EDGES = [
    ("robin", "s1", None, EAST, 29_999, 20),
    ("robin", "s5", ms(2026, 12, 31, 13, 30), None, 200_000, 1),
    ("robin", "s5", ms(2026, 12, 31, 14), None, 200_000, 1),
    ("sam", "s5", ms(2027, 1, 1, 3), -300, 180_000, 1),
    ("sam", "s10", ms(2026, 12, 31, 12), 780, 180_000, 1),
    ("sam", "s14", None, EAST, 12_000, 1),
    ("sam", "s18b", None, EAST, None, 1),
    ("sam", "s16", ms(2026, 11, 20, 1), EAST, 180_000, 3),
    ("priya", "s1", ms(2026, 11, 30, 14), EAST, 60_000, 1),
    ("priya", "s12", None, EAST, 30_000, 1),
    ("lee", "s8", None, EAST, 29_999, 1),
    ("lee", "s8", None, EAST, None, 1),
    ("lee", "s8", ms(2026, 12, 31, 14), EAST, 180_000, 1),
    ("lee", "s8", ms(2026, 11, 30, 13, 59, 59, 999), EAST, 180_000, 1),
    # Sixty hours ending 30 Nov 23:59 at +10 h.
    ("jo", "s11", ms(2026, 11, 30, 13, 59) - 59 * HOUR, EAST, 180_000, 60),
]


def plays():
    for key, *_ in PEOPLE:
        # Every other play: +10 h, one an hour from 2 December 00:00 local.
        slot = ms(2026, 12, 1, 14)
        heard, songs = COUNTED[key]
        left = dict(songs)
        while any(left.values()):  # one of each in turn, so that no song has a day of its own
            for song in songs:
                if left[song]:
                    left[song] -= 1
                    yield key, song, slot, EAST, heard, (key, song) in OLD_FORM
                    slot += HOUR
        for person, song, start, offset, edge_heard, count in EDGES:
            if person != key:
                continue
            for nth in range(count):
                if start is None:
                    yield key, song, slot, offset, edge_heard, False
                    slot += HOUR
                else:
                    yield key, song, start + nth * HOUR, offset, edge_heard, False
        assert slot <= ms(2026, 12, 24, 14), key  # the 24th at the latest


def line(value):
    return json.dumps(value, ensure_ascii=False)


def main():
    people = [line({"key": key, "account": number, "shown": shown, "email": email,
                    "switched_on": on, "held": held, "recording": recording,
                    "in_comparisons": included, "notice": notice, "usual_offset_min": EAST})
              for number, (key, shown, email, on, held, recording, included, notice)
              in enumerate(PEOPLE, 1)]
    songs = [line({"id": song, "title": title, "album": album,
                   "artist": ", ".join(ARTISTS[a] for a in credited),
                   "artists": [{"id": a, "name": ARTISTS[a]} for a in credited],
                   "recording_id": recording})
             for song, title, album, credited, recording in SONGS]
    rows = [line({"person": key, "song": song, "start_ms": start, "offset_min": offset,
                  "heard_ms": heard, "old_form": old})
            for key, song, start, offset, heard, old in plays()]
    print("{")
    for name, lines in (("people", people), ("songs", songs), ("plays", rows)):
        print(f' "{name}": [\n  ' + ",\n  ".join(lines) + "\n ]" + ("" if name == "plays" else ","))
    print("}")


if __name__ == "__main__":
    main()
