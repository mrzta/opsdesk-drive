# The Ubuntu app in the Snap Store

The app is in the store as `opsdesk-drive`. New versions reach people by themselves, within a day.

## Build

On Ubuntu, with `sudo snap install snapcraft --classic`:

```sh
snapcraft pack
```

The recipe is `snap/snapcraft.yaml`. The version there is the one that the app shows: set it to that of the release.

## Try

```sh
sudo snap install --dangerous ./opsdesk-drive_VERSION_amd64.snap
opsdesk-drive
```

`--dangerous` only means that the file is not signed by the store. If something does not work, this shows what the
system did not allow: `sudo dmesg | grep DENIED | grep opsdesk`.

## Upload

```sh
snapcraft login
snapcraft upload --release=candidate ./opsdesk-drive_VERSION_amd64.snap
sudo snap refresh --channel=candidate opsdesk-drive     # try what the store hands out
snapcraft release opsdesk-drive REVISION stable         # now everybody gets it
```

If a version turns out to be bad, `snapcraft release opsdesk-drive OLD_REVISION stable` takes everybody back.

The texts on the store page come from the recipe with each release to stable, until somebody changes them by hand on
<https://snapcraft.io/opsdesk-drive/listing>. The pictures (from `linux/screenshots`) and the categories are only set
there.

## What is different in a snap

It runs fenced off from the rest of the computer, and asks for nothing that a person has to allow by hand. It can use
the network, the screen, and the files in the home folder, but not the hidden ones. The store lists `network-bind`
too: without it, a snap may not even listen on a private socket, which is how the window and the program that syncs
talk to each other. The app opens no port.

| Needs | Installed from the `.deb` | As a snap |
|---|---|---|
| To stay within the synced folder | The kernel opens a path in one step (`openat2`) | It is opened part by part, with the same checks (`files.rs`) |
| The trash | Moves files there itself | Asks the desktop to (`TrashFile` of the portal), which takes files but no folders |
| Signing out | Also removes what was deleted from the folder from the trash, and the desktop's small pictures and recent files of it | Cannot reach those, and tells you to empty the trash yourself |
| The sign-in | In the keyring | In a file, with a key that the desktop keeps in the keyring (`keyring.rs`) |
| Syncing from login on | systemd | `snap userd` starts what is in `~/snap/opsdesk-drive/current/.config/autostart` (`snap.rs`). That is the app itself with `--sync`, as each command of a snap gets a key of its own since Ubuntu 26.10 |
| Bringing the open window to the front | A name on the desktop's bus | A socket of its own (`only_one.rs`). The store looks at each name by hand, which takes days |
| What the app remembers | `~/.config`, `~/.local/share` and `~/.cache` | The same folders in `~/snap/opsdesk-drive/common` |

An update goes ahead while the app is open or the folder is being synced (`refresh-mode`). What runs already works on
in the old version, until the window is closed and the app opened again, or until the next login.

Do not release two versions within a day or so. The system only remembers where to look at login when the app or the
program that syncs starts. If neither did since the update before the last one, syncing begins when the app is opened.

The `.deb` and the snap do not know of each other, and each has its own sign-in. They cannot sync the same folder at
the same time: the second one says so.
