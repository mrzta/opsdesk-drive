# Privacy Policy - OpsDesk Drive for Windows

Draft, written from what the code in this repository does. Last updated:
26 December 2026. It should be reviewed before it is published, and the
publisher's name and contact details completed.

## In short

- OpsDesk Drive is a client for a server **you** run. The publisher does not
  operate a service and does not collect your data.
- The app has no telemetry, analytics, advertising or tracking.
- Your files are encrypted on your PC before they are sent. Your password,
  file names, folder names and file contents are never sent in readable form.
- The only network services the app uses are your own server (and, in the
  GitHub-installer build only, GitHub to check for updates).

## Who this is about

OpsDesk Drive is published by Zeshan Tariq ("we", "the publisher"). The app is
a Windows client for the self-hosted OpsDesk Drive server, which you or your
organisation install and control. Because the server is yours, you are the
controller of the data stored on it; the publisher never receives it.

## Data the app keeps on your device

The app and its sync program keep data under your Windows user profile:

- **The synced folder** (`%USERPROFILE%\OpsDesk Drive`): ordinary, readable copies of the files you sync. They are on your
  disk like any other file, and you can open, move or delete them.
- **The app data folder** (`%LOCALAPPDATA%\OpsDeskDrive`, or the package's local
  data folder when installed from the Microsoft Store):
  - `settings.json`: the server address, the account email, your preferences,
    and - only if you stay signed in - the session token and key-encryption key.
    These two secrets are encrypted with Windows DPAPI for your Windows account
    and are never written in plain text. An optional GitHub token, used by the
    GitHub-installer build for update checks, is protected the same way.
  - The sign-in of the sync program, encrypted by Windows for your account: in
    `account.bin` for the Store version, otherwise in Windows Credential Manager.
  - `sync.log`: a log of the sync program, kept to about 1 MiB (older lines are
    dropped).
  - `folders.json`, `selection-*.json` and `deleted-*.json`: which local folders
    belong to which vault, your sync selection, and deletions not yet sent.
  - `history` and `freshness-*.bin`: how new the server's copy of your drive has
    been, encrypted, to notice when it shows an older one. Kept after signing out.
  - `pieces-*.bin`: fingerprints of the parts of large files you changed,
    encrypted, so that only changed parts are sent again.
  - `photo-search` and `photo-model`, only if you turn on finding photos by what
    they show: the encrypted results, removed when you sign out, and the
    recognition model.
  - `status.json`, `details-pane.txt` and `crash.log`: UI state and error
    details. `crash.log` stays on your PC.
- **Updates folder** (GitHub-installer build only): a downloaded installer.

Uninstalling the Store version removes its program files and its app data folder
with the sign-in. The version from GitHub removes its program files and its
sign-in, and leaves the app data folder. In both cases the synced folder and
anything on your server remain until you delete them yourself.

## Data sent to your server

When you sign in, register, or sync, the app sends requests over HTTPS to the
server address you typed. These can contain:

- your email address, used as the account name;
- a wrapped copy of your key material (encrypted with a key derived from your
  password; the server cannot open it);
- encrypted file chunks and encrypted metadata (file and folder names, sizes,
  parent folders and versions are sealed before they leave the PC);
- the session token, so the server knows the request is yours;
- device names, share links, file requests, activity and usage requests, when
  you use those features.

Like any server, yours can see your IP address and when you connect. It also
knows the account email, how much encrypted storage is used, and the sizes and
timestamps of encrypted objects.

The server **cannot** see your password, the keys derived from it, file or folder
names, or file contents. Keys are derived with Argon2id on your device; the
encryption is ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM by default. There is
no way for the publisher or the server operator to recover a lost password,
which is why the app offers a recovery key.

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
  allowed for localhost or private development addresses). If the server has a
  self-signed certificate, the app shows its fingerprint once for you to
  compare, then trusts only that certificate.
- **GitHub** (GitHub-installer build only): to check for a new release and
  download it, and to open a release page when you ask. The Microsoft Store
  build does not update itself; the Store handles its updates, and the update
  controls are hidden.

The app contains no advertising, analytics or crash-uploading code. The
Microsoft Store may itself collect installation and usage information under
Microsoft's own privacy statement; that is outside the app.

## Finding photos by what they show

This is off until you turn it on in Settings. Your PC then looks at the photos in
your drive itself. The photos and the words you search for are not sent to anyone
for this. The app gets the recognition model from your own server, and stores what
it found there, encrypted, so that your other devices can use it. The server can
see how much there is and when it arrives, not what it says. You can erase it from
the server and all devices in Settings.

## Your choices

- Sign out in the app to remove the saved session; clear the app data folder to
  remove all local settings.
- Delete, trash, restore or permanently delete items in the app; the trash and
  kept versions expire after the retention you choose (30, 90 or 365 days, or
  always) when the server's garbage collector runs.
- Delete the synced folder's files like any other files.
- On the server, you (as its administrator) control the database and the
  encrypted blobs, and can delete them.

Versions after 0.1.25 have "Delete account" in Settings, which removes the
account and everything in it from the server. With older versions, the server
administrator removes the account's data. See `docs/delete-account.md`.

## Children

The app is a general-purpose file tool and is not directed at children. It
collects nothing itself.

## Changes

This is a draft. If it changes, the new version will be published with the app
listing.

## Contact

Questions can be raised at the project repository:
`github.com/mrzta/opsdesk-drive`.
