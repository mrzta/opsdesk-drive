# OpsDesk Drive for Ubuntu

A native app with GTK 4 and libadwaita. What it does and what comes next is in [the plan](../docs/linux-client-plan.md).

![The Files page](screenshots/files.png)

![The Photos page](screenshots/photos.png)

More pictures: [signing in](screenshots/sign-in.png), [searching](screenshots/search.png), [dark](screenshots/dark.png), [a narrow window](screenshots/narrow.png), [one photo](screenshots/viewer.png), [albums](screenshots/albums.png), [what is shared](screenshots/shared.png), [making a link](screenshots/link.png), [the synced folder](screenshots/folder.png), [choosing what is in it](screenshots/folders.png), [the account](screenshots/account.png), [people on the server](screenshots/people.png).

- **`model`** has everything that is not a window: signing in, folders, search, uploads and downloads, photos by day, albums, links, the account, people on the server, settings. It builds and is tested on any system.
- **`app`** has the windows. It needs GTK.
- **`sync`** is `opsdesk-drive-sync`, which keeps the folder in sync without a window. It decides when, and the engine in [`crates/drive-sync`](../crates/drive-sync) decides what. [What it does in which case](../docs/linux-sync-folder.md).
- All encryption and everything about the server is in [`crates/drive-ffi`](../crates/drive-ffi), as for the other apps.

This is a Cargo workspace of its own, so that the server and the other apps build without GTK.

## What it keeps on your computer

The app has no telemetry and connects only to your own server.

- **Your sign-in** is in the desktop's keyring, never in a file.
- **Settings**, with the server's address and your username: `~/.config/opsdesk-drive`.
- **Small pictures of your photos**, as encrypted as on your server, and copies of files that you opened, which
  are readable only for you and go when the app closes: `~/.cache/opsdesk-drive`.
- **How new the server's copy has been**, encrypted, to notice an older one, and notes about the synced folder:
  `~/.local/share/opsdesk-drive`.
- **The synced folder**, only if you turn it on: ordinary, readable files in `~/OpsDesk Drive`.

Taking the app off your computer leaves all of this. Sign out first to remove the sign-in.

## Build and run

On Ubuntu 24.04 or newer, with [Rust](https://rustup.rs) 1.95 or newer:

```sh
sudo apt install build-essential pkg-config cmake libgtk-4-dev libadwaita-1-dev
cd linux
cargo run -p opsdesk-drive
```

The package also makes the app the one that opens invitations. To try that, click a link or run `xdg-open 'opsdeskdrive://join?server=HOST&name=NAME#XXXX-XXXX-XXXX-XXXX'`. The part after `#` is the starting password: it never goes into a log.

The package for Ubuntu, best built on 24.04 so that it also works there. It is for the kind of processor that it is built on; each release has one for Intel and AMD and one for ARM64:

```sh
sudo apt install desktop-file-utils appstream
scripts/build-deb.sh 1.1.0
```

For the Snap Store, see [docs/snap.md](../docs/snap.md).

## Test

```sh
cargo test -p drive-desktop       # the logic
scripts/test-live.sh              # the same against a new server with an empty database
scripts/test-live.sh keep         # leaves that server running, to try the app with it
cargo clippy --workspace --all-targets -- -D warnings
```

`test-live.sh` needs PostgreSQL's programs (`sudo apt install postgresql`, or `PG_BIN`) and Node 20 or newer, which plays the browser of a guest. It uses a database of its own and removes nothing of yours.

## Rules

- Whatever waits for the server or the disk runs through `work::run`, never on the main thread.
- Only what Ubuntu 24.04 has: GTK 4.14 and libadwaita 1.5. The features in `app/Cargo.toml` see to that.
- Forms are made with `form.rs`. It keeps the window from closing while the server answers.
- Colours come from the desktop. The few style rules of our own are in `app/src/style.rs`.
- No server name in the code, no sign-up, no connection to anything but the person's own server.

## Libraries

GTK, GLib, Pango, GdkPixbuf and libadwaita (LGPL 2.1 or newer) are used as shared libraries of the system and are not part of the package. gtk-rs, libadwaita-rs, oo7 and qrcode are under the MIT licence. All others are in `Cargo.lock`; `python ../scripts/check-libraries.py linux` looks them up in the public list of security holes.
