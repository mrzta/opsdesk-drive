# Privacy Policy - OpsDesk Drive for Windows

Last updated: 30 December 2026.

## In short

- OpsDesk Drive is a client for a server **you** run. The publisher does not
  operate a service and does not collect your data.
- The app has no telemetry, analytics, advertising or tracking.
- Your files are encrypted on your PC before they are sent. Your password,
  file names, folder names and file contents are never sent in readable form.
- The app connects only to your own server. The version installed from GitHub
  also asks GitHub for updates.

## Who this is about

OpsDesk Drive is published by Zeshan Tariq ("we", "the publisher"). The app is
a Windows client for the self-hosted OpsDesk Drive server, which you or your
organisation install and control. Because the server is yours, you are the
controller of the data stored on it; the publisher never receives it.

## Data the app keeps on your device

The app and its sync program keep data under your Windows user profile:

- **The synced folder** (`%USERPROFILE%\OpsDesk Drive`): ordinary, readable copies of the files you sync. They are on your
  disk like any other file, and you can open, move or delete them. What you delete on
  another device goes to the Recycle Bin of this PC. Removed when you sign out.
- **The app data folder** (`%LOCALAPPDATA%\OpsDeskDrive`, or the package's local
  data folder when installed from the Microsoft Store):
  - `settings.json`: the server address, your username, your preferences,
    and - only if you stay signed in - the session token and key-encryption key.
    These two secrets are encrypted with Windows DPAPI for your Windows account
    and are never written in plain text. An optional GitHub token, used by the
    GitHub-installer build for update checks, is protected the same way.
  - The sign-in of the sync program, encrypted by Windows for your account: in
    `account.bin` for the Store version, otherwise in Windows Credential Manager.
  - `sync.log`: a log of the sync program, kept to about 1 MiB (older lines are
    dropped).
  - `folders.json`, `selection-*.json`, `deleted-*.json`, `delete-guard-*.json` and
    `went-back-*`: which local folders belong to which vault, your sync selection,
    deletions not yet sent, your answers about many deletions at once, and whether the
    server was put back from a backup.
  - `history` and `freshness-*.bin`: how new the server's copy of your drive has
    been, encrypted, to notice when it shows an older one. Kept after signing out.
  - `backup-*.json`: which other folders of this PC you chose to keep a copy of. Kept
    after signing out, so that signing in again does not store everything twice.
  - `pieces-*.bin`: fingerprints of the parts of large files you changed,
    encrypted, so that only changed parts are sent again.
  - `photo-search` and `photo-model`, only if you turn on finding photos by what
    they show: the encrypted results, removed when you sign out, and the
    recognition model, which holds nothing of yours.
  - `PhotoPreviews`: small pictures of your photos, as encrypted as they are on your
    server, and a list of codes for photos that hold no date, which does not say what
    they are. Removed when you sign out.
  - `status.json`, `details-pane.txt` and `crash.log`: UI state and error
    details. `crash.log` stays on your PC.
- **Updates folder** (GitHub-installer build only): a downloaded installer.

- **The Windows Application log**, which other users of the same PC can read: that
  the app started, synced or had a problem, with counts, times and error codes. It
  never holds names, paths, addresses, passwords or keys.

**Signing out** removes the synced folder with all files in it, your sign-in, your
username, the small pictures and all notes about your files from this PC. If something
is only on this PC, or your server cannot be asked, the app tells you first and lets you
decide. What was deleted from the synced folder goes from the Recycle Bin too. The files
stay on your server. What stays on the PC: the server's address, your preferences, and
what is marked above as kept. Windows and other programs may still remember names or
small pictures of files that you opened, such as in a list of recent files.

A session that ran out, or that you ended from another device, only asks for your
password again and removes nothing.

Uninstalling the Store version removes its program files and its app data folder
with the sign-in. If the version from GitHub was on the same PC before, the app data
folder stays, so sign out before you uninstall. The version from GitHub removes its
program files and its sign-in, and leaves the app data folder. In all cases the
synced folder and anything on your server remain until you delete them yourself.

## Data sent to your server

When you sign in or sync, the app sends requests over HTTPS to the server address
you typed. These can contain:

- a fixed code made from your username. The username itself is not sent, but
  somebody who runs the server and guesses it can check the guess;
- proof that you know your password, not the password itself;
- a wrapped copy of your key material (encrypted with a key derived from your
  password; the server cannot open it);
- encrypted file chunks and encrypted metadata (file and folder names, sizes,
  parent folders and versions are sealed before they leave the PC);
- the session token, so the server knows the request is yours;
- share links, file requests, the names of your devices and what you did, with
  their names and texts encrypted.

Like any server, yours can see your IP address and when you connect. It also
knows how much encrypted storage is used, and the sizes and times of encrypted
objects.

The server **cannot** see your username, your password, the keys derived from it,
file or folder names, or file contents. Keys are derived with Argon2id on your device; the
encryption is ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM by default. There is
no way for the publisher or the server operator to recover a lost password,
which is why the app offers a recovery key.

## If somebody invited you to their server

Whoever runs the server sees how much you store, how many files and devices you have
and when you were last active, and can pause or remove your account. They cannot read
your files, their names or your password. The name and email address that they typed for
you are encrypted with their own key. If they let their server send you the invitation,
that server and their email provider see your address.

All this is about the app. If you open your drive in a browser instead, the page comes from
that server each time, and whoever controls it could change it and read your files.

## Sharing and file requests

If you create a share link, anyone with that link (and the password, if you set
one) can fetch the shared item through your server. If you create a file
request, anyone with the request link can upload a file to your server. These
actions are your choice, and you revoke or disable them in the app. Their pages
are served by your server, not by the publisher.

## Problem reports

The app can build a problem report for you. It is generated on your PC, cleaned
of names, file and folder paths, email addresses, server addresses, identifiers
and tokens, and shown to you before anything is saved. You choose where to save
it. The app does not send it anywhere; you decide whether to share it.

## Network connections

- **Your server**, at the address you enter, over HTTPS (plain HTTP is only
  allowed for a server on this same computer). If the server has a
  self-signed certificate, the app shows its fingerprint once for you to
  compare, then trusts only that certificate.
- **GitHub** (GitHub-installer build only): to check for a new release and
  download it, and to open a release page when you ask. The Microsoft Store
  build does not update itself; the Store handles its updates, and the update
  controls are hidden.

The app contains no advertising, analytics or crash-uploading code. The
Microsoft Store may itself collect installation and usage information under
Microsoft's own privacy statement; that is outside the app.

## Your photos

The Photos page sorts pictures and videos on your PC. Dates and the names of albums
are encrypted together with the file names. So that your other devices need not
download whole photos to show many of them, the app makes a small picture of each,
encrypts it and stores it on your server. The server can see which files have one
and which ones a device asks for together, not what is in them.

If a photo holds the place where it was taken, its details show the coordinates.
Only when you click "Map" does your web browser open openstreetmap.org with them.

## Finding photos by what they show

This is off until you turn it on in Settings. Your PC then looks at the photos in
your drive itself. The photos and the words you search for are not sent to anyone
for this. The app gets the recognition model from your own server, and stores what
it found there, encrypted, so that your other devices can use it. The server can
see how much there is and when it arrives, not what it says. You can erase it from
the server and all devices in Settings.

## Your choices

- Sign out in the app to remove your files, your sign-in and all notes about them from
  this PC; clear the app data folder to remove all local settings.
- Delete, trash, restore or permanently delete items in the app; the trash and
  kept versions expire after the retention you choose (30, 90 or 365 days, or
  always).
- Delete the synced folder's files like any other files. They then go to the trash of
  your drive, too.
- On the server, you (as its administrator) control the database and the
  encrypted blobs, and can delete them.

"Delete account" in Settings removes your account and everything in it from the
server. If the server makes backups, encrypted copies stay in them for 30 days,
unless whoever runs the server chose another number.

## Children

The app is a general-purpose file tool and is not directed at children. It
collects nothing itself.

## Changes

A new version of this policy is published at this address, with a new date.

## Contact

Questions can be asked at the project's page:
https://github.com/mrzta/opsdesk-drive/issues
