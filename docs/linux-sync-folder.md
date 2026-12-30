# The folder on Ubuntu that syncs by itself

How the folder **OpsDesk Drive** on Ubuntu works, and what it does in unusual cases. The deciding is done by the
same engine as on Windows (`crates/drive-sync/src/engine.rs`). What is special about Linux is in
`crates/drive-sync/src/linux`.

## In short

- **All files are on the disk.** On Windows, files that were not opened yet take no space. Ubuntu has nothing
  like that, so the folder needs as much space as the drive has. You can leave folders out.
- **It is off until you turn it on.** Before that the app shows how much space it needs, and refuses if there is
  too little.
- **It works without the window,** from the moment you log in, and notes what you delete also while there is no
  connection.
- **When in doubt, a file stays.** A file that comes back is a nuisance, a file that is gone is a loss.

## Deleting

| What happens | What the folder does |
|---|---|
| You delete a file in the folder | It goes to the drive's trash, and from your other devices |
| You delete a folder, but not everything in it was here: some files had not arrived yet, a folder in it is left out here, or something in it changed elsewhere since | Only what was here is deleted. The folder comes back with the rest |
| A file is deleted on another device | The copy here goes to the desktop's trash, never straight away |
| The desktop's trash cannot take it, such as on some disks | The file stays, and the app says so |
| More than 200 items are deleted within ten minutes, or more than half of a folder with at least 20 items, here or elsewhere | Nothing of that happens until you answer. Everything else goes on |
| Something is missing for less than a second, as when a program saves by deleting first or while it is moved | It does not count as deleted |
| Something was deleted while the program was not running, such as from another system on the same computer | It comes back. Nobody saw who deleted it, or why |
| A folder is deleted elsewhere, and here are links or backup copies such as `letter.txt~` in it | They go to the desktop's trash with it. As a [snap](snap.md), the app cannot move links there, so a folder with links in it stays, and the app says why |
| The same, but with something in it that could not be stored, such as a folder that you may not read | The folder stays, and the app says why |
| The folder is gone, empty, or on a disk that is not there | Syncing stops and says so. Nothing is deleted on the server |
| You sign out | Syncing stops. All files stay where they are |
| You leave out a folder | Its files are removed here only. Anything in it that is not on the server as it is here keeps the folder here |

The folder is known by a hidden file in it, `.opsdesk-drive/folder.json`. Without that file, or with that of
another account, nothing is synced.

## Changing

| What happens | What the folder does |
|---|---|
| A file is changed here and elsewhere | The newer one is shown, the other is under **Earlier Versions** |
| A program is still writing a file | It is left for the next run. Linux says whether a program has it open for writing. If it did not write for 15 seconds, the file is stored as it is, because some programs, such as LibreOffice, keep a document open all the time. It is compared once more when the program is done |
| A program saves by writing a new file and putting it in the old one's place | It is taken for a new version of the same file |
| A program keeps the old file under a backup name, such as `letter.txt~` | The new one is the next version, the backup stays here |
| A new version arrives for a file that you changed a moment ago | Yours stays, and both are kept |
| The disk is full, or nearly | Nothing is replaced. What is there stays as it is, the app says so, and the download is tried again. 200 MB, or 2 % of a small disk, are always left free |
| The computer stops in the middle | A file is either the old one or the new one, never half of one |

A new version is downloaded beside the file, compared with the hash that was stored with it, and then changes places
with the old one in one step. If the old one turns out to have been changed in that moment, they change places
again.

## After the server was put back from a backup

The server then shows an older state than this computer has seen. Nothing syncs until you have decided in the app.
If you go on with the older copy, what is newer here stays and is stored again.

## Names and unusual files

| What | Rule |
|---|---|
| `Report.txt` and `report.txt` in one folder | Both are stored. A device that cannot have both, such as a Windows PC, shows one of them with a number |
| Names that Windows cannot have, such as `10:30.txt` | Stored as they are. Other devices show `10_30.txt` |
| Names of more than 240 bytes from other devices | Shortened here, with their ending. The stored name stays |
| Names that are not valid text | Left out, and the app names them |
| Folders called `.opsdesk-drive`, or `.Trash-1000` and the like at the top, such as from a copied disk | They belong to this program and to the desktop. Stored ones are left alone and not shown here |
| Symbolic links | Left out and never followed. So nothing outside the folder is ever read or changed. If a synced folder is replaced by a link, it stays on the server as it was |
| Pipes, sockets and devices | Left out |
| Two names for the same file (hard links) | Stored as two files |
| Another disk that is mounted inside the folder | Left out |
| Permissions, and who owns a file | Not stored. A file that is replaced keeps the permissions that it had |
| Files that cannot be read | The app names them. Everything else goes on |
| Temporary files, such as `*.tmp`, `*.part` and `~$…` | Not stored, as on Windows |
| What programs on Linux leave around, such as `letter.txt~`, `.letter.txt.swp` and `.goutputstream-…` | Not stored either, unless it was stored from another device |

## Which disks

The folder has to be on a disk that can swap two files in one step, tells one file from another, and reports
changes: ext4, Btrfs, XFS, F2FS, ZFS and tmpfs. The app tries it before it turns syncing on. Network drives, and
disks in a format from Windows such as FAT, exFAT and NTFS, are refused with a reason.

## How it runs

A program of its own, `opsdesk-drive-sync`, does the work. The desktop (systemd) starts it at login, starts it
again if it ever fails, and gives everything that you work with the first turn. On a desktop without systemd, the app
starts it, so syncing begins when you open the app. It is safe to stop it at any
moment. There is never more than one for a folder, also if the app is installed twice. The app asks it once a second how it is going, over a socket that only you can
open. What went wrong in detail is in the desktop's log: `journalctl --user -u opsdesk-drive-sync`.

It keeps this in `~/.local/share/opsdesk-drive/sync`, readable only for you: which file belongs to which stored one, what it
looked like when it was last synced, what you deleted and is not deleted on the server yet, and your choices. The
sign-in stays in the keyring.

If the app came from the Snap Store, some of this is done in another way. [What is different in a snap](snap.md) has the
list.

## How it is tested

`cargo test -p drive-sync --test linux_folder -- --ignored` syncs real folders through a real server. It needs
PostgreSQL (`DATABASE_URL`) and `strace`. With `TEST_BIN=desktop`, files go to the trash as they do in a snap. Besides everyday use and all the cases above, it

- kills the program at the first, second, third… time that it moves, removes, writes or flushes a file, and at random
  moments,
- lets each of these steps fail as on a full and on a broken disk,
- changes two folders at random, and looks for every text that was ever saved.

After each of these, both folders have to be the same, and nothing that was saved may be missing from the files, their
earlier versions and the trash. What no test here does is cut the power: for that, only the order in which things are
written speaks, which is explained in `crates/drive-sync/src/linux/notes.rs`.
