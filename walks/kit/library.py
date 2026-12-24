"""The walk library: twelve made-up songs, each one steady tone, so that what a device plays
can be told from its sound alone (the tone's frequency names the song) and how loud it plays
from its level. Made once with the ffmpeg inside the Aurral image the rig runs anyway, and
kept: the same files every run (`manifest.json` lists them). Every album has a cover of one plain
colour of its own, so that a picture says which cover was drawn. Glasswork is FLAC with MusicBrainz
IDs (made up), the other two are MP3 without: so a limit of 128 kbps plays one album converted and
the others as they are, and the library has both of Aurral's kinds of ID.

Nothing here is music or anybody's: invented artists, albums and titles, sine waves."""
import json
import subprocess
import uuid
from pathlib import Path

from aurral import IMAGE as FFMPEG_IMAGE

# (artist, album, year, [(title, seconds, hertz)]). Tones are at least 6 % apart.
ALBUMS = [
    ("Slow Signal", "Long Hours", 2024, [
        ("Hour One", 600, 220), ("Hour Two", 600, 262), ("Hour Three", 600, 311), ("Hour Four", 600, 370)]),
    ("Marrow Lane Ensemble", "Copper Rooms", 2023, [
        ("Copper One", 240, 440), ("Copper Two", 240, 494), ("Copper Three", 240, 554),
        ("Copper Four", 240, 622), ("Copper Five", 240, 698)]),
    ("Juniper Static", "Glasswork", 2022, [
        ("Glass Harbour", 180, 784), ("Glass Lantern", 180, 880), ("Glass Meadow", 180, 988)]),
]


COVERS = {"Long Hours": (200, 40, 40), "Copper Rooms": (40, 160, 70), "Glasswork": (50, 80, 210)}
FLAC = {"Glasswork"}        # these are FLAC, with made-up MusicBrainz IDs


def songs():
    for artist, album, year, tracks in ALBUMS:
        kind = "flac" if album in FLAC else "mp3"
        for number, (title, seconds, hertz) in enumerate(tracks, 1):
            yield dict(artist=artist, album=album, year=year, track=number, title=title,
                       seconds=seconds, hertz=hertz,
                       path=f"{artist}/{album}/{number:02d} {title}.{kind}")


def by_title(title):
    return next(song for song in songs() if song["title"] == title)


def title_of_tone(hertz, tolerance=0.03):
    """The song whose tone this is, or None."""
    best = min(songs(), key=lambda song: abs(song["hertz"] - hertz))
    return best["title"] if abs(best["hertz"] - hertz) <= best["hertz"] * tolerance else None


def make(folder: Path):
    """Makes the library in `folder/music` if it is not there already, whole."""
    manifest = folder / "manifest.json"
    wanted = list(songs())
    if manifest.exists() and json.loads(manifest.read_text()) == wanted and all(
            any((folder / "music" / artist / album).glob("cover.*")) for artist, album, _, _ in ALBUMS) and all(
            (folder / "music" / song["path"]).stat().st_size > 1000 for song in wanted):
        return folder / "music"
    music = folder / "music"
    music.mkdir(parents=True, exist_ok=True)
    script = []
    for song in wanted:
        (music / song["path"]).parent.mkdir(parents=True, exist_ok=True)
        meta = dict(title=song["title"], artist=song["artist"], album_artist=song["artist"],
                    album=song["album"], track=str(song["track"]), date=str(song["year"]),
                    comment="Synthetic walk tone. Not music.")
        if song["album"] in FLAC:
            made_up = lambda *what: uuid.uuid5(uuid.NAMESPACE_DNS, "/".join(("walk.example.org", *what)))
            meta |= dict(MUSICBRAINZ_TRACKID=made_up(song["album"], song["title"]), MUSICBRAINZ_ALBUMID=made_up("release", song["album"]),
                         MUSICBRAINZ_RELEASEGROUPID=made_up("group", song["album"]), MUSICBRAINZ_ARTISTID=made_up("artist", song["artist"]),
                         MUSICBRAINZ_ALBUMARTISTID=made_up("artist", song["artist"]))
        sound = "-codec:a flac" if song["album"] in FLAC else "-codec:a libmp3lame -b:a 32k -id3v2_version 3"
        args = " ".join(f"-metadata {key}={sh_quote(value)}" for key, value in meta.items())
        script.append(f"ffmpeg -loglevel error -y -f lavfi -i sine=frequency={song['hertz']}:duration={song['seconds']}:"
                      f"sample_rate=44100 -af volume=0.5 -ac 1 {sound} {args} "
                      f"{sh_quote('/music/' + song['path'])}")
    for artist, album, _year, _tracks in ALBUMS:
        red, green, blue = COVERS.get(album, (120, 120, 120))
        script.append(f"ffmpeg -loglevel error -y -f lavfi -i color=c=0x{red:02x}{green:02x}{blue:02x}:s=600x600 -frames:v 1 -q:v 2 "
                      + sh_quote(f"/music/{artist}/{album}/cover.jpg"))
    subprocess.run(["docker", "run", "--rm", "--network", "none", "--user", f"{uid()}",
                    "-v", f"{music}:/music", "--entrypoint", "sh", FFMPEG_IMAGE, "-c", " && ".join(script)],
                   check=True)
    manifest.write_text(json.dumps(wanted, indent=1))
    return music


def sh_quote(value):
    return "'" + str(value).replace("'", "'\\''") + "'"


def uid():
    import os
    return f"{os.getuid()}:{os.getgid()}"


if __name__ == "__main__":
    import sys
    print(make(Path(sys.argv[1])))
