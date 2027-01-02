# Development

## What is where

- **`crates/drive-core`**: the encryption, the pieces, and the rules for syncing. No network and no files. See [how it works](how-it-works.md).
- **`crates/drive-server`**: the server, with Axum, SQLx and PostgreSQL. Encrypted pieces are in `<DATA_DIR>/blobs` or in S3 storage, everything else in the database.
- **`crates/drive-web`**: `drive-core` for the page in the browser, `crates/drive-server/static/drive.*`. The rules that all clients follow are in `drive-core/src/client.rs`.
- **`crates/drive-setup`**: the page in the browser that sets a server up. It runs `deploy/install.sh` on the machine and never stays there.
- **`crates/drive-ffi`**: the client that all apps share, for C# and Kotlin through UniFFI.
- **`crates/drive-sync`**: the synced folder on Windows and Ubuntu.
- **`crates/drive-menu`**: the right-click menu in File Explorer.
- **`crates/drive-cli`**: the command line, for tests and for checking a server.
- **`windows/OpsDeskDrive`**: the Windows app, with WinUI 3 and .NET 11.
- **`android`**: the Android app, with Kotlin and Jetpack Compose. See [its guide](../android/README.md).
- **`linux`**: the Ubuntu app, with GTK 4 and libadwaita. See [its guide](../linux/README.md), [what its folder does in which case](linux-sync-folder.md) and [the Snap Store](snap.md).

Every commit that reaches `main` is tested and released, for all apps and the server at once.

## Test it

Start PostgreSQL, then run the checks that GitHub runs too:

```bash
cp .env.example .env
docker compose up -d postgres
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests with a database need a user that may create databases. Each runs in a temporary one of its own, so your data is not touched:

```bash
DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive" \
  cargo test -p drive-server -p drive-ffi -- --ignored
```

| Script | What it does |
|---|---|
| `scripts/test-e2e.sh` | Starts a server of its own, uploads a file, looks for readable traces of it on the disk, and compares what comes back |
| `scripts/soak-test.sh` | Uploads a large file (`SIZE_MB`), stops halfway and goes on, and measures the server's memory. Needs `SERVER_URL`, `API_TOKEN` and `DATA_DIR` |
| `scripts/test-crash.sh` | Kills a server again and again while files are stored, and then looks whether anything is missing. Needs Docker, and `DRIVE_IMAGE`. With `STORAGE=s3` the pieces are in S3 storage, which is killed too, and `STORAGE=move` moves them there meanwhile |
| `scripts/test-guide.sh` | Plays through the questions of the installer without installing anything |
| `scripts/test-install.sh` | Installs for real. Only for a machine that you can throw away |
| `scripts/test-setup.sh` | Sets a server up through the page in the browser, and uses each of its buttons. Needs `DRIVE_IMAGE`, and `SETUP_IMAGE` from `docker build --target setup .`. The same kind of machine |
| `scripts/scan.sh` | Looks for known security holes, secrets and unsafe settings with [Trivy](https://trivy.dev): `project` in the files here, `image IMAGE` and `setup IMAGE` in our two images, `others` in the images beside it. GitHub runs it on each push and each week, and publishes no image with a serious hole that can be fixed |
| `scripts/test-web.sh` | Opens a drive in Chromium, Firefox and WebKit, against a real server and one that lies. Needs Docker and `SERVER_BIN` |
| `scripts/build-web.sh` | Makes `drive-core.wasm` and `drive-core.js` in `crates/drive-server/static` from `crates/drive-web`. Run it after each change in `drive-core` or `drive-web`, and add both files to the commit: GitHub makes them anew and compares. Needs Docker |
| `scripts/test-update.sh` | Lets a server update itself to versions that work and that do not. The same kind of machine |

## Change the tables

An update that does not work is taken back. So **an older version works with the tables of a newer one**:

- A migration only adds: tables, columns with a default, indexes. What is not needed any more goes with a later release, once no server uses it.
- A new column that has to be there needs a default, as the older version does not fill it in.
- A new table that needs file pieces goes into `KEEPS_PIECES` in `gc.rs`. A server that finds newer tables than it knows deletes nothing for good.

## Run a server

```bash
export DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive"
export DATA_DIR="./data" BIND_ADDR="127.0.0.1:8080" API_TOKEN="dev-secret-token"
cargo run -p drive-server
```

## The command line

In a second terminal:

```bash
export OPS_DRIVE_SERVER="http://127.0.0.1:8080" OPS_DRIVE_TOKEN="dev-secret-token"
export OPS_DRIVE_PASSWORD="your-strong-passphrase"
alias drive="cargo run -q -p drive-cli --"

drive init-key                                              # makes the keys
drive backup-key --out ~/opsdesk-keystore-backup.json       # a sealed copy, to keep elsewhere
drive upload report.pdf                                     # --resume goes on with an unfinished one
drive ls
drive download --node-id ID --out /tmp/report.pdf
drive trash                                                 # then: restore or purge --node-id ID
drive versions --node-id ID                                 # then: restore-version --node-id ID --version 1
drive changes --since 0                                     # what a syncing device would be told
drive verify-zk --node-id ID --data-dir ./data              # nothing readable in the stored pieces
drive verify                                                # reads and checks everything that is stored
```

`verify` changes nothing. It checks the details of each item, and the size and hash of every file and kept version, and names what is damaged or missing. `--quick` only looks whether every piece is there with the right size, without a password. `--resume` goes on with an interrupted check.

`ls` shows `[UNREADABLE]` for what cannot be decrypted, and `[UNVERIFIED]` for files from before their details were authenticated, as those cannot be told apart from forged ones. To keep one, download it with `--allow-unverified`, check it, upload it again, and delete the old one.

## Build the apps

**Windows:** with Rust, the Visual Studio Build Tools for C++ and the .NET 11 SDK. This builds the core, writes the C# code that calls it, and builds the app:

```powershell
.\scripts\build-windows.ps1 -Configuration Release
```

`-SkipBindgen` is enough after changing only C# or XAML. `scripts/build-store.ps1` makes the package for the Microsoft Store. What the app writes to the Windows event log is in [its own page](event-viewer.md).

**Android** and **Ubuntu**: see [android/README.md](../android/README.md) and [linux/README.md](../linux/README.md).
