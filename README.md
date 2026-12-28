<div align="center">

<img src="assets/icons/aionpak-256.png?v=2" width="112" alt="">

# Aion Pak

**Open, extract, edit and repack the `.pak` archives of the Aion client.**

[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-lightgrey)

**Download:** [Windows (aionpak.exe)](https://github.com/beyond-aion/aion-pak/releases/latest/download/aionpak.exe) ·
[Linux (aionpak-linux)](https://github.com/beyond-aion/aion-pak/releases/latest/download/aionpak-linux) ·
[all files](https://github.com/beyond-aion/aion-pak/releases/latest)

<img src="assets/screenshots/browse-dark.png" width="820" alt="Aion Pak showing the quest dialogs of Dialogs.pak, with a decoded preview of one of them">

</div>

Aion Pak unpacks and repacks the `.pak` archives of the Aion client. It decrypts and decodes the client's XML and
HTML into plain text you can edit, and packs your changes back.

- **Browse** folders and archives with previews for text, XML, textures, sounds, 3D models and fonts.
- **Extract** one archive or the whole client, with XML and HTML as readable text.
- **Search** the text of every file of an archive or of the whole client, compiled XML included, without
  extracting anything.
- **Pack your changes back.** Files you did not touch are copied as they were, so the game sees the same
  archive apart from your edits.
- **Check and compare** archives, or two whole clients.
- **Speed up the game's start** by merging the archives it loads into a few large ones.

## Getting started

1. Download [`aionpak.exe`](https://github.com/beyond-aion/aion-pak/releases/latest/download/aionpak.exe) on
   Windows or [`aionpak-linux`](https://github.com/beyond-aion/aion-pak/releases/latest/download/aionpak-linux)
   on Linux (make it executable with `chmod +x aionpak-linux`). Nothing to install.
2. Start it and drop a `.pak` file, or your client's folder, onto the window.
3. Press **Extract all**. Leave **Decode XML and HTML** on to get readable text.
   If names conflict, **Replace** overwrites the listed files, **Skip** extracts only missing files, and
   **Cancel** stops before writing anything. Skipping keeps existing manifests and leaves partially extracted
   archives without a new manifest. Use a separate, empty folder if you plan to pack the result.
4. Edit what you need.
5. Open **Pack**, choose the extracted folder and the archive to write, and press **Pack**. If you extracted
   the whole client, choose **Whole client tree** instead.

Keep the small `.aionpak` file that extraction writes next to the files: Pack uses it to rebuild the archive
the same way. The game ignores it.

<img src="assets/screenshots/pack-light.png" width="820" alt="The Pack screen in the light theme">

For a small change there is no need to unpack anything: double-click a file in Browse, change it and save. Aion Pak
then offers to write it back into the archive, and keeps the archive as it was as `.pak.bak`.
You can also drag files and folders from Browse straight into a folder or onto the desktop (on Linux, in a Wayland
session).

With an archive open in **Browse**, drop files onto the window to add them to the current archive folder.
For a folder or another `.pak`, choose **Open** to browse it or **Add to archive** to include it. Folders keep their
names and subfolders, including empty folders. Symbolic links and Windows junctions are skipped.
New files are stored as supplied. Replacing XML or HTML restores the original archive
format just like saving from the editor. A conversion error cancels the entire update; a damaged
entry is replaced with the new file as supplied. **Replace** overwrites
the listed entries, **Skip** adds only new files, and **Cancel** leaves the archive untouched. The first
`.pak.bak` backup is kept.

To find where something is defined, open **Search**, choose the client folder and type the text. Every line that
has it is listed by archive and file; click one to see the file in Browse, or right-click it and choose
**Open / Edit** to change it in your editor.

<img src="assets/screenshots/search-dark.png" width="820" alt="The Search screen listing the lines of the client's XML that mention Kaisinel">

## Good to know

- **Windows may warn** "Windows protected your PC" on the first start, as the program is not code-signed yet.
  Choose **More info → Run anyway**. You can check the file against `SHA256SUMS.txt` from Releases first.
- **Close the game** before Optimize. Applying it moves the replaced archives to a backup folder, and
  **Undo** puts them back.
- **XML goes back compiled**, the form the game loads fastest. Choose *as in the source archive* to keep each
  file in the form it came in.

## Command line

Give `aionpak` a command and it runs without the window:

```sh
aionpak extract Data/skills/skills.pak -o skills -d     # unpack, XML as text
aionpak pack    skills -o Data/skills/skills.pak        # pack it back
```

The commands are `list`, `extract`, `pack`, `repack`, `decode`, `encode`, `search`, `verify`, `compare` and
`optimize`; `aionpak <command> --help` explains each with an example. For servers and scripts, Releases also carry
`aionpak-cli`, the same without the window. Command-line extraction still requires an explicit `--force` for a
non-empty archive destination. For a tree, this replaces each matching `.pak/` folder including its extra files.

## Building

See [BUILDING.md](BUILDING.md).

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). The bundled fonts (IBM Plex, Cinzel) are under the SIL Open Font
License.
