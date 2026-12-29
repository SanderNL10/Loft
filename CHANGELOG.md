# Changelog

## 1.0.2

### Fixed
- **Start menu:** Loft stays in the Start menu and search when you move, rename or delete the file you downloaded. It keeps a copy of its own for that
- **Uninstall:** Removes that copy too, not only the entry in Installed apps

## 1.0.1

### New
- **Undo:** After every delete, a message with an Undo button stays for 5 seconds
- **Recently Deleted:** Lists what Loft deleted, how long it stays there, and restores it from the Recycle Bin
- **Delete Contents:** Right-click a folder to empty it and keep the folder itself
- **History time:** Keep Recently Deleted for 1 hour, 24 hours, 7 days or 30 days, in Settings
- **Windows app:** Opening Loft once adds it to the Start menu, Windows search and Installed apps

### Changed
- **Fast scan:** Now on by default for NTFS drives. Turn it off in Settings if you do not want the administrator question
- **Faster reading:** The fast scan skips unused records and needs less memory work for each file
- **Build.bat:** Shows a menu, builds x64 and ARM64 side by side, and puts the exes in the main folder

### Fixed
- **Network drives:** The fast scan no longer asks for administrator rights on network drives, where it cannot work
- **Leftover records:** The fast scan no longer reads the unused end of the file list, which can hold old data
- **Missing sizes:** The fast scan counted files with extended attributes, such as many Windows files, as taking no space
- **Hard links:** The fast scan counts a file with many names under the same name every time
- **Deleted for good:** Loft now says so when Windows deletes something without using the Recycle Bin

## 1.0.0

The first version. See its [release notes](https://github.com/SanderNL10/Loft/releases/tag/v1.0.0) for everything in it.
