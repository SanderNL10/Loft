Loft 1.0.1 brings back what you deleted, scans fast by default and shows up in Windows like any other app.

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

### Downloads
- **`Loft.exe`**: Windows 10 and 11, x64
- **`Loft-arm64.exe`**: Windows 11 on ARM64
- **`SHA256SUMS.txt`**: checksums
