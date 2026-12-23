#!/bin/bash
# Fetches the sounds the app plays MIDI with, for the installer and the Mac download to bring (Solomon, 23 Dec 2026):
# GeneralUser GS, S. Christian Collins' free General MIDI SoundFont, and its licence, which lets software bring it.
#
#   installer/midi-sounds.sh <folder>
#
# From the maker's own repository at one fixed version, and only the files with these fingerprints are kept. It's 31 MB,
# so it isn't in this repository. The app looks for it as sounds/GeneralUser-GS.sf2 (mo_app::midi::brought_soundfont).
# To take a newer version: change the commit and both fingerprints below, and listen to a few parts first.
# Runs on GitHub's Windows (Git's bash) and Mac machines. Plain ASCII; bash 3.2.
set -euo pipefail

folder=${1:?"the folder to put them in"}
from=https://raw.githubusercontent.com/mrbumpy409/GeneralUser-GS/684543d5e5efaef08d02be50dcda8d552478fa60

fingerprint() { if command -v sha256sum > /dev/null; then sha256sum < "$1"; else shasum -a 256 < "$1"; fi | cut -d ' ' -f 1; }

fetch() { # fetch <path there> <name here> <fingerprint>
    local to="$folder/$2"
    if [ -f "$to" ] && [ "$(fingerprint "$to")" = "$3" ]; then
        echo "$2 is here already"
        return
    fi
    curl --fail --silent --show-error --location --retry 5 --retry-all-errors --max-time 600 -o "$to.part" "$from/$1"
    local got
    got=$(fingerprint "$to.part")
    [ "$got" = "$3" ] || { echo "$2 isn't the file expected: its fingerprint is $got, not $3"; exit 1; }
    mv "$to.part" "$to"
    echo "$2 fetched"
}

mkdir -p "$folder"
fetch GeneralUser-GS.sf2 GeneralUser-GS.sf2 9575028c7a1f589f5770fccc8cff2734566af40cd26ed836944e9a5152688cfe
fetch documentation/LICENSE.txt GeneralUser-GS-licence.txt 7b32efefdf95ce38a043799f0659853ddc00fbaa14d8c50f0aca16b9b8b405be
