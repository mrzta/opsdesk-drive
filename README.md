# OpsDesk Drive

**Your own private cloud for files and photos, on your own server.** Like Google Drive and Google Photos, but everything is encrypted on your devices before it leaves them. Nobody else can look inside, not even whoever runs the server.

![Photos in the Windows app](docs/pictures/windows-photos.png)

- **Files** in a folder on your PC that is the same on all your devices, on Windows and Ubuntu
- **Photos and videos** that your phone backs up by itself, sorted by day, with albums and memories
- **Search** for "dog on a beach". Your own device looks at the photos, nobody else does
- **Shared folders** for several people on the server, who can change files or only look
- **Links** to share a file or folder, with a password and an end date, and links for others to send you files
- **Family and friends** on the same server, each with a private drive of their own
- **Earlier versions** and a trash, to get back what was changed or deleted
- **End-to-end encryption** that is also made to withstand quantum computers, and open source

![Files, photos and one of them on Android](docs/pictures/android.png)

## Set it up

### 1. The server

You need a computer with Ubuntu or Debian that is always on, such as a rented one, and a name that points to it, such as `drive.example.com`. Run this line on it:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash
```

It asks a few questions, gets a certificate, and shows **your admin login** at the end.

**Rather click than type?** This line gets everything that is missing, and then asks the same [on a page in the browser](docs/server.md#in-the-browser). You can turn the drive off, update it and back it up there later:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- --browser
```

**Do you have a Kubernetes cluster?** Use the [Helm chart](docs/kubernetes.md).

### 2. The apps

| For | Get it |
|---|---|
| **Windows** 10 and 11 | [Microsoft Store](https://apps.microsoft.com/detail/9NJK8L97RDM1) |
| **Android** 8 and newer | [Download the app](https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-android.apk) |
| **Ubuntu** 24.04 and newer | [Snap Store](https://snapcraft.io/opsdesk-drive), or `sudo snap install opsdesk-drive` |

For Ubuntu on ARM64, or without the Snap Store:

```bash
wget -O /tmp/opsdesk-drive.deb "https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-ubuntu-$(dpkg --print-architecture).deb" && sudo apt install /tmp/opsdesk-drive.deb
```

### 3. Sign in

1. Open the app, and type the address of your server and the admin login.
2. Choose a password of your own. Only you ever know it.
3. Write the recovery key on paper. **It is the only way back in if you forget your password.** Nobody can reset it for you.

On your other devices, sign in with the same username and your own password.

## Use it

| To | Do this |
|---|---|
| Add files | Put them in the **OpsDesk Drive** folder on your PC, or tap **+** on the phone |
| Back up the photos of your phone | **Account**, then **Photo backup** |
| Share something | Right-click it, or tap its dots, and choose the link |
| Invite someone | **People and server** on Windows, **People on this server** on Android. They scan a code or tap a link |
| Get something back | **Trash**, or the version history of the file |
| Leave a device | **Sign out**. It removes everything of the drive from that device |

New to all this? The [simple guide](docs/simple-guide.md) takes you through every step.

## Look after it

- **Keep a second copy.** Connect another disk to the server and run the line once with it. It then copies everything daily:

  ```bash
  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --backup-to /mnt/backup/opsdesk
  ```
- **Updates come by themselves.** The server looks for a new version of itself, Caddy and PostgreSQL every night, and goes back to the old one if the new one does not work. A server from before version 1.1.5 needs the setup line once more for this. The stores update the apps, and the Android app does it itself once you have tapped **Update** the first time. Only the `.deb` needs its line again. [What is new](https://github.com/mrzta/opsdesk-drive/releases)

## Read more

- [Onboarding](docs/onboarding.md): from an empty server to a drive that everybody uses, with checklists
- [The server](docs/server.md): all options, where the files are, backups, taking it off
- [On Kubernetes](docs/kubernetes.md): several machines, of which one may break
- [How it works](docs/how-it-works.md): the encryption, and what the server can and can't see
- [Several people on one server](docs/several-people.md)
- [Deleting an account](docs/delete-account.md)
- [Development](docs/development.md): build, test and check it yourself

## Licence

Copyright © 2026 OpsDesk (mrzta). Open source under the [GNU Affero General Public License, version 3](LICENSE) (`AGPL-3.0-only`). You may use it, also at work, read it, change it and pass it on. If you pass on a changed version, or let others use one over a network, they must get your changes under the same licence. There is no warranty.

The libraries that it uses have licences of their own, such as MIT, Apache 2.0 and MPL 2.0. The Windows app comes with parts of Microsoft's Windows App SDK, which are under Microsoft's terms.
