# A desktop app for Ubuntu: the plan

Written on 29 December 2026. A first version is in the folder [`linux`](../linux/README.md). It is released with version 1.1.

## In short

- **What:** a real Ubuntu app, in Ubuntu's own window style. Not a website in a window.
- **First:** sign in, and do everything with files that people do every day. **Files** is the first page and stays a page of its own.
- **Then:** the **Photos** page, by month and day, with albums.
- **Then:** share links, file requests and everything about the account and the people on the server.
- **Then:** the folder that syncs by itself. What it does in which case is in [its own document](linux-sync-folder.md).
- **How people get it:** a `.deb` file from GitHub, as with the Android app. Later Ubuntu's own updater can keep it up to date.
- **Works on:** Ubuntu 24.04 and newer.
- **Costs:** no fees. The big piece of work is the sync folder, not the window.

## What it does, and in which order

| Step | What people get | How much work |
|---|---|---|
| **1. Files** | Sign in, also with a two-step code. The link of an invitation opens the app, and there is one page to fill in. Folders, search by name, sorting, open, save, upload by button or by dropping files and whole folders, new folder, rename, move, star, trash with Undo | Done, and tried on Ubuntu 24.04 and 26.04 |
| **2. Photos** | Photos and videos by month and day, memories, the same albums as on the phone, a viewer with zoom and details | Done, and tried in the same way. Videos open in Ubuntu's own player, and their small pictures come from the phone |
| **3. Everyday extras** | Share links, file requests, earlier versions, the date of a photo, forgotten password, two-step sign-in, storage and devices, people on the server and its state | Done, and tried in the same way. Not there: the list of recent changes, and the 30-day charts for the admin |
| **4. Sync folder** | A folder **OpsDesk Drive** in the file manager that is always the same as on your other devices | Done, and tried in the same way. All files are on the disk, with a choice of folders. It should be looked at by somebody else before real files go into it |
| **5. File manager** | Small marks on synced files, and **Copy share link** in the right-click menu of Nautilus, Ubuntu's file manager | Small |
| **6. Photo backup** | Folders such as **Pictures** go to the drive by themselves | Small |
| **7. Search by what a photo shows** | "Dog on a beach", worked out on the computer itself | Medium. It needs the recognition model (a large download) and the program that runs it |

**Why the sync folder is the largest step.** On Windows, the system itself shows files that are not on the PC yet and fetches them when they are opened. Ubuntu has no such thing. There are two ways:

1. **Everything is on the disk.** Simple and reliable, and most of our sync engine (`crates/drive-sync`) can be used as it is. It needs as much space as the drive has, unless people choose which folders they want.
2. **Files are fetched when they are opened.** Saves space, but the app has to pretend to be a disk. That is much harder to get right, and mistakes there can cost people files.

The app does it the first way, with a choice of folders. The second is only worth it if people ask for it.

## How it is made

- **In Rust, with GTK 4 and libadwaita.** These are the building blocks of Ubuntu's own apps. Light and dark, large text, screen readers and touch come with them.
- **One core for all apps.** Encryption, sign-in, uploads and downloads are the same code as on Windows and Android (`crates/drive-ffi`). Nothing about the encryption was written again.
- **The sign-in is in Ubuntu's keyring,** the safe that opens when you log in to the computer. It is never in a file. If there is no keyring, the app asks for the password each time.
- **It talks only to your own server.** No telemetry. A look for new versions on GitHub would be the only exception. It is not in this version, and the privacy policy has to name it first.
- **Opened files are copies.** Opening a PDF puts a readable copy in a private folder until the app closes. The copy cannot be changed, so that nobody edits something that is then lost. Editing in place comes with the sync folder.

## Which Ubuntu

| Ubuntu | GTK | libadwaita | Looked after until |
|---|---|---|---|
| 24.04 LTS | 4.14 | 1.5 | May 2029 |
| 26.04 LTS | 4.22 | 1.9 | May 2031 |
| 26.10 | 4.24 | 1.10 | July 2027 |

*([GTK](https://packages.ubuntu.com/search?keywords=libgtk-4-dev&searchon=names&suite=all&section=all) and [libadwaita](https://packages.ubuntu.com/search?keywords=libadwaita-1-dev&searchon=names&suite=all&section=all) in Ubuntu, [how long Ubuntu versions last](https://ubuntu.com/about/release-cycle). Looked up on 29 December 2026.)*

The app uses only what 24.04 has, and is built there, so one package fits all three. Asking for 26.04 would allow a few newer building blocks, but would leave out everybody who has not updated yet. Ubuntu 22.04 is too old: its libadwaita lacks the windows that the app is made of.

The Rust side uses `gtk4` 0.11.5 and `libadwaita` 0.9.2, the newest on [crates.io](https://crates.io/crates/gtk4).

## How people get it

| | `.deb` from GitHub | Flatpak | Snap |
|---|---|---|---|
| **For the person** | Download, double-click, install | One command first, as Ubuntu has no Flatpak by itself | Easiest: found in Ubuntu's App Center |
| **Updates** | By hand at first. By itself once we have our own package source | By itself | By itself |
| **Sync folder, marks in the file manager** | Possible | Fenced off from the rest of the computer, so hard | The same |
| **Rules of the shop** | None | [Flathub](https://docs.flathub.org/docs/for-app-authors/requirements) wants to know which parts an AI wrote, allows none in its packaging files, and may refuse an app for it | A Snap Store account, and permissions to ask for |
| **Fits our licence** | Yes | Yes | Yes |

**I suggest the `.deb`.** It is the only one that will not be in the way of the sync folder, and it fits the rule that new versions come from GitHub. It is also the least work.

In two steps:

1. The `.deb` is attached to each release on GitHub, next to the Android app.
2. Later, a small package source of our own, which is just a few files on a website. After that, new versions come with Ubuntu's normal updates. It needs a signing key that must never be lost, as with the Android app. [Debian describes how](https://wiki.debian.org/DebianRepository/UseThirdParty).

A Snap can come later, for people who only look in the App Center. *It came first: on 30 December 2026 you asked for it, and the sync folder turned out to work in it. [How it is built and what is different](snap.md).*

## What is still missing

1. Some days of use on a real desktop. So far it ran on an invisible screen, in Ubuntu 24.04 and 26.04, where a script clicked and typed. On Wayland, Ubuntu's normal way to draw windows, only the start was tried. Ubuntu's own windows for choosing files, and listening with the screen reader, were not part of that.
2. A privacy policy for Linux: what the app keeps on the computer, in the same words as for Windows.

## Libraries and their licences

GTK, GLib, Pango, GdkPixbuf and libadwaita are under the LGPL. That allows apps with any licence, as long as people can swap the library. We use the copies that come with Ubuntu and put none into the package, so this holds. The Rust parts (gtk-rs, libadwaita-rs, oo7, and qrcode for the code to scan) are under the MIT licence. The app names all of them under **About**.

Ideas came from Nautilus, Loupe, Immich and Nextcloud, but no code.
