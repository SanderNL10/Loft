# Changelog

## 1.2.1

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

## 1.2.0

### New
- **Knows folders by what is inside:** Games made with Unity, Unreal Engine, Source, Godot and more, projects in 14 languages and tools, Minecraft worlds, browser profiles, virtual machines, phone backups, series, camera photos and screenshots
- **Explains what is deep inside:** A file in a project, game or world says what it belongs to, also many folders down
- **Unplayed games:** Cleanup points out Steam games you have not played for half a year
- **Left over data:** Cleanup points out settings of programs that are gone, when nothing in them changed for a year
- **Installers you no longer need:** Loft recognizes downloaded installers of programs that are already on your PC
- **Unpacked archives:** Says so when a ZIP, 7Z or RAR is next to the folder that came out of it
- **Details:** Length and dimensions of videos, pictures and sound, the camera and day of a photo, how much is in a ZIP, the version of a program, when you last played a game, and which site a file was downloaded from
- **Known from:** Every answer says what gave it away, such as "Steam's list of games" or "what is inside"
- **Every folder has an answer:** When nothing else is known, Loft says what takes the most space in it

### Changed
- **Better names:** Google Chrome and Mozilla Firefox instead of Google and Mozilla, and the tools that keep a folder such as `.codex` or `.lmstudio`
- **More warnings:** Saved games, browser profiles and the history of a project now say that you can lose something, also for single files in them
- **Side panel:** Wider, and scrolls when a small window has no room for all details

### Fixed
- **Website data:** What a website keeps in Firefox was called a copy that is safe to delete, but it can hold offline work
- **Ubisoft:** The folders of Ubisoft Connect itself were called games

## 1.1.0

### New
- **One window:** Opening Loft again brings up the window that is already open
- **Delete almost anything:** Loft no longer refuses files of Windows, drivers and boot files. It warns that your PC may stop working, and the Delete button works after 10 seconds
- **Names of programs:** Loft reads what is installed and says what a folder belongs to, such as "Part of Counter-Strike 2, a Steam game", with where to uninstall it. It knows Steam, Epic, Xbox, GOG, EA, Ubisoft, Riot, the Microsoft Store and installed programs
- **Looks inside files:** Shows the name and maker of a program file, and what a file without a familiar ending really is
- **Program data:** Tells settings from caches in AppData, and names the program they belong to
- **More on Cleanup:** Finds caches of browsers and apps, build files of Rust, Unity, Python and web projects, and leftovers of drivers and Windows upgrades
- **More file types:** Over 140 more file endings, and games and programs have their own folder icon
- **Only copies:** Warns about what you cannot get back: password databases, virtual disks, Outlook mail, SSH keys and crypto wallets

### Changed
- **Program Files:** You can delete what is in it. Loft says how to uninstall it properly first
- **Recycle Bin:** What does not fit no longer stops the rest. Loft asks about it afterwards
- **Main folders:** Drives, and folders such as Windows, System32, Users and Program Files themselves, still cannot be deleted. What is in them can

### Fixed
- **Changed files:** A file that a program wrote to after the scan can be deleted. Duplicates are still checked strictly
- **Locked by permissions:** As administrator, Delete permanently also works on files that Windows keeps everyone out of. Without those rights, Loft offers to restart as administrator
- **In use:** Loft names the program that has the file open
- **Partly locked:** Delete permanently removes everything else in it and says how many items are left
- **Difficult names:** Very long paths, read-only files, and names that end in a dot or a space can be deleted permanently
- **Missing button:** Move to Recycle Bin was hidden for some folders, such as `.git`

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
