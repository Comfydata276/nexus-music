#!/usr/bin/env python3
"""The Windows installer puts the new program in place whole (installer/nexus-music.nsi, read as
text: nothing is built or run here, so what it does on a PC is for the walk).

    python3 -I scripts/test_release_installer.py [-v]

INSTALLER_UNDER_TEST gives another copy to read, such as the one before the change:
`git show 385d379b:installer/nexus-music.nsi`."""
import os
import re
import unittest
from pathlib import Path

TREE = Path(__file__).resolve().parent.parent
SCRIPT = Path(os.environ.get("INSTALLER_UNDER_TEST", TREE / "installer/nexus-music.nsi"))


def lines():
    """The script's instructions: no comments, no blank lines, no space around them."""
    text = SCRIPT.read_text(encoding="utf-8")
    return [line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith((";", "#"))]


def block(opening, closing):
    """What stands between that opening line and the first closing one after it."""
    script = lines()
    if opening not in script:
        raise AssertionError(f"{SCRIPT.name} has no {opening}")
    start = script.index(opening) + 1
    return script[start:script.index(closing, start)]


def place(body, pattern):
    """Where in that block the only line matching stands."""
    found = [at for at, line in enumerate(body) if re.search(pattern, line)]
    if len(found) != 1:
        raise AssertionError(f"{len(found)} lines match {pattern}, not 1")
    return found[0]


NEW = re.escape("${APP_EXE}.new")
PROGRAM = r'\$\{APP_EXE\}(?!\.new)'


class PutInPlaceWhole(unittest.TestCase):
    def test_the_program_is_never_written_over_in_place(self):
        """A power cut or a full disk half-way through would leave a program that can't start."""
        writes = [line for line in lines() if re.match(r"(File|CopyFiles|Rename|FileOpen)\b", line)]
        self.assertEqual(len(writes), 1, writes)
        self.assertRegex(writes[0], rf'^File "/oname={NEW}" ')
        install = block('Section "Install"', "SectionEnd")
        self.assertEqual([line for line in install if re.match(r"Delete\b", line) and re.search(PROGRAM, line)], [])

    def test_it_is_on_the_disk_before_it_takes_the_old_ones_place(self):
        body = block("Function PutInPlace", "FunctionEnd")
        opened = place(body, rf"CreateFileW\(.*{NEW}")
        flushed = place(body, r"FlushFileBuffers\(")
        closed = place(body, r"CloseHandle\(")
        # 9: replace what is there (1), and come back only once that is on the disk (8).
        moved = place(body, rf'MoveFileExW\(w "\$INSTDIR\\{NEW}", w "\$INSTDIR\\\$\{{APP_EXE\}}", i 9\)')
        self.assertEqual([opened, flushed, closed, moved], sorted([opened, flushed, closed, moved]))

    def test_nothing_says_the_new_version_is_installed_until_it_is(self):
        body = block('Section "Install"', "SectionEnd")
        cleared = place(body, r"^ClearErrors$")
        written = place(body, r"^File ")
        put = place(body, r"^Call PutInPlace$")
        given_up = next(at for at, line in enumerate(body) if at > put and line == "Abort")
        said = min(at for at, line in enumerate(body) if re.match(r"(WriteRegStr|WriteUninstaller|CreateShortcut)\b", line))
        self.assertEqual(cleared + 1, written)
        self.assertRegex(body[cleared - 1], rf"^Delete .*{NEW}", "one left from before is never taken for this one")
        self.assertRegex(body[written + 1], r"^(IfErrors|\$\{If\} \$\{Errors\})")
        self.assertTrue(written < put < given_up < said, (written, put, given_up, said))

    def test_a_quiet_update_that_fails_asks_nothing_and_opens_the_old_version_again(self):
        put_and_after = block('Section "Install"', "SectionEnd")
        put_and_after = put_and_after[place(put_and_after, r"^Call PutInPlace$"):]
        boxes = [line for line in put_and_after if line.startswith("MessageBox")]
        self.assertTrue(boxes)
        for box in boxes:
            self.assertIn(" /SD ", box)
        failed = block("Function .onInstFailed", "FunctionEnd")
        self.assertLess(place(failed, rf"^Delete .*{NEW}"), place(failed, r"^Call Relaunch$"))
        place(block("Function .onInstSuccess", "FunctionEnd"), r"^Call Relaunch$")
        place(block("Function Relaunch", "FunctionEnd"), r'^\$\{GetOptions\} \$R0 "/RELAUNCH"')

    def test_uninstalling_leaves_no_half_put_program_behind(self):
        body = block('Section "Uninstall"', "SectionEnd")
        self.assertLess(place(body, rf"^Delete .*{NEW}"), place(body, r"^RMDir "))


if __name__ == "__main__":
    unittest.main()
