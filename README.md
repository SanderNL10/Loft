<div align="center">
  <img src="app/assets/icon.png" width="88" height="88" alt="Loft icon" />
  <h1>File Manager - Loft</h1>
  <p><strong>Disk space analyzer for Windows 10 and 11.</strong><br />
  See what takes up space, what it is, and whether it can go.<br />
  One portable <code>.exe</code>, no installer. Free and open source.</p>

  <p>
    <a href="https://sourceforge.net/projects/loft/files/latest/download"><img src="https://img.shields.io/badge/Download-SourceForge-111111?style=flat-square&logo=sourceforge&logoColor=white" alt="Download Loft from SourceForge" /></a>
    <a href="https://github.com/SanderNL10/Loft/releases/latest"><img src="https://img.shields.io/badge/Mirror-GitHub_Releases-111111?style=flat-square&logo=github&logoColor=white" alt="GitHub Releases mirror" /></a>
    <a href="https://discord.gg/AxVB3JEEbJ"><img src="https://img.shields.io/badge/Discord-Kite_Software-5865F2?style=flat-square&logo=discord&logoColor=white" alt="Join the Kite Software Discord" /></a>
    <a href="https://github.com/SanderNL10/Loft/releases/latest"><img src="https://img.shields.io/github/v/release/SanderNL10/Loft?style=flat-square&color=222222&label=Release" alt="Latest release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-222222?style=flat-square" alt="MIT license" /></a>
  </p>

  <br />
  <img src="docs/images/folders.png" width="860" alt="Loft showing the biggest folders as boxes, and every folder and file sorted by size" />
</div>

---

## Download

| Your PC | File | SourceForge | Mirror (GitHub) |
| :--- | :--- | :--- | :--- |
| Windows 10/11 x64 | `Loft.exe` | [Download](https://sourceforge.net/projects/loft/files/latest/download) (default) | [Latest release](https://github.com/SanderNL10/Loft/releases/latest) |
| Windows 11 on ARM64 | `Loft-arm64.exe` | [Files, newest version folder](https://sourceforge.net/projects/loft/files/) | [Latest release](https://github.com/SanderNL10/Loft/releases/latest) |

Run it directly. Settings are kept in `%APPDATA%\Loft`, so the `.exe` can live anywhere, also on a USB stick. The first start adds Loft to the Start menu, Windows search and Installed apps, with a copy of its own in `%LOCALAPPDATA%\Programs\Loft`. You can move, rename or delete the file you downloaded, and Loft stays in the Start menu. *Uninstall* under Installed apps removes that copy again.

> Windows SmartScreen may warn, because the `.exe` is not signed (*More info → Run anyway*). Every release has checksums in `SHA256SUMS.txt`.

---

## Features

**See it**
- **Shelf:** your biggest folders as boxes, as wide as the space they take. Click one to open it.
- **Folders:** every folder and file sorted by size, with a bar that shows what kind of files are inside
- **Map:** the whole drive as a treemap that zooms into folders
- **Kinds:** how much videos, games, apps, pictures and other kinds take. Pick one to see its largest files, or to bring it out on the map.
- **Grew since:** scan the same drive again on a later day and Loft shows which folders grew

**Understand it**
- **What is this:** which program or game a folder belongs to and where to uninstall it, and a plain answer for well-known files and folders, such as `hiberfil.sys`, `WinSxS` or `node_modules`
- **Knows it from the inside:** recognizes games, projects, Minecraft worlds, browser profiles and series by what is in them, and shows how it knows
- **Details:** length and dimensions of media, what a ZIP holds, when you last played a game, and which site a file came from
- **Not needed anymore:** points out unplayed Steam games, data of removed programs, old installers and archives that are already unpacked
- **Largest files**, sorted by size, date or name
- **Duplicates**, found by their content and not only by name
- **Search** by name, path, type (`.mp4`) or size (`>1gb`)

**Free it**
- **Cleanup** empties the Recycle Bin and old temporary files, and lists large leftovers worth a look
- **Delete Contents** empties a folder and keeps the folder itself
- **Undo** after every delete, and **Recently Deleted** to restore things from the Recycle Bin later
- **Stubborn files:** names the program that has a file open, and as administrator deletes what permissions lock out
- Move to the Recycle Bin or delete, open, show in Explorer, open in Terminal, copy the path, export to CSV

**Every drive**
- NTFS, FAT32, exFAT and ReFS, on GPT and MBR disks, USB drives and network drives
- **Fast scan** reads the file list of an NTFS drive directly. It is on by default and needs administrator rights. Say no, or turn it off in Settings, and the normal scan runs.

<div align="center">
  <table>
    <tr>
      <td align="center"><img src="docs/images/map.png" width="420" alt="Loft map of a drive" /><br /><sub>Map</sub></td>
      <td align="center"><img src="docs/images/start.png" width="420" alt="Loft start page with drives as folders that fill up" /><br /><sub>Drives</sub></td>
    </tr>
    <tr>
      <td align="center"><img src="docs/images/largest.png" width="420" alt="Loft list of the largest files" /><br /><sub>Largest files</sub></td>
      <td align="center"><img src="docs/images/cleanup.png" width="420" alt="Loft cleanup page" /><br /><sub>Cleanup</sub></td>
    </tr>
  </table>
</div>

---

## Safe by default

- Loft always asks before it removes something, and uses the Recycle Bin unless you choose otherwise.
- Files that Windows needs get a clear warning, and the Delete button works after 10 seconds. Whole drives, and folders such as Windows, System32, Users and Program Files themselves, cannot be deleted from the app.
- A duplicate that changed since the scan is left alone. A folder goes with everything that is in it at that moment.
- Loft goes online only to check for a new version on SourceForge. It installs one only when you click Update, after comparing it with the SHA-256 checksum on GitHub. You can turn the check off in Settings.

---

## Build from source

You need:

1. Windows 10 or 11
2. [Rust](https://rustup.rs), the stable MSVC toolchain
3. [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/) 2022 or newer with the C++ workload. Add the MSVC ARM64 tools to build for ARM64.

Then run one of these in the project folder. `Loft.exe` and `Loft-arm64.exe` land next to `Build.bat`. Without an option it asks what to build.

```bat
Build.bat x64
Build.bat arm64
Build.bat both
```

`Build.bat` runs the tests first. `Build.bat clean` removes the build cache.

`Loft.exe` in this folder is the same file as the one in the [newest release](https://github.com/SanderNL10/Loft/releases/latest). To check your download, compare its SHA-256 with `SHA256SUMS.txt`:

```powershell
Get-FileHash Loft.exe
```

---

## How it is built

A native Rust program with a [Slint](https://slint.dev) window. Nothing runs in a browser.

| Folder | What is in it |
| :--- | :--- |
| [`core/src/scan`](core/src/scan) | Finds drives and scans them: the normal scan, and the reader for the NTFS file list |
| [`core/src/index.rs`](core/src/index.rs) | The scanned tree, small enough to keep millions of files in memory |
| [`core/src/treemap.rs`](core/src/treemap.rs) | Lays out and draws the map |
| [`core/src/known.rs`](core/src/known.rs) | What well-known files are, and whether they can go |
| [`core/src/shape.rs`](core/src/shape.rs) | What a folder is, judged by what is in it |
| [`core/src/media.rs`](core/src/media.rs) | Length, dimensions and other details from inside files |
| [`core/src/ops.rs`](core/src/ops.rs) | Removing files, and every check before that |
| [`core/src/recent.rs`](core/src/recent.rs) | The Recently Deleted history |
| [`core/src/updater`](core/src/updater) | Finds new versions, verifies them, and puts the old one back if the new one cannot be started |
| [`app/src`](app/src) | Connects the window to the core |
| [`app/ui`](app/ui) | The design in Slint, one file per page |
| [`tools/build.ps1`](tools/build.ps1) | What `Build.bat` runs |

Found a file Loft should know about? Add a line to [`known.rs`](core/src/known.rs) or tell us on [Discord](https://discord.gg/AxVB3JEEbJ).

---

## License

Free and open source under the [MIT license](LICENSE).

The text font is a cut of [Inter](https://rsms.me/inter/), under the [SIL Open Font License](app/assets/fonts/OFL.txt).

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" height="44" alt="Made with Slint" /></a>
