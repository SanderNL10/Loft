Loft 1.2.1 is calmer, smaller and safer.

### Improved
- **Calmer sounds:** One soft, low sound when a scan, a removal or a cleanup is over, and a lower one when something did not work. Buttons, tabs, questions and starting a scan are silent now
- **Smaller:** The `.exe` takes less space
- **Simpler source code:** The main folder has `Build.bat`, and the `.exe` with its checksums to compare with the download

### Fixed
- **Planted DLL files:** A harmful DLL in the same folder, such as Downloads, could be loaded when Loft started, also with administrator rights. Windows parts now only come from Windows itself
- **Planted programs:** Links and Uninstall start programs of Windows by their full place, so another program with the same name cannot take over
- **Deleting as administrator:** Another program could swap a folder for a link at the right moment, and make Loft delete or restore something somewhere else. Loft now checks the real place of every item right before it goes
- **Administrator window:** It does not update itself, show Properties or write to your Start menu any more, because other programs could misuse that. Open Loft normally for those
- **Safer updates:** The checksum of a new version comes from GitHub and the file from SourceForge, so nobody can fake an update by changing only one of them
- **Packages:** Updated, with fixes for three known problems in packages for Linux that are not in the `.exe`
