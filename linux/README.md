# OpsDesk Drive for Ubuntu

The Ubuntu app, made with GTK 4 and libadwaita. Your files and photos, links to share them, and if you like a folder
that is always the same as your drive.

![The Files page](screenshots/files.png)

![The Photos page](screenshots/photos.png)

More pictures: [one photo](screenshots/viewer.png), [what is shared](screenshots/shared.png),
[the synced folder](screenshots/folder.png), [dark](screenshots/dark.png).

## Install

On Ubuntu 24.04 or newer, with an Intel or AMD processor:

```sh
sudo snap install opsdesk-drive
```

For ARM64, or without the Snap Store, take the `.deb` from the
[latest release](https://github.com/mrzta/opsdesk-drive/releases/latest).

Then open the link of your invitation, or type the address of your server and sign in.

## What it keeps on your computer

The app connects to your own server and to nothing else.

| What | Where |
|---|---|
| Your sign-in | In the desktop's keyring |
| The server's address, your username and your choices | `~/.config/opsdesk-drive` |
| Small pictures of your photos, encrypted, and files that you opened, until the app closes | `~/.cache/opsdesk-drive` |
| Notes about the synced folder, and how new the server's copy was | `~/.local/share/opsdesk-drive` |
| The synced folder, if you turn it on | `~/OpsDesk Drive` |

From the Snap Store, all but the synced folder is in `~/snap/opsdesk-drive`.

**Signing out removes all of it,** with the synced folder and everything in it, also what you deleted from the folder and
is still in the trash of the computer. Only the server's address and sealed notes about how new its copy was stay. If
something is not in your drive yet, the app names it and asks first. From the Snap Store, the app cannot reach the trash,
and tells you to empty it yourself. Taking the app off without signing out leaves the synced folder and the sign-in.

## Build

With [Rust](https://rustup.rs) 1.95 or newer:

```sh
sudo apt install build-essential pkg-config cmake libgtk-4-dev libadwaita-1-dev desktop-file-utils appstream
cd linux
cargo run -p opsdesk-drive        # try it
scripts/build-deb.sh 1.2.3        # the package, best built on 24.04, as it then works there too
```

For the Snap Store, see [docs/snap.md](../docs/snap.md).

## Test

```sh
cargo test                        # the logic
cargo clippy --workspace --all-targets -- -D warnings
scripts/test-live.sh              # against new servers with empty databases
scripts/test-live.sh keep         # leaves that server running, to try the app with it
```

`test-live.sh` needs PostgreSQL (`sudo apt install postgresql`) and Node 20 or newer. It touches nothing of yours.

## How it is made

- `model` is everything that is not a window. `app` is the windows. `sync` is the program that keeps the folder in sync,
  also while the app is closed: [what it does in which case](../docs/linux-sync-folder.md).
- Encryption and everything about the server is in [`crates/drive-ffi`](../crates/drive-ffi), as for the other apps.
- Whatever waits for the server or the disk runs through `work::run`, never on the main thread.
- Only what Ubuntu 24.04 has is used: GTK 4.14 and libadwaita 1.5.
