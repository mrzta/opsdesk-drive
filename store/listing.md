# OpsDesk Drive - Microsoft Store listing

Draft for the Store submission. Facts come from this repository.

## Identity

- Display name: **OpsDesk Drive**
- Package/application name: `ZeshanTariq.OpsDeskDrive`, Store ID `9NJK8L97RDM1`
- Publisher display name: Zeshan Tariq
- Category: Productivity (suggestion)
- Price: not set in this repository; the licence is free for personal,
  non-commercial use

## Short description (at most 100 characters)

End-to-end encrypted cloud drive for your own server, with post-quantum crypto.

## Long description

OpsDesk Drive keeps your files in sync with your own server, encrypted end to end
on your PC before anything leaves it. The server stores the encrypted data but
cannot read it: it never sees your password, your file or folder names, or the
contents of your files.

**You need your own server.** OpsDesk Drive is a client, not a cloud service. The
server is installed separately on a Debian or Ubuntu machine (or run with Docker
for development) from this project's repository at
`github.com/mrzta/opsdesk-drive`. There is no account with the publisher and no
publisher-run service. Until a server address is entered, the app cannot sign in
or sync anything.

The encryption is post-quantum by default: ML-KEM-1024 (NIST FIPS 203) together
with X25519, SHA3-256 and AES-256-GCM, with authenticated file details so the
server cannot forge files or move them between folders. Keys are derived from your
password with Argon2id and stay on your devices; the server keeps only wrapped
copies that it cannot open. There is no way to recover a lost password, so keep a
recovery key or a key backup. Files that others send you through a file request
link are encrypted the same way, in their browser, before they are uploaded.

On Windows the app syncs a folder in File Explorer in the background, so your
files are ordinary files on your disk as well. From the app you can:

- Sign in to your server, join with an invitation, or use two-step sign-in.
- Upload, download, preview, rename, move, star and delete files and folders.
- Restore deleted items from the trash, or earlier versions of a file.
- Share a file or folder with a link, optionally protected by a password.
- Create file requests so that others can send files to your server.
- Look through your photos and videos by month and day, with albums and memories,
  and find them by what they show, worked out on your PC.
- Invite others to your server and see how it is doing, if you run it. Everybody has
  a separate drive, and nobody can read anybody else's files.
- Lock out a device that you lost, and delete your account.
- See devices, activity, storage usage, and set how long the trash and versions
  are kept.
- Back up chosen folders continuously, change your password and manage a
  recovery key.
- Use a right-click menu in File Explorer for items inside a synced folder.
- Pause on metered connections or battery saver, limit transfer speeds, set
  ignore patterns and free up disk space.
- Save a redacted problem report when something goes wrong.

All traffic between the app and your server is encrypted with HTTPS. A
self-signed certificate is shown once as a fingerprint for comparison and then
pinned.

## Features (bullets for the Store form)

- End-to-end encryption: the server stores only data it cannot read.
- Post-quantum hybrid encryption of your drive (ML-KEM-1024 + X25519 + SHA3-256 +
  AES-256-GCM).
- Background two-way sync with a File Explorer folder.
- Works with your own self-hosted server - no publisher account or subscription.
- Password-derived keys with Argon2id; recovery key support.
- Continuous backup of folders you choose.
- Trash, file versions and restore.
- Share links (with optional password) and file requests.
- Two-step sign-in, device list and activity log.
- Configurable retention for trash and versions.
- Photo gallery by month and day, with albums, memories, video playback and photo details.
- Explorer right-click menu, recent files, stars and previews.
- Transfer speed limits, ignore patterns, pause on metered connections or
  battery saver, and free-up-space options.
- Redacted, locally saved problem reports.

## Search terms (7)

1. encrypted cloud storage
2. self-hosted cloud
3. zero knowledge
4. post-quantum encryption
5. file sync
6. private cloud drive
7. secure backup

## Why `runFullTrust` is needed

`runFullTrust` is required because OpsDesk Drive is a full-trust WinUI 3 / .NET
desktop application, not a sandboxed web-style app:

- It keeps the `OpsDesk Drive` folder in the user's profile in sync, reads any
  folders the user chooses to back up, and does both in the background while the
  window is closed.
- It starts `OpsDeskDriveSync.exe` as a startup task (`windows.startupTask`) and
  runs it as a full-trust process; the manifest also declares the File Explorer
  context-menu extension, whose COM classes are served by
  `OpsDeskDriveMenu.dll` through a surrogate server.
- It keeps its settings, log and sync state under the user's `%LOCALAPPDATA%`
  folder, and stores the DPAPI-protected sign-in there.
- It uses the desktop file pickers, the shell, and the usual Win32 APIs of the
  WinUI 3 desktop template.

The package also declares `internetClient`, because the app talks to the user's
server, and `privateNetworkClientServer`, because that server may be on the same
local network (for example `192.168.x.x` with a self-signed certificate).

## Notes for certification

- **The app needs a server.** It is a client for the self-hosted OpsDesk Drive
  server in this repository; the publisher runs no service. A reviewer needs a
  reachable HTTPS server address, or can start the development server from the
  repository (`docker compose up -d postgres`, then `cargo run -p drive-server`;
  see README). A test account is needed to get past sign-in, as there is no public
  sign-up. Server address and test credentials should be put in the submission
  notes by the publisher.
- First run shows the welcome/onboarding pages; the server address is typed in
  the app (an `http://` address is accepted only for a server on the same computer,
  otherwise HTTPS is required).
- The package handles `opsdeskdrive:` links, which open the invitation to a server
  in the app.
- Two-step sign-in, a recovery key and a password change are optional features;
  they are not needed for the basic review.
- The File Explorer context menu appears only for items inside a folder that has
  been synced by the app; it is expected to be absent elsewhere.
- The Store build does not update itself: the update section is hidden and
  updates come from the Store. The GitHub-installer build keeps its own updater.
- The package is x64 only and is unsigned by the publisher; the Store signs it.
- No telemetry or advertising is included, so there is nothing to opt out of.
- The app is proprietary but free for personal, non-commercial use
  (`LICENSE`).
