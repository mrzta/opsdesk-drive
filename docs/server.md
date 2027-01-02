# The server

For who runs it. The [simple guide](simple-guide.md) has the first steps.

## Install and update

On Debian or Ubuntu, for Intel, AMD and ARM64:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash
```

It asks for the name of your drive, shows whether that name points to this machine and what to change if not, asks you to accept Docker's terms before installing it, and gets a certificate that renews itself. Nothing is changed before you agree. From then on, it [updates itself](#updates).

Without questions, for example from a script, point a DNS name at the machine, open ports 80 and 443, and give the name:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --accept-docker-terms
```

**Only the owner gets in.** There is no open sign-up. At the end, the installer shows an admin login once: a username and a starting password. The app asks for it on the first sign-in and then for a password of your own, which the server never sees. The server keeps only a salted value of the starting password, and deletes that too once you have used it. If you lose it before, run the line again. Others come in with an [invitation](several-people.md).

**All traffic is encrypted.** Port 80 only sends visitors to HTTPS, the database and the server itself are not reachable from outside, and the installer stops with an error when there is no valid certificate. The apps refuse `http://` addresses, except on the same computer for development.

IPv6 is used when the machine has it: add an AAAA record with its address next to the A record.

Settings are in `/opt/opsdesk-drive`, which only root can read.

## In the browser

Everything in one: this line installs what is missing, and then opens a page in the browser that asks the same questions, and looks after the server later:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- --browser
```

The terminal shows an address, a fingerprint and a password that works once. Open the address on your PC. The browser warns you, as the page made its own certificate. Compare the fingerprint in the browser's details of the certificate with the one in the terminal, and go on if they are the same.

On the page, you can set up a server or put one back from a backup, turn it off and on, update it, change where you use it, add a second copy, back up now and check it, and make a new admin login. It runs the same installer, so a server from the setup line can be looked after here as well, and the other way round. Your files and the apps do not notice which way you took.

- **Nothing of it stays.** The page ends with **Finish**, with Ctrl+C, when the terminal is closed, or after two hours without use. Work that was started goes on without it, and takes its traces away when it is finished. Docker only keeps the program itself, without any passwords, until the next update. Run the line again to come back. If a new server got ready meanwhile, its login was not shown to anybody: choose **Make a new one** next to **Admin login**.
- **A try that did not work does no harm.** Open the page again, and it asks its questions once more. Only the new answers count. Once somebody uses the server, it cannot be set up anew by mistake.
- **If a backup does not come back,** the drive stays off, so that nobody begins with an empty one. The page asks where the backup is and where the files go, and tries again. What is on the drive already is only replaced once the whole backup is back. You can also do without it, which leaves the backup as it is.
- **Each tab signs in by itself.** A second one needs the newest password in the terminal, and ends the first.
- **Whoever opens this page rules the machine,** as with everything that reaches Docker. So it has no permanent address, the password works once, and it is best not to let port 8443 through the firewall for longer than you need. To leave it closed altogether, start the page as below with `-p 127.0.0.1:8443:8443`, run `ssh -L 8443:127.0.0.1:8443 root@1.2.3.4` on your PC, and open `https://127.0.0.1:8443`.
- **With Docker there already,** you can do without the script. This starts the same page:

  ```bash
  sudo docker run --rm -it --pull always --log-driver none -p 8443:8443 -v /var/run/docker.sock:/var/run/docker.sock ghcr.io/mrzta/opsdesk-drive-server:setup
  ```

  If the settings of your drive are not in `/opt/opsdesk-drive`, add `-e INSTALL_DIR=/your/folder` after `docker run`.
- **It behaves well beside others.** If a web server uses ports 80 and 443, the drive goes behind it. It is for Debian and Ubuntu, not for Docker Desktop.
- `--cert`, `--private-dns`, moving the files and taking the drive off are only in the terminal.

## Options

They go after the name of the setup line:

| Option | Use |
|---|---|
| `--port 9443` | Another port than 443. Port 80 is still needed for an automatic certificate. |
| `--self-signed` | For a server the internet cannot reach. An address such as `192.168.1.20` will do as the name. The apps show the certificate's fingerprint once, to compare with the one the installer prints, and accept only that certificate from then on. |
| `--cert FILE --key FILE` | Your own certificate, from an authority that phones and PCs trust. |
| `--behind-proxy ADDRESS` | Behind nginx, Traefik or another proxy that has the public certificate. `ADDRESS` is where the proxy connects from, `127.0.0.1` on the same machine. The connection from the proxy is HTTPS too, on port 9443. The installer prints what the proxy needs. |
| `--behind-proxy docker:NAME` | The same for a proxy in a Docker container on this machine, with the name that `docker ps` shows. No port is opened to the outside, and the installer offers to add the lines that a Caddy needs. It also notices such a proxy by itself. |
| `--behind-proxy off` | Back to a server of its own, with `--auto-cert` or `--self-signed` and a `--port`. |
| `--data-dir FOLDER` | Keeps the encrypted files in this folder, such as `/mnt/data/opsdesk-drive`. See [Where the files are](#where-the-files-are). |
| `--backup-to FOLDER` | Copies everything to another disk once a day. See [Backups](#backups). |
| `--backup-to s3://BUCKET` | The same, to [a bucket somewhere else](#backups-to-a-bucket). |
| `--restore-from FOLDER` | Fills a new, empty server from such a backup. `s3://BUCKET` works here too. If it does not work, the drive stays off. Run the same line again to try once more, with `--data-dir` if the disk was too small. |
| `--without-restore` | After a backup that did not come back: goes on with what is there, or with an empty drive. The backup stays as it is. |
| `--no-auto-update` | Does not [update by itself](#updates). `--auto-update` turns it on again. |
| `--no-photo-search` | Leaves out the 390 MB with which the apps find photos by what they show. `--photo-search` gets them later. |
| `--web-interface` | Lets people open their drive [in a browser](#drives-in-a-browser) too. `--no-web-interface` turns it off again. |
| `--accept-docker-terms` | Installs Docker without asking, if it is missing. |
| `--private-dns` | Encrypts the DNS lookups of the whole machine (DNS over TLS, to Quad9 and Cloudflare), so that the provider does not see them. Needs outgoing TCP port 853. |

`install.sh --help` lists the rest.

## Drives in a browser

For a Mac, an iPhone, or a PC where nothing may be installed, people can open their drive at `https://ADDRESS/drive`. It is off until you turn it on:

```sh
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --web-interface
```

Or switch it on in [the setup page](#in-the-browser). In a compose file of your own it is `WEB_INTERFACE=on`.

**Think about it first.** The page comes from this server each time. Somebody who breaks in here could change it and read the files of everybody who signs in there, and the folders that others share with them. The apps do not have this weakness. [More about it](how-it-works.md#in-the-browser).

People can look at their files and photos there, save and add them, rename and move them, and get things back from the trash. With an invitation, they can also join. Shared folders, links, earlier versions and deleting for good are only in the apps.

## Updates

Every night between three and five, by the clock of the machine, the server asks GitHub for the newest version and installs it. The apps follow a day later at the earliest, as the server goes first. A server from before version 1.1.5 needs the setup line once more for this.

An update first downloads everything, then turns the drive off for a moment, saves a copy of the database, and starts the new version. **If that does not start or cannot be reached, everything goes back to how it was:** version, settings, certificates and database. That version is not tried again, only the next one. If something else is in the way, such as no room for the copy of the database, the drive runs on as it was, and the update is tried again the next night. The apps of whoever manages the server then say that it could not update itself, and so does the server's email. The same holds when you run the setup line yourself.

```bash
sudo bash /opt/opsdesk-drive/update.sh                  # look for a new version now
systemctl list-timers opsdesk-drive-update.timer        # when it looks next
sudo journalctl -u opsdesk-drive-update.service         # what happened at night
```

To decide yourself, run the setup line once with the name and `--no-auto-update`. Then the first screen of the Android app tells you about new versions, and the setup line installs them.

**Caddy and PostgreSQL** are made by others and get fixes of their own. In a night without a new version of the drive, the server looks for newer ones of these two, in the versions that go together with it (Caddy 2 and PostgreSQL 19). It installs them in the same careful way: first a copy of the database, and everything back if something does not run. If both are new and it does not work, each is tried alone in the nights after. Ones that did not work are not tried again, only the next ones.

The newest five copies of the database stay in `/opt/opsdesk-drive/backup`. They are no backup, as they are on the same disk and without the files. New versions come from the [releases](https://github.com/mrzta/opsdesk-drive/releases) of this project, over HTTPS, as with the setup line. They cannot read your files either way: those are encrypted on your devices.

The server's own image holds the server and nothing else: no shell, no package manager and no tools. So there is little in it that can have a hole. `docker exec ... sh` does not work there for that reason. The server's own commands do, such as `docker exec opsdesk-drive-drive-server-1 drive-server backup`.

## Where the files are

Without options, the installer asks for a folder and suggests the largest disk. Pressing Enter without a larger disk keeps them in Docker's own folder. It says at the end where they are. To move them later, run the line again with the name and `--data-dir FOLDER`: the drive is off while they are copied, and the old copy stays until you delete it. The folder needs a Linux disk format, such as ext4, and must be a folder on the disk instead of the whole disk. The database with the encrypted names stays in Docker's folder.

**If the disk is missing,** the server does not start, instead of going on without the files. An update, or another folder with `--data-dir`, waits for the disk as well. Connect it again, and run the setup line. If the disk is broken for good, the files are only in your [backup](#backups): take the server off with [uninstall.sh](#take-it-off), and set it up again with `--restore-from`.

To go back to a folder where the files were before, give that one to `--data-dir`. What is new since then is added to it. This also helps if an older version of the setup (up to 1.3.0) went on with an empty folder while the disk was missing: connect the disk, and give the old folder.

## Backups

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

To put it back, run the installer on the new machine with `--restore-from /mnt/backup/opsdesk`. It only fills an empty server and never overwrites one that is in use. Before it begins, it looks whether the disk has room for all of it. The settings for the server's email have to be typed in again on a new server.

Everybody then signs in again, and the apps say that the server went back in time: they have seen something newer. Nothing is synced, changed or backed up until you choose **Go on with the older copy**. After that, photo backup and the backup of PC folders send again what the restored server lacks. Files in the synced folder of a PC that are newer than the restored ones stay and go back to the server, and files that are kept on a phone stay as they are.

### Backups to a bucket

A second disk does not help when there is a fire, or when the provider loses the whole machine. A bucket in S3 storage at another provider does, or on a machine of your own, such as with Garage or RustFS. Make an empty bucket and a key that may list, read, write and delete in it, and run the installer once:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --backup-to s3://my-backup
```

It asks for the address and the key, and tries them before it changes anything. The first backup starts right away. Everything above holds for a bucket too: once a day, 30 days, `backup-check`, the warnings, and `--restore-from s3://my-backup` on a new machine. Each piece is only sent once, so after the first time a backup is quick.

- **What the provider sees** is encrypted, as on your server: how many files there are, how large, and account details such as usernames, but no names of files and no contents.
- **It has to be another bucket** than the one with the files, if those are in S3 storage. The server refuses the same one. Best is another provider.
- **Whoever breaks into the server** could delete the backups with its key. Many providers can keep deleted or replaced objects for some days (versioning, or a lock). Turn that on for the bucket of the backups.
- `backup-check` reads everything, which some providers charge for.
- There is one place for backups. Choosing another one leaves the old one as it is, and the new one starts with a full copy.

Without the installer, set `BACKUP_S3_ENDPOINT`, `BACKUP_S3_BUCKET`, `BACKUP_S3_REGION`, `BACKUP_S3_ACCESS_KEY` and `BACKUP_S3_SECRET_KEY` instead of `BACKUP_DIR`.

## What is deleted and when

Deleted items and replaced versions of files stay restorable for the time that each person chooses in the app: old versions 30, 90 or 365 days or always, the trash 30 or 90 days or always. They use disk space until then.

A clean-up runs every hour (`GC_INTERVAL_SECS`, `0` turns it off, and then nothing is ever deleted for good by itself). It drops what is older than that time, and then pieces of files that nothing refers to any more, once they are a week old (`GC_GRACE_SECS`, at least an hour). Keep that longer than your slowest upload takes, as the pieces of an unfinished upload count as unused too. If they were deleted, the upload is refused and sent again.

`database.txt` in the data folder notes which database the files belong to. If the server is started with another one, such as a new and empty one after the old one was lost, it cleans up nothing, so that a backup of the database can still be put back. If nobody needs the old files any more, delete `database.txt`.

## Files in S3 storage

The encrypted pieces of the files can be in S3 storage instead of a folder: bought, such as from Amazon, Cloudflare, Backblaze or Hetzner, or your own, such as RustFS, Garage, SeaweedFS or Ceph. This is an option. For a single server, a folder is simpler and quicker, and nothing changes unless you do all of this:

1. Make an empty bucket and a key that may read, write and delete in it. Leave versioning off, or what is deleted goes on taking up space.
2. Add these lines to `/opt/opsdesk-drive/.env`:

   ```text
   S3_ENDPOINT=https://s3.example.com
   S3_BUCKET=my-drive
   S3_REGION=us-east-1
   S3_ACCESS_KEY='...'
   S3_SECRET_KEY='...'
   ```

   With `S3_LIMIT_GB`, the server warns you before that much is stored. S3 itself does not say how much room is left.
3. Start the server again, which goes on using the folder, and move the files:

   ```bash
   cd /opt/opsdesk-drive && sudo docker compose up -d
   sudo docker compose exec drive-server drive-server move-to-s3
   ```

The server runs while the files are copied, and only takes no changes for the last few. Each piece is read back and compared. If the move breaks off, run it again: it goes on where it was. At the end the server starts itself again and uses S3. The folder stays as it was, so check first that everything opens, and then delete `blobs` and `people` in it yourself if you need the room.

**Keep a backup.** S3 storage without the database is of no use, and the names in the bucket say nothing. `--backup-to` works as before, and a backup can be put back into a folder or into S3, so that is also the way back.

Whatever the S3 storage gets is encrypted on the devices already. Whoever runs it sees how many pieces there are, how large each is, and when it is stored and read. What is deleted leaves the bucket after two more days.

## Without the installer

The server is published ready built, for amd64 and arm64: `ghcr.io/mrzta/opsdesk-drive-server:2` is always the newest version 2, and `:v2.0.0` is exactly that one. `:latest` is not renewed any more and stays at version 1.3.0, so write `:2` in a compose file of your own. `docker compose exec drive-server drive-server new-admin-login` makes an admin login.

`docker-compose.yml` in the root of this repository is for [development](development.md), and only answers on the same computer. `install.sh` moves the data to a newer PostgreSQL by itself. For the development setup, `scripts/upgrade-postgres.sh` does it once: it writes a dump to `backup/`, moves the data, compares the number of rows in every table, and keeps the old files.

## Take it off

It asks whether to keep the files, and also takes its lines out of a Caddy in a container. Everything else on the machine stays. The setup line then brings everything back, or starts from nothing. What is in [S3 storage](#files-in-s3-storage) or in a place for backups stays there, encrypted, until you delete it yourself.

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/uninstall.sh | sudo bash
```
