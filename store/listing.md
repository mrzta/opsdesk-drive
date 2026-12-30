# OpsDesk Drive - Microsoft Store listing

Draft for the Store submission. Facts come from this repository.

## Identity

- Display name: **OpsDesk Drive**
- Package/application name: `ZeshanTariq.OpsDeskDrive`, Store ID `9NJK8L97RDM1`
- Publisher display name: Zeshan Tariq
- Category: Productivity (suggestion)
- Price: free. The app is open source under the AGPL 3.0

## Short description (at most 100 characters)

End-to-end encrypted cloud drive for your own server, with post-quantum crypto.

## Long description

The Store shows plain text, so the headings go there in capitals. Paste it from the text file that comes with
each package.

OpsDesk Drive is your own private cloud for files and photos, like the big ones, but
nobody else can look inside. Everything is encrypted on your PC before it leaves it.
The server stores the encrypted data but cannot read it: it never sees your password,
your file or folder names, or the contents of your files.

### Before you start

You need one of these two. The app does nothing without it, as there is no company
behind it that keeps your files.
- An invitation to the server of somebody you know, or
- a server of your own: a computer with Debian or Ubuntu that is always on. You can
  rent one.

### How to start with an invitation

1. Install this app.
2. Click the link in your invitation, and then Open OpsDesk Drive. The app opens with
   everything filled in.
3. Choose a username and your own password, and click Join.

### How to start with your own server

1. Open github.com/mrzta/opsdesk-drive and follow step 1 of the simple guide there.
   You paste one line on the server. At the end it shows your server's address, a
   username and a starting password.
2. Open this app, click Server and type that address.
3. Type the username and the starting password, and click Sign in.
4. Choose your own password. It needs at least 12 characters, and four random words
   are good.

### Then, for everybody

1. Save your recovery key when the app shows it, on paper or in a password manager. If
   you forget your password, this key is the only way back to your files. Nobody can
   reset the password for you.
2. Open the folder OpsDesk Drive in File Explorer. Whatever you put there is on all
   your devices.
3. Look at the OpsDesk Drive icon near the clock. It shows whether everything is up to
   date.

### How to do everyday things

- Add files: put them into the OpsDesk Drive folder, or click New and then Upload
  files.
- See your photos: click Photos. They are sorted by day, and you can put them in
  albums.
- Share something: right-click it in the OpsDesk Drive folder and choose Copy share
  link. Whoever has the link can open it, so send it only to people you trust.
- Send a link again, or turn it off: click Shared links.
- Let others send you files: click File requests, and then New request.
- Get back something you deleted: click Trash.
- Get back an earlier version: right-click the file in the folder and choose Version
  history.
- Keep other folders of your PC safe too: click Backup.
- Let family or friends use your server: click People and server, and then Invite
  someone. Each person has a separate drive that nobody else can read, not even you.
- Leave this PC: open Settings and click Sign out. It removes everything of the drive
  from this PC. Your files stay in your drive.
- Forgot your password: click Forgot password? on the sign-in page and type your
  recovery key.

There is an app for Android phones and for Ubuntu as well. Your server's own page has
the links.

### More that it can do

- Two-step sign-in, a list of your devices, and "Lost a device?", which locks a lost
  one out.
- Find photos by what they show, worked out on your PC.
- Choose which folders are on this PC. Files that you have not opened yet take up no
  space.
- Pause on metered connections or battery saver, limit the speed, and leave out files
  by name.
- Choose how long the trash and earlier versions are kept.
- A problem report without names or addresses, which you can read before you save it.

### For those who want to know

The encryption is post-quantum by default: ML-KEM-1024 (NIST FIPS 203) together with
X25519, SHA3-256 and AES-256-GCM, with authenticated file details so the server cannot
forge files or move them between folders. Keys are made from your password with
Argon2id and stay on your devices; the server keeps only wrapped copies that it cannot
open. Files that others send you through a file request are encrypted the same way, in
their browser, before they are uploaded. All traffic goes over HTTPS. A certificate
that your server made itself is shown once for you to compare, and then only that one
is trusted.

The app has no telemetry and no advertising. It is open source under the AGPL 3.0:
github.com/mrzta/opsdesk-drive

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
  see docs/development.md). A test account is needed to get past sign-in, as there is no public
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
- The app is open source under the AGPL 3.0 (`LICENSE`).
