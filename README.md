# opsdesk-drive

> **New here?** The [simple guide](docs/simple-guide.md) explains everything step by step, without technical words.

## Get the newest version

| For | Where |
|---|---|
| **Android** | [Download the app](https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-android.apk) from GitHub. It tells you on its first screen when there is a newer one. |
| **Ubuntu** | For Ubuntu 24.04 and newer. On Intel and AMD, get it from the [Snap Store](https://snapcraft.io/opsdesk-drive), which keeps it up to date: `sudo snap install opsdesk-drive`. Or, also on ARM64, paste this line into the Terminal, the first time and for each update: `wget -O /tmp/opsdesk-drive.deb "https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-ubuntu-$(dpkg --print-architecture).deb" && sudo apt install /tmp/opsdesk-drive.deb` |
| **Windows** | [Microsoft Store](https://apps.microsoft.com/detail/9NJK8L97RDM1), which also keeps it up to date. |
| **Your server** | Run this line on it, the first time and for each update: `curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh \| sudo bash` |

Update the server first, then the apps. [What changed in each version](https://github.com/mrzta/opsdesk-drive/releases).

Open-source, self-hosted, zero-knowledge, post-quantum end-to-end encrypted cloud drive built in Rust (edition 2024) for a 2 TB Linux server backed by PostgreSQL.

## Workspace Architecture

- **`crates/drive-core`** — Pure Rust, platform-agnostic zero-knowledge cryptography and sync core:
  - Memory-hardened `SecretKey` (`ZeroizeOnDrop` + redacted `Debug`), Argon2id (`64 MiB`, `3` iterations, `1` lane) KEK derivation, and versioned AES-256-GCM envelopes (`[0x01][12B nonce][ct + 16B tag]`) with mandatory AAD binding (`chunk_aad`, `node_metadata_aad`, `manifest_aad`).
  - Post-quantum hybrid encryption by default (**NIST FIPS 203 ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM**) with `PQ01` envelopes and 256-byte metadata bucket padding. File request pages seal uploads the same way in the sender's browser; update the server before the apps, because new apps only make request links on servers that support this.
  - Authenticated file details: an `AU01` envelope adds a BLAKE3 tag keyed from the master key over the node ID, parent folder, version, kind, and sealed metadata, so the server cannot forge files or move them between folders.
  - Bounded-memory `1 MiB` streaming chunker with plaintext BLAKE3 integrity verification, encrypted file manifests, blind virtual filesystem tree, Lamport conflict reconciliation, Filen-style keyring rotation, and pure mark-and-sweep GC.
- **`crates/drive-server`** — Async Axum + Tokio + SQLx (PostgreSQL) blind storage server with `<DATA_DIR>/blobs/<xx>/<uuid>` disk sharding, atomic `tmp/` staging, mandatory constant-time Bearer `API_TOKEN` auth, no cross-origin (CORS) access, graceful shutdown, and a background blob garbage collector, which is on unless you turn it off (`GC_INTERVAL_SECS` / `GC_GRACE_SECS`).
- **`crates/drive-cli`** — End-to-end CLI test harness and zero-knowledge auditor (`init-key`, `backup-key`, `restore-key`, `upload [--resume]`, `ls`, `download`, `trash`, `restore`, `purge`, `versions`, `restore-version`, `changes`, `verify`, `verify-zk`).
- **`crates/drive-ffi`** — UniFFI (`v0.32.2`, proc-macro mode) `cdylib` + `lib` bridge exposing `DriveClient` to Windows (C# / WinUI 3 via `uniffi-bindgen-cs v0.12.1+v0.32.2`) and Android (Kotlin) — keeping all crypto, 1 MiB chunking, `v2` resume, and HTTP inside Rust.
- **`windows/OpsDeskDrive`** — Native Windows 10/11 **WinUI 3** (.NET 11 / Windows App SDK 2.7.2) desktop client backed by `drive_ffi.dll` (`OpsDesk.Drive.Ffi`).
- **`android`** — Native Android 8 to 17 app in Kotlin and Jetpack Compose over the same core. See [its guide](android/README.md).
- **`linux`** — Native Ubuntu app in Rust with GTK 4 and libadwaita over the same core, with a folder that syncs by itself. See [its guide](linux/README.md) and [what the folder does in which case](docs/linux-sync-folder.md).

---

## Recommended Next Feature

The guiding idea is a service like Filen on your own server: the admin invites people, and everyone has a separate, encrypted drive. See [how several people share a server](docs/several-people.md). **Live, account-to-account shared folders** follow on from that:

- Invite another person on the same server to an encrypted folder.
- Use owner, editor, and viewer roles with server-enforced membership and revocation.
- Sync shared-folder changes across devices with conflict-safe kept copies.
- Show shared folders in a dedicated "Shared with me" view on Windows and Android.

This adds collaboration without weakening zero-knowledge guarantees. See [the full feature recommendation](docs/feature-recommendations.md) for the proposed MVP, security invariants, and delivery milestones.

---

## Local Development Quickstart

### 1. Start PostgreSQL

```bash
cp .env.example .env
docker compose up -d postgres
```

### 2. Run Unit, Property (`proptest`), and Clippy Checks

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The server's database tests need PostgreSQL and a user that may create databases. Each test runs in its own temporary database, so your data is not touched:

```bash
DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive" \
  cargo test -p drive-server -p drive-ffi -- --ignored
```

### 3. Run the Automated End-to-End Integration Suite

`scripts/test-e2e.sh` builds both binaries, starts an isolated `drive-server` with a temporary `DATA_DIR` and its own temporary database (created with `psql`, or through the `PG_CONTAINER` container, and dropped afterwards; your real database is not used), runs `init-key`, uploads a 3.5 MiB canary PDF, runs `verify-zk` + raw disk grep to assert zero plaintext leakage, downloads and checks byte-for-byte SHA-256/BLAKE3 equality, verifies `UPSERT` and `DELETE` delta sync events, and cleans up on exit:

```bash
./scripts/test-e2e.sh
```

### 4. Manual CLI Workflow & Zero-Knowledge Disk Audit

```bash
export DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive"
export DATA_DIR="./data"
export BIND_ADDR="127.0.0.1:8080"
export API_TOKEN="dev-secret-token"
cargo run -p drive-server
```

In a second terminal:

```bash
export OPS_DRIVE_SERVER="http://127.0.0.1:8080"
export OPS_DRIVE_TOKEN="dev-secret-token"
export OPS_DRIVE_PASSWORD="your-strong-passphrase"

# Initialize post-quantum keystore
cargo run -p drive-cli -- init-key

# Back up the encrypted keys, and copy the file somewhere other than the server
cargo run -p drive-cli -- backup-key --out ~/opsdesk-keystore-backup.json

# Upload a file (1 MiB bounded-buffer chunks + PQ-sealed metadata)
# Add --resume [--version N] [--session ID] for collision-free resumable uploads
cargo run -p drive-cli -- upload /path/to/report.pdf

# List non-deleted nodes with locally decrypted filenames & sizes. Entries that cannot be decrypted
# are shown as [UNREADABLE] and do not affect the rest.
cargo run -p drive-cli -- ls

# Audit raw on-disk blobs to prove zero plaintext filename/magic-header leakage
cargo run -p drive-cli -- verify-zk --node-id <NODE_UUID> --data-dir ./data

# Download, verify AAD + BLAKE3, and atomically rename into place
cargo run -p drive-cli -- download --node-id <NODE_UUID> --out /tmp/restored.pdf

# Files uploaded before file details were authenticated are listed as [UNVERIFIED], because they
# cannot be told apart from files forged by the server. To keep one: download it, check it, upload
# it again without --resume, then delete the old node.
cargo run -p drive-cli -- download --node-id <NODE_UUID> --allow-unverified --out /tmp/old.pdf

# List deleted items, restore one (--contents also restores what is in a folder), or delete one for good
cargo run -p drive-cli -- trash
cargo run -p drive-cli -- restore --node-id <NODE_UUID>
cargo run -p drive-cli -- purge --node-id <NODE_UUID>

# List earlier versions of a file and bring one back as a new version
cargo run -p drive-cli -- versions --node-id <NODE_UUID>
cargo run -p drive-cli -- restore-version --node-id <NODE_UUID> --version 1

# Inspect delta sync events
cargo run -p drive-cli -- changes --since 0

# Check everything stored: all live items, trash, and kept versions
cargo run -p drive-cli -- verify
```

### 5. Checking That Stored Data Is Intact

`drive-cli verify` reads every item and every kept earlier version without changing anything on
the server. It authenticates the item details, downloads and authenticates each chunk, checks the
recorded size and BLAKE3 hash of every file, and lists damaged or missing items in plain words.
It exits with a non-zero status if anything is wrong (or if the server cannot be reached).

```bash
# Full check of every item, trashed item, and kept version
cargo run -p drive-cli -- verify

# Quickly check only that every blob is present with the expected size (no password needed)
cargo run -p drive-cli -- verify --quick

# Continue an interrupted check; progress is kept in the system temp folder unless --state is set
cargo run -p drive-cli -- verify --resume --state /tmp/opsdesk-verify.json
```

`--quick` does not download or decrypt data, so it cannot detect corrupted or unauthentic blobs
that still have the right size. `--resume` saves the units that already passed and removes the
progress file when the run finishes.

### 6. Large-File Soak, Chaos Resume & Backup/Restore Drill

`scripts/soak-test.sh` exercises a large upload (default `256 MiB`, configurable via `SIZE_MB`), measures server RAM, simulates a mid-stream `SIGKILL` chaos resume, lists nodes with `drive-cli ls`, verifies byte-for-byte downloads and `verify-zk`, and runs a `pg_dump` + sharded blob layout check:

```bash
SIZE_MB=256 \
SERVER_URL="http://127.0.0.1:8080" \
API_TOKEN="your-api-token" \
DATA_DIR="/mnt/tank/opsdesk-drive" \
  ./scripts/soak-test.sh
```

### 7. Android Cross-Compile Check (`drive-core`)

`crates/drive-core` enables pure-Rust `blake3` (`features = ["pure"]`) automatically on `target_os = "android"` so all dependencies (`ml-kem` ML-KEM-1024, `x25519-dalek`, `argon2`, `aes-gcm`, `sha3`, `blake3`, `zeroize`) cross-compile cleanly without needing a C/clang toolchain during `cargo check`:

```bash
rustup target add aarch64-linux-android
cargo check -p drive-core --target aarch64-linux-android
```

### 8. Windows Desktop Client (`drive_ffi.dll` + WinUI 3)

On a Windows 10/11 machine with **Rust (`x86_64-pc-windows-msvc`)**, **Visual Studio 2022 Build Tools (C++ & Windows App SDK 2.7.2)**, and **.NET 11 SDK (`11.0.1+`)**:

```powershell
# Builds drive_ffi.dll, regenerates OpsDesk.Drive.Ffi C# bindings, copies DLL, and builds WinUI 3 app
.\scripts\build-windows.ps1 -Configuration Release
```

The pre-generated UniFFI C# bindings (`uniffi-bindgen-cs v0.12.1+v0.32.2` matching `uniffi = "=0.32.2"`) live at `windows/OpsDeskDrive/Ffi/drive_ffi.cs`. Pass `-SkipBindgen` if you only modified C#/XAML UI files.

---

## Installing a Server

On a Debian or Ubuntu machine, run:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash
```

It asks for the name of your drive, shows whether that name points to this machine and what to change if not, asks you to accept Docker's terms before installing it, and gets a certificate that renews itself. Nothing is changed before you agree. Run the same line again to update.

To install without questions, for example from a script, first point a DNS name at the machine and open ports 80 and 443:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --accept-docker-terms
```

**Only the owner gets in.** There is no open sign-up. At the end, the installer shows an admin login once: a username and a starting password. The app asks for it on the first sign-in and then for a password of your own, which the server never sees. The server keeps only a salted value of the starting password, and deletes that too once you have used it. If you lose it before, run the line again. With `docker compose` alone, `docker compose exec drive-server drive-server new-admin-login` makes one.

**To take it off again,** run the line below. It asks whether to keep the files, and also takes its lines out of a Caddy in a container. Everything else on the machine stays. The setup line then brings everything back, or starts from nothing.

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/uninstall.sh | sudo bash
```

Settings are in `/opt/opsdesk-drive`, which only root can read.

**All traffic is encrypted.** Plain HTTP is never used between computers: port 80 only sends visitors to HTTPS, the database and the server itself are not reachable from outside, and the installer stops with an error when there is no valid certificate. The apps and the command line refuse `http://` addresses too, except on the same computer for development.

IPv6 is used when the machine has it: add an AAAA record with its address next to the A record.

Options go after the name:

| Option | Use |
|---|---|
| `--port 9443` | Another port than 443. Port 80 is still needed for an automatic certificate. |
| `--self-signed` | For a server the internet cannot reach. An address such as `192.168.1.20` will do as the name. The apps show the certificate's fingerprint once, to compare with the one the installer prints, and accept only that certificate from then on. |
| `--cert FILE --key FILE` | Your own certificate, from an authority that phones and PCs trust. |
| `--behind-proxy ADDRESS` | Behind nginx, Traefik or another proxy that has the public certificate. `ADDRESS` is where the proxy connects from, `127.0.0.1` on the same machine. The connection from the proxy is HTTPS too, on port 9443. The installer prints what the proxy needs. |
| `--behind-proxy docker:NAME` | The same for a proxy in a Docker container on this machine, with the name that `docker ps` shows. No port is opened to the outside, and the installer offers to add the lines that a Caddy needs. It also notices such a proxy by itself. |
| `--data-dir FOLDER` | Keeps the encrypted files in this folder, such as `/mnt/data/opsdesk-drive`. See below. |
| `--backup-to FOLDER` | Copies everything to another disk once a day. See [Backups](#backups-of-the-server). |
| `--restore-from FOLDER` | Fills a new, empty server from such a backup. |
| `--no-photo-search` | Leaves out the 390 MB with which the apps find photos by what they show. |
| `--accept-docker-terms` | Installs Docker without asking, if it is missing. |
| `--private-dns` | Encrypts the DNS lookups of the whole machine (DNS over TLS, to Quad9 and Cloudflare), so that the provider does not see them. Needs outgoing TCP port 853. |

**Where the files are.** Without options, the installer asks for a folder and suggests the largest disk. Pressing Enter without a larger disk keeps them in Docker's own folder. It says at the end where they are. To move them later, run the line again with the name and `--data-dir FOLDER`: the drive is off while they are copied, and the old copy stays until you delete it. The folder needs a Linux disk format, such as ext4, and must be a folder on the disk instead of the whole disk. If the disk is missing, the server does not start, instead of going on without the files. The database with the encrypted names stays in Docker's folder. `install.sh --help` lists the other settings.

The server is also published ready built, for amd64 and arm64: `ghcr.io/mrzta/opsdesk-drive-server:latest`, or with a version, such as `:v1.0.0`. `docker-compose.yml` in the root of this repository is for development, and only answers on the same computer.

### Moving to a Newer PostgreSQL

`install.sh` does this by itself. For the development setup: PostgreSQL does not start on the files of an older major version. After getting a `docker-compose.yml` that names a newer one, run this once. It writes a dump to `backup/`, moves the data, compares the number of rows in every table, and keeps the old files:

```bash
scripts/upgrade-postgres.sh   # for ./docker-compose.yml
```

### Background Garbage Collection

`drive-server` runs a background sweep every `GC_INTERVAL_SECS` (default `3600` seconds; set `0` to disable). It first drops trash and replaced file versions older than the account's chosen retention (30 days by default). It then queries PostgreSQL for all `blob_id`s referenced by files (including those in the trash) and kept versions, protects any blob or staging `.tmp` file newer than `GC_GRACE_SECS` (default `604800` seconds, 7 days), and deletes only confirmed orphans while logging reclaimed bytes. `GC_GRACE_SECS` is at least an hour, whatever is set. References are re-checked under a PostgreSQL advisory lock shared with commits, so a sweep cannot delete a chunk that is being committed.

Chunks are unreferenced until their upload completes, so keep `GC_GRACE_SECS` longer than your slowest upload. If chunks do expire, the commit is rejected with `409` and nothing is saved; upload again with `--resume` to send only the missing chunks.

`database.txt` in the data folder notes which database the files belong to. If the server is started with another one, such as a new and empty one after the old one was lost, it cleans up nothing, so that a backup of the database can still be put back. If nobody needs the old files any more, delete `database.txt`.

### Trash and Versions

Deleted items and replaced versions of files stay restorable for the account's chosen period, and use disk space until then. Old versions can be kept 30, 90 or 365 days or always, and the trash 30 or 90 days or always (`GET`/`PUT /api/v1/retention`, or Settings in the app). They expire during the garbage collection sweep, so with `GC_INTERVAL_SECS=0` they are kept forever.

A file changed on two devices at once stays one file: the newest save is shown and the other becomes a kept version. Uploading a name that is already in the folder also makes a new version, and the app says so. Files of the same name that are uploaded together get a number each instead.

- **Restoring from the trash** (`POST /api/v1/trash/{id}/restore`) keeps the node's ID and version, and also restores any folders above it that are in the trash. `?contents=true` restores everything in the trash below a folder. Each restored node gets an `UPSERT` sync event: a client that saw it deleted must treat it as live again.
- **Deleting for good** (`DELETE /api/v1/trash/{id}`) includes everything below a folder, and is refused with `409` while something in it is not in the trash. The server keeps only the fact that the node was deleted, so `GET /api/v1/nodes/{id}` still returns `deleted_at` to devices that were offline.
- **Restoring a version** is done by the client, because metadata is only valid under its own version number: it seals new metadata for the old chunks and commits that as the next version. `content_version` in the metadata records which version the chunks were encrypted under. Clients older than this field cannot download such files.

### Sending Only What Changed

Files are stored in pieces of 1 MiB. When a file larger than that changes on a PC, the sync program sends only the pieces that are different from the version before, at the same place in the file: a disk image or a mail archive where a few parts change goes quickly, while inserting something at the start of a file changes every piece. New pieces always get a new key, so whoever could open the earlier version, through a link or on a device lost since, cannot open what is new. A file is sent whole the first time a device changes it, and by the phone app and the command line.

The server can see which pieces a new version shares with the one before, and so roughly where in a file something changed. It still learns nothing about the contents.

Apps from before this feature show such files as unreadable until they are updated. They never change or damage them.

The sealed details of a file hold the hashes of its pieces from version 1.0.1 on, up to 1 GiB one for each piece and above that one for each group of pieces. So a part that is read by itself, as a video or File Explorer does, is checked as strictly as a whole download. Files that were stored before get them when they next change.

### The Photo Gallery

Both apps show the pictures and videos of the drive by month and day, with albums, memories of the same day in earlier years, stars and a viewer. All of it is worked out on the device:

- **Dates** of photos come from the photo itself, then from the phone, then from the name (`IMG_20261227_181500.jpg`), then from the file. A video only says in UTC when it was recorded, so there the phone comes first, and a name with a time counts more if it fits. A date that somebody sets by hand stays, whatever the file says later. They are part of the sealed details, like the names of the albums that a photo is in. Items that were stored without a date get it later, from the phone that has the original or from the first piece of the file.
- **Small pictures** save every new device from fetching whole files. The device that has the original makes one of at most 480 pixels, and seals it with AES-256-GCM under a key derived from the file's own key and the hash of its contents, bound to the file's ID (`crates/drive-core/src/photo_preview.rs`). So it opens for exactly these contents. The server keeps them beside the files (`/api/v1/photo-previews`), where they count towards a person's limit, and gives out up to 120 in one answer. A small picture goes when its file gets other contents.
- **What the server learns:** which files have a small picture, so which are photos or videos, and its size rounded up to 4 KiB. It also sees which small pictures a device asks for together, such as one screen or one album, and which files change at the same moment, such as when an album is made. So it can guess which photos belong together, and roughly when those were taken that a phone backs up right away. It cannot see dates, places or what an album is called.
- **Update all devices together.** An app from before the gallery shows these photos as usual, but if it renames, moves, stars or changes one, the photo leaves its albums. From this version on, apps keep what a newer one noted.
- **Backups leave the small pictures out.** The devices make them again.
- **Free up space** on Android reads each original again and offers only those whose BLAKE3 hash is in the drive, and not in its trash, and of which the server still has every piece. Android itself asks before it removes them, and keeps them in its own trash for 30 days.

### Searching Photos by What They Show

The apps can find "dog on a beach". A recognition model ([SigLIP 2](https://huggingface.co/google/siglip2-base-patch16-224) by Google, Apache License 2.0, converted to 8 bits) runs on the device and turns each photo into a list of 768 numbers, and the words of a search into another. The closest lists are the results. See [the plan](docs/photo-search-plan.md).

- **What the server gets:** the lists, in packs sealed with AES-256-GCM under a key derived from the current master key, and bound to their ID. It sees the number and rounded size of the packs, and when they arrive. It sees neither photos nor words nor results.
- **Several devices share the work.** Packs never change; devices add new ones and now and then join them (`/api/v1/photo-search/packs`). After a lost device was locked out, packs sealed with the replaced keys no longer count, and a device that has its own copies seals those again.
- **The model's files** come from the server, where `install.sh` puts them (`photo-model` in the data folder). The apps accept only files with the BLAKE3 hashes that are built into them.
- **The engine** that runs the model is Microsoft's ONNX Runtime (MIT). It can report how it is used, so the apps switch that off, and on Android the part that could connect is taken out.

### Backups of the Server

Encryption does not help when a disk breaks. Connect another disk, or a folder that another machine shares, and run the installer once with it. Updates keep the setting:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --backup-to /mnt/backup/opsdesk
```

The server then makes a backup every day: one consistent copy of all tables, and each encrypted file piece once. Copies are kept 30 days (`BACKUP_KEEP_DAYS`), and at least the newest three. The apps show when the last one was made. Sign-ins are not in it, so a device that was signed out stays out. Files stay encrypted, but the tables show how many files there are and how large, so keep the disk private.

If the disk is not connected, the server refuses to make a backup instead of filling its own disk. Restart the server after connecting it again.

The server tells the one who manages it when a backup did not work, when the newest one is more than two days old, when its disk or the backup disk is nearly full (less than a twentieth or less than 1 GiB free), and when somebody has reached their limit. Their apps show a line for as long as it lasts. If the server's email is set up, it also sends a mail, for each of these once a day at most: to the sender's own address, or to another one that you give under **Email** in the Windows app. Without email there is only the line.

```bash
sudo docker exec opsdesk-drive-drive-server-1 drive-server backup         # one more, now
sudo docker exec opsdesk-drive-drive-server-1 drive-server backup-check   # read the newest one in full
```

`backup-check` reads every piece and compares it with what was copied. A damaged one is set aside, and the next backup copies it again.

To put it back, run the installer on the new machine with `--restore-from /mnt/backup/opsdesk`. It only fills an empty server and never overwrites one that is in use.

Everybody then signs in again, and the apps say that the server went back in time: they have seen something newer. Nothing is synced, changed or backed up until you choose **Go on with the older copy**. After that, photo backup and the backup of PC folders send again what the restored server lacks. Files in the synced folder of a PC that are newer than the restored ones stay and go back to the server, and files that are kept on a phone stay as they are.

### Backing Up Your Keys

Every file is unreadable without the key bundle in the `key_store` table **and** your password. If you forget the password, the recovery key that the apps make is the only way back in: without both, nobody can open the files.

- **Back up:** `drive-cli backup-key --out <FILE>` saves the bundle after checking that your password opens it. The file is encrypted with your password, so a weak password makes a stolen backup dangerous. Keep it off the server.
- **Restore:** `drive-cli restore-key --in <FILE>`. It refuses to replace a different keystore unless you add `--force`.
- **Accidentally replaced keys:** the server copies any key bundle it replaces to `key_store_archive`. To turn the latest one into a backup file for `restore-key --force`, using the password it had at the time:

```bash
docker compose exec -T postgres psql -U drive -d opsdesk_drive -Atc "
  SELECT json_build_object('format', 'opsdesk-drive-keystore-v1', 'keystore', json_build_object(
    'cipher_suite', cipher_suite,
    'salt_b64', translate(encode(salt, 'base64'), E'\\n', ''),
    'wrapped_master_key_b64', translate(encode(wrapped_master_key, 'base64'), E'\\n', ''),
    'pq_public_key_b64', translate(encode(pq_public_key, 'base64'), E'\\n', ''),
    'wrapped_pq_secret_key_b64', translate(encode(wrapped_pq_secret_key, 'base64'), E'\\n', ''),
    'wrapped_older_keys_b64', translate(encode(wrapped_older_keys, 'base64'), E'\\n', '')))
  FROM key_store_archive WHERE keystore_id = 'default' ORDER BY archive_id DESC LIMIT 1" > recovered-keystore.json
```

### Locking Out a Lost Device

Signing a device out stops it from asking the server for anything, but it still knows the vault's keys. **I lost a device** in the apps goes further: it makes a new master key, a new post-quantum key pair and a new password, and ends every session. The replaced keys are sealed under the new master key, because what was stored before still needs them; everything stored or changed from then on uses the new ones only.

A list of what existed at that moment is sealed with them: every item with its version and a digest of its details, and the same for each earlier version that is kept. The replaced keys count for exactly that and nothing else. So even someone who has the lost device and controls the server cannot pass off new or changed files as yours; the apps show those as unreadable. They could still show you an older state of something that existed before, which the warning about older copies is for.

- The recovery key and any file made with `drive-cli backup-key` hold the replaced keys, so make both again.
- Links of file requests carry a fingerprint of the old key and have to be shared again. What was already sent through them still opens.
- Share links keep working, and the apps can still show them. Whoever has the lost device may have copied them, so turn off the ones that matter and share anew.
- Apps and command lines from before this feature are told to update instead of showing older files as damaged.
- The server's own `API_TOKEN` keeps working. If a lost machine had it, for example in a script, change it in the server's settings too.
- After restoring the server from a backup that was made before the lock-out, lock the device out again.
- A device that is switched off hears of the lock-out when it next reaches the server. Until then it knows only the replaced keys.

### Links and File Requests

A link opens in any browser, so its page has to come from your server. The key is in the part of the link after `#`, which browsers do not send, and the page opens the file itself. So the server sees neither the key nor the contents, as long as it hands out the page as it is. Somebody who has taken over the server could hand out another page to whoever opens a link then. This concerns only what is opened or sent through links and file requests, not the apps.

The apps can show a link again, as text or as a QR code. For that, the part after `#` is kept with the link on the server, sealed on the device with the vault's key and bound to that link and what it is for, so the server cannot open it or pass it off as another link's. When **I lost a device** gives the vault new keys, these records are sealed again with the new one, and what the replaced key sealed no longer counts. Links from earlier versions of the apps, or made while the server was older, work as before but cannot be shown again.

When a link ends can be changed. Its password cannot: the password is part of how the link is sealed, so **Change password** makes a new link to the same thing as it is now and ends the old one.

A request that was turned off or has run out stays in the list while files that were sent through it wait to be collected. Files that turn out to be damaged can be removed after **Collect files**.

### Deleting the Account

**Delete my account** in the apps empties the server: all records at once, and the encrypted contents right after. A new account can then be made, unless registration is closed. Copies in the server's backups go when those get too old. See [docs/delete-account.md](docs/delete-account.md).

### Commit Rules

`POST /api/v1/nodes` returns `409 Conflict` and changes nothing unless every chunk is on disk with the declared size, and the node is either new or live at exactly `version - 1`. Deleted nodes cannot be overwritten. Repeating an already stored commit returns the stored node.

---

## License

Copyright © 2026 OpsDesk (mrzta).

OpsDesk Drive is open source under the **GNU Affero General Public License, version 3** (`AGPL-3.0-only`). You may use it, also at work, read it, change it and pass it on. If you pass on a changed version, or let others use one over a network, they must get your changes under the same licence. There is no warranty. The full text is in [LICENSE](./LICENSE).

The libraries that it uses have licences of their own, such as MIT, Apache 2.0 and MPL 2.0. The Windows app comes with parts of Microsoft's Windows App SDK, which are under Microsoft's terms.
