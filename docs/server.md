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

## Options

They go after the name:

| Option | Use |
|---|---|
| `--port 9443` | Another port than 443. Port 80 is still needed for an automatic certificate. |
| `--self-signed` | For a server the internet cannot reach. An address such as `192.168.1.20` will do as the name. The apps show the certificate's fingerprint once, to compare with the one the installer prints, and accept only that certificate from then on. |
| `--cert FILE --key FILE` | Your own certificate, from an authority that phones and PCs trust. |
| `--behind-proxy ADDRESS` | Behind nginx, Traefik or another proxy that has the public certificate. `ADDRESS` is where the proxy connects from, `127.0.0.1` on the same machine. The connection from the proxy is HTTPS too, on port 9443. The installer prints what the proxy needs. |
| `--behind-proxy docker:NAME` | The same for a proxy in a Docker container on this machine, with the name that `docker ps` shows. No port is opened to the outside, and the installer offers to add the lines that a Caddy needs. It also notices such a proxy by itself. |
| `--data-dir FOLDER` | Keeps the encrypted files in this folder, such as `/mnt/data/opsdesk-drive`. See [Where the files are](#where-the-files-are). |
| `--backup-to FOLDER` | Copies everything to another disk once a day. See [Backups](#backups). |
| `--restore-from FOLDER` | Fills a new, empty server from such a backup. |
| `--no-auto-update` | Does not [update by itself](#updates). `--auto-update` turns it on again. |
| `--no-photo-search` | Leaves out the 390 MB with which the apps find photos by what they show. `--photo-search` gets them later. |
| `--accept-docker-terms` | Installs Docker without asking, if it is missing. |
| `--private-dns` | Encrypts the DNS lookups of the whole machine (DNS over TLS, to Quad9 and Cloudflare), so that the provider does not see them. Needs outgoing TCP port 853. |

`install.sh --help` lists the rest.

## Updates

Every night between three and five, by the clock of the machine, the server asks GitHub for the newest version and installs it. The apps follow a day later at the earliest, as the server goes first. A server from before version 1.1.5 needs the setup line once more for this.

An update first downloads everything, then turns the drive off for a moment, saves a copy of the database, and starts the new version. **If that does not start or cannot be reached, everything goes back to how it was:** version, settings, certificates and database. That version is not tried again, only the next one. The apps of whoever manages the server then say that it could not update itself, and so does the server's email. The same holds when you run the setup line yourself.

```bash
sudo bash /opt/opsdesk-drive/update.sh                  # look for a new version now
systemctl list-timers opsdesk-drive-update.timer        # when it looks next
sudo journalctl -u opsdesk-drive-update.service         # what happened at night
```

To decide yourself, run the setup line once with the name and `--no-auto-update`. Then the first screen of the Android app tells you about new versions, and the setup line installs them.

An update also brings the current Caddy and PostgreSQL. The newest five copies of the database stay in `/opt/opsdesk-drive/backup`. They are no backup, as they are on the same disk and without the files. New versions come from the [releases](https://github.com/mrzta/opsdesk-drive/releases) of this project, over HTTPS, as with the setup line. They cannot read your files either way: those are encrypted on your devices.

## Where the files are

Without options, the installer asks for a folder and suggests the largest disk. Pressing Enter without a larger disk keeps them in Docker's own folder. It says at the end where they are. To move them later, run the line again with the name and `--data-dir FOLDER`: the drive is off while they are copied, and the old copy stays until you delete it. The folder needs a Linux disk format, such as ext4, and must be a folder on the disk instead of the whole disk. If the disk is missing, the server does not start, instead of going on without the files. The database with the encrypted names stays in Docker's folder.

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

To put it back, run the installer on the new machine with `--restore-from /mnt/backup/opsdesk`. It only fills an empty server and never overwrites one that is in use.

Everybody then signs in again, and the apps say that the server went back in time: they have seen something newer. Nothing is synced, changed or backed up until you choose **Go on with the older copy**. After that, photo backup and the backup of PC folders send again what the restored server lacks. Files in the synced folder of a PC that are newer than the restored ones stay and go back to the server, and files that are kept on a phone stay as they are.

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

## Several machines

With Kubernetes, the drive goes on when a machine breaks. There is a Helm chart, and [a guide](kubernetes.md).

## Without the installer

The server is published ready built, for amd64 and arm64: `ghcr.io/mrzta/opsdesk-drive-server:latest`, or with a version, such as `:v1.1.2`. `docker compose exec drive-server drive-server new-admin-login` makes an admin login.

`docker-compose.yml` in the root of this repository is for [development](development.md), and only answers on the same computer. `install.sh` moves the data to a newer PostgreSQL by itself. For the development setup, `scripts/upgrade-postgres.sh` does it once: it writes a dump to `backup/`, moves the data, compares the number of rows in every table, and keeps the old files.

## Take it off

It asks whether to keep the files, and also takes its lines out of a Caddy in a container. Everything else on the machine stays. The setup line then brings everything back, or starts from nothing.

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/uninstall.sh | sudo bash
```
