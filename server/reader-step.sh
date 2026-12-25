#!/bin/bash
# Writes the lyric reader's file for the Nexus server. Run it by hand on the machine the server runs
# on, as root (Unraid's own terminal is), and type the answers one at a time:
#
#     bash reader-step.sh
#
# What it does, and all it does:
#   1. It asks for Aurral's address as the Nexus server has it, the reader's user name and password in
#      Aurral, and a folder that is there already. All of it is typed here. The password is not shown while you type it.
#   2. It writes one file, `nexus-lyrics-reader`, into that folder, which only the Nexus server (user
#      65532) may read. Where there is one already, it asks before replacing it.
# It asks nobody else, sends nothing, keeps no log, and never prints the password. It does not touch
# Aurral, the Nexus server, its folders or its containers. The README says how to do the same by hand.

set +xva                            # not even when somebody runs it with `bash -x`
unset -v address name password again folder answer file made other history
set -u
export LC_ALL=C
umask 077                           # closed to everybody else before anything is written
PATH=/usr/sbin:/usr/bin:/sbin:/bin

stop() { printf '%s\nNothing was written.\n' "$1" >&2; exit 1; }

[ $# -eq 0 ] || stop "Start it without anything after its name: it asks for what it needs."
[ -t 0 ] || stop "It takes its answers from the keyboard only."
[ "$(id -u)" = 0 ] || stop "It must run as root, to give the file to the server's user."

other="Use a folder on a disk or pool of this machine, not on the flash drive or a network share."
made=
trap 'stty echo 2>/dev/null; [ -z "$made" ] || rm -f -- "$made"' EXIT
trap 'printf "\nStopped. Nothing was written.\n"; exit 130' INT TERM HUP

echo "This writes the file with which the Nexus server reads lyrics and sound details from Aurral."
echo "Use an Aurral user made for this alone, who is not an admin."
echo

read -r -p "Aurral's address, exactly as in NEXUS_MUSIC_SERVER [http://aurral:3001]: " address || exit 1
address=${address:-http://aurral:3001}
[[ $address =~ ^https?://[A-Za-z0-9.:_-]+$ || $address =~ ^https?://\[[0-9A-Fa-f:.]+\](:[0-9]+)?$ ]] ||
  stop "That is not an address like http://aurral:3001, with nothing after it, not even a slash."

read -r -p "The reader's user name in Aurral: " name || exit 1
[[ $name =~ ^[A-Za-z0-9._+-]{1,64}$ ]] ||
  stop "The Nexus server can only use a name of letters, numbers, dots, underscores, plus signs and dashes, 64 at most. Give the reader's user in Aurral such a name."

IFS= read -r -s -p "The reader's password in Aurral (not shown): " password || exit 1; echo
[ -n "$password" ] || stop "The password is empty."
[ ${#password} -le 1024 ] || stop "The password is longer than 1,024 characters."
[[ $password != *[[:cntrl:]]* ]] || stop "The password has a key in it that is no character, such as an arrow."
IFS= read -r -s -p "The same password again: " again || exit 1; echo
[ "$password" = "$again" ] || stop "The two are not the same."
unset -v again

echo "The folder for the file: one that is there already, outside the server's data and state folders."
read -r -p "Its whole path, for example /mnt/cache/appdata/nexus: " folder || exit 1
[[ $folder == /?* && $folder != *[[:cntrl:]]* ]] || stop "That is not a whole path: it starts with /."
folder=${folder%/}
[ -d "$folder" ] || stop "There is no folder $folder. Look at the path letter by letter, and that its disk or pool is there: Unraid's Main page shows their names. This makes no folder itself."
case $(stat -f -c %T -- "$folder") in
  tmpfs | ramfs | rootfs) stop "$folder is in this machine's memory, not on a disk: the file would be gone after a restart. Use a folder on a disk or pool." ;;
esac
if [ -e "$folder/nexus.db" ] || [ -e "$folder/kept" ]; then
  stop "$folder is the server's data or state folder. Use the folder they are in, or another."
fi
file=$folder/nexus-lyrics-reader
if [ -d "$file" ] && [ ! -L "$file" ]; then
  stop "$file is a folder. Docker makes one when the file is not there yet. Stop the Nexus server, remove that folder, and run this again."
fi
if [ -e "$file" ] || [ -L "$file" ]; then
  read -r -p "$file is there already. Replace it? Type yes: " answer || exit 1
  [ "$answer" = yes ] || stop "It stays as it was."
fi

# The two signs JSON has a meaning for. Only the shell itself handles the password: it is never in
# the line of a program that others could see.
password=${password//\\/\\\\}
password=${password//\"/\\\"}
made=$(mktemp "$folder/.nexus-lyrics-reader.XXXXXX") || stop "The file could not be written in $folder. $other"
printf '{"internal":"%s","name":"%s","password":"%s"}\n' "$address" "$name" "$password" > "$made" ||
  stop "The file could not be written in $folder. Is the disk full? $other"
unset -v password
chown 65532:65532 -- "$made" && chmod 0400 -- "$made" ||
  stop "The file could not be given to the server's user in $folder. $other"
mv -fT -- "$made" "$file" || stop "The file could not be put in its place in $folder. $other"
made=

echo
echo "Written: $file"
echo "Now give it to the Nexus container as /run/secrets/nexus-lyrics-reader, read only (the README has the steps),"
echo "or restart the container if it has it already. Then look at Aurral, Lyric search on the admin page."
