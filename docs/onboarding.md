# Onboarding

Everything from an empty server to a drive that your family or team uses every day. Find yourself here, and read only that part:

| You are | Read | It takes about |
|---|---|---|
| Setting up a drive of your own | [Part 1](#part-1-set-up-your-drive) to [Part 3](#part-3-make-it-safe) | An hour |
| Letting others in | [Part 4](#part-4-let-others-in) | 5 minutes for each person |
| Invited by somebody | [Part 5](#part-5-you-were-invited) | 10 minutes |
| Looking after the server | [Part 6](#part-6-look-after-it) | 5 minutes a month |
| Running Kubernetes | [Part 7](#part-7-on-kubernetes) | An afternoon |

Stuck? Go to [When something is wrong](#when-something-is-wrong).

## Know this first

**OpsDesk Drive is a private cloud for files and photos, on a server of your own.** Your devices encrypt everything before they send it. The server keeps it, but cannot open it.

Four words that come up again and again:

| Word | What it is |
|---|---|
| **Starting password** | What the server shows once, at the end of the setup. It only works for the first sign-in |
| **Your own password** | You choose it at the first sign-in. It opens your files, and never leaves your devices |
| **Recovery key** | The only way back in if you forget your password. It belongs on paper |
| **Admin** | The person whose server it is. They let people in and out, but cannot see anybody's files |

> **Nobody can reset a password.** Without both your password and your recovery key, your files are gone for good. No admin and no support can change that. This is the price of nobody else being able to read them.

---

## Part 1: Set up your drive

### What you need

- **A server** with Ubuntu or Debian that is always on. It can be rented (a "VPS"), or an old PC at home. Room on its disk for your photos matters most.
- **A name for it,** such as `drive.example.com`, if you want to reach it from everywhere. Buy a domain from any domain company and put a word in front. At home only, you need no name.
- **Ports 80 and 443 open,** if you use a name. Many providers have a page called "Firewall" for this.

Docker, the database, the web server and the certificate are **not** on this list. The setup gets them.

### Point the name to the server

Sign in at your domain company, open the DNS settings and add a record:

| Type | Name | Value |
|---|---|---|
| A | `drive` | The number of your server, such as `203.0.113.7` |

With Cloudflare, click the orange cloud next to it, so that it turns grey. It can take some minutes until the name works, and the setup tells you when it does.

### Run one line

Connect to the server. On Windows, open **Terminal** and type this with the number of your server:

```
ssh root@203.0.113.7
```

Now choose one of two ways. Both do the same, and you can change between them later.

**In the browser.** You click instead of typing:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- --browser
```

1. If Docker is missing, it asks whether you accept Docker's terms. Type `y`.
2. It shows an address, a fingerprint and a password. Leave this window open.
3. Open the address on your PC. The browser warns you, because the page made its own certificate just now. Look at the certificate in the warning, and go on if it has the same fingerprint as in the terminal.
4. Type the password, and answer four questions: where you want to use the drive, where the files go, whether there is a second copy, and whether all is right.

If the page does not open, your provider's firewall probably blocks port 8443. Open it for now, or use the other way.

**In the terminal.** It asks the same questions there:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash
```

### The questions

| It asks | A good answer |
|---|---|
| Where you will use it, or its name | Your name from above. In the browser, choose **Only in my own network** if it stays at home |
| Whether to share with your web server | Only if one runs there already. Say yes, and both work side by side |
| Where your files are kept | What it suggests, unless you added a large disk |
| A second copy | Yes, if another disk is connected. You can add it later |

### Write down the login

At the end you see **your admin login**: the server's address, a username and a starting password. Write all three down. It is shown only once and works for 7 days. If you lose it before you used it, run the line again.

**Done when:** you have those three things on paper.

---

## Part 2: Get the apps

### Your computer first

| For | Get it |
|---|---|
| Windows 10 and 11 | [Microsoft Store](https://apps.microsoft.com/detail/9NJK8L97RDM1) |
| Ubuntu 24.04 and newer | **OpsDesk Drive** in App Center, or `sudo snap install opsdesk-drive` |

1. Open the app. On Windows, click **Server** and type the address.
2. Type the username and the starting password, and sign in.
3. At home without a name, the app shows a fingerprint once. Say yes only if the setup showed the same one.
4. Choose **your own password**. Four or five random words are good. Use it nowhere else.
5. The app shows your **recovery key**. Write it on paper now, and keep it where you keep your passport.

On Windows, there is now a folder **OpsDesk Drive** in File Explorer. Whatever you put there is on all your devices. On Ubuntu, you can turn such a folder on under **Preferences**, **Folder**.

### Then your phone

1. On an Android phone, [download the app](https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-android.apk). Android asks whether your browser may install apps. Allow it.
2. On the PC, open **Devices** and choose **Add a device**.
3. On the phone, open the app and choose **Scan a code instead**. Hold it up to the PC.
4. Both show six digits. If they are the same, type your password on the PC and choose **Yes, let it in**.
5. The phone asks **Is this your account?** Check the name, and choose **Yes, sign in**.

Then turn on what makes a phone worth it. All of it is under **Account**:

| Turn on | And then |
|---|---|
| **Photo backup** | New photos and videos go to your drive by themselves |
| **App lock** | The app opens with your fingerprint or face |
| **Find photos by what they show** | You can search for "dog on a beach". Your phone does this by itself, and nobody sees what you look for |

There is no app for iPhone and Mac yet.

**Done when:** you put a file into the folder on the PC, and see it on the phone.

---

## Part 3: Make it safe

Do this today, before you move your photos in.

- [ ] **The recovery key is on paper,** and not only on the PC. To make a new one, open **Settings** on Windows and choose **New recovery key**.
- [ ] **There is a second copy.** Encryption does not help when a disk breaks. See below.
- [ ] **The second copy works.** Check it once, and then now and again.
- [ ] **App lock is on** on the phone.
- [ ] **Port 8443 is closed again,** if you opened it for the setup page.

### The second copy

It goes to another disk, or to a bucket in S3 storage at another provider. The bucket is better, as it also helps when the whole server is lost. Once a day, the server copies everything there, encrypted, and keeps 30 days.

- **In the browser:** open the setup page again with the same line. Next to **Second copy**, choose **Add one**. Then **Check it** reads all of it and compares.
- **In the terminal:**

  ```bash
  curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- drive.example.com --backup-to /mnt/backup/opsdesk
  sudo docker exec opsdesk-drive-drive-server-1 drive-server backup-check
  ```

  For a bucket, write `--backup-to s3://my-backup` instead. It asks for the address and the key. [More about buckets](server.md#backups-to-a-bucket)

### Move your files in

Copy them into the **OpsDesk Drive** folder on the PC. Or open **Settings** in the Windows app and choose **Import** next to **Import from another drive**. It copies a folder, such as your Google Drive or OneDrive folder on this PC. Keep the old copy until you have looked through the new one.

**Done when:** every box above has a tick.

---

## Part 4: Let others in

Everybody gets a drive of their own, which nobody else can open, you included. There is no public sign-up. Only an invitation from you lets somebody in.

1. In the Windows app, open **People and server** and choose **Invite someone**. On Android it is under **Account**, **People on this server**.
   Limits, email and removing somebody are not in the Android app.
2. Type their name, so that you know later who is who.
3. Give them the link, or let them scan the code with their phone's camera. **Send it privately: whoever opens it first gets in.** It works once, for 7 days.
4. Send them [Part 5](#part-5-you-were-invited), and remind them of the recovery key. You cannot help them without it.

| You want to | Do this |
|---|---|
| Limit how much somebody stores | Set a limit in GB for them, under **People and server** |
| Let the server send the invitations | Set up **Email** under **People and server**, with the details of your email provider |
| Keep somebody out for a while | **Pause**. Their files stay |
| Remove somebody for good | Remove them there. It deletes all their files and asks for your password |

### Folders that you use together

1. Open **Shared folders** and choose **New shared folder**. Or open the menu of a folder that you have, and choose **Share with people**.
2. Choose what the other person may do: **Can add and change files**, or **Can look and download**.
3. Send the link. It works once, for somebody who is on the server already.

If you take somebody out later, the folder gets a new key by itself. They cannot open anything that is added from then on. What they downloaded before stays with them. [All about shared folders](several-people.md)

**Done when:** each person has signed in and says that their recovery key is on paper.

---

## Part 5: You were invited

Somebody gives you a place on their server. Your files are still only yours: **the person who runs the server cannot open them.** They see how much you store and when you were last active.

1. **Get the app** for [Windows](https://apps.microsoft.com/detail/9NJK8L97RDM1), [Android](https://github.com/mrzta/opsdesk-drive/releases/latest/download/OpsDeskDrive-android.apk), or Ubuntu (App Center).
2. **Open the link** that you got, or scan its code with your phone's camera. The app opens with everything filled in. If not, choose **I have an invitation** in the app and paste the link.
3. **Choose your own password.** Four or five random words that you use nowhere else.
4. **Write your recovery key on paper.** If you lose it and your password, nobody can bring your files back, not even the person who invited you.
5. **On your phone,** turn on **Photo backup** and **App lock** under **Account**.

For another device of yours, use **Devices**, **Add a device**. Only ever say yes to a device that is in front of you, as it sees all of your files.

### Your first day

| To | On the PC | On the phone |
|---|---|---|
| Add a file | Put it in the **OpsDesk Drive** folder | **+**, then **Upload files** |
| See your photos | **Photos** | **Photos** |
| Send somebody a file | Right-click it, **Copy share link** | The dots next to it |
| Use a folder with others | **Shared folders** | **Shared folders**, at the top of **Files** |
| Get back what you deleted | **Trash** | **Trash** |
| Get back an older version | Right-click it, **Version history** | The dots, **Earlier versions** |

More is in the [simple guide](simple-guide.md#everyday-use).

---

## Part 6: Look after it

The server updates itself at night, and Caddy and PostgreSQL with it. If a new version does not work, it goes back to the one before and tells you. So there is not much to do:

| When | What |
|---|---|
| The app shows a line about the server | Read it. It tells you about failed backups, full disks and failed updates |
| Once a month | Open **People and server**. Look at the disk and at when the last backup was made |
| Twice a year | Check the second copy in full |
| Somebody loses a device | They use **I lost a device** on the phone, or **Lost a device?** in the Windows settings. Then they make a new recovery key |
| Somebody gives a device away | They **sign out** first. It removes everything of the drive from it |

**The setup page** is not running all the time, for your safety. To turn the drive off and on, update it now, back it up or make a new admin login, start it again:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash -s -- --browser
```

### If the whole server is lost

1. Get a new server, and point the name to it.
2. Run the same line. At **A second copy**, choose where the copy is, and tick **Put a backup back from there**. In the terminal, add `--restore-from` and the place.
3. Everybody signs in again with their own password. The apps say that the server went back in time. That is right after a restore, so choose **Go on with the older copy**.

If the backup does not come back, the drive stays off and the page asks what to do. Try again, or choose another place for the backup. Do not begin with an empty drive if you still need your files.

Files that are newer on your computers go back to the server by themselves.

### If you want to stop

This asks whether to keep the files, and leaves everything else on the server alone:

```bash
curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/uninstall.sh | sudo bash
```

---

## Part 7: On Kubernetes

| | One server | Kubernetes |
|---|---|---|
| For | Families, small teams, nearly everybody | Who has a cluster, and somebody who knows it |
| When the machine breaks | The drive is off until you put the backup on another one | The drive goes on |
| Needs | One machine | Three machines and S3 storage |
| Set up with | The line in Part 1 | A Helm chart |
| Updates | By itself, at night | Only when you choose a version |

**Do not run the line from Part 1 on a machine of a cluster.** It would set up a second drive beside the cluster that the chart knows nothing about. If Docker is missing there, the line refuses, as installing it could break the cluster.

1. Check [what the cluster needs](kubernetes.md#what-the-cluster-needs).
2. Follow the five steps of [the install](kubernetes.md#install). The last one gives you the admin login.
3. Go on here with [Part 2](#part-2-get-the-apps). The apps are the same, and so is everything for the people who use them.
4. Give it a [second copy](kubernetes.md#backups) in another place. Three copies of the server are no backup.

You can start with one server and [move to a cluster later](kubernetes.md#backups), by way of a backup.

---

## When something is wrong

| What you see | What to do |
|---|---|
| The setup says the name does not point here | Compare the record at your domain company with the number that it shows. Wait some minutes and check again |
| The setup page does not open | Port 8443 is blocked. Open it in your provider's firewall, or use the line without `--browser` |
| The setup page does not take the password | Each one works once. Use the newest one in the terminal |
| No certificate | Ports 80 and 443 have to be open from outside. Then run the line again |
| You lost the starting password | Not used yet: run the line again. Used: you chose your own password then, and that one counts |
| You forgot your own password | **Forgot password?** on the sign-in page, and your recovery key |
| An invitation does not work | It was used, or is older than 7 days. Ask for a new one |
| The app does not reach the server | Check your internet, then whether the server is on. Files that are on the PC still open |
| The app says that the server went back in time | Right after a restore, go on. Otherwise stop, and find out what happened to the server |
| The disk is nearly full | Empty the trash, keep old versions for a shorter time, or [move the files to a larger disk](server.md#where-the-files-are) |

**Nothing helps?** [Open an issue](https://github.com/mrzta/opsdesk-drive/issues). Leave out passwords, recovery keys, links and your server's name.

## On one page

Print this, and tick it off:

- [ ] The server is set up, and its address is written down
- [ ] I chose my own password
- [ ] My recovery key is on paper
- [ ] The PC and the phone are signed in
- [ ] Photo backup and app lock are on
- [ ] There is a second copy in another place, and I checked it
- [ ] Everybody I invited has their own recovery key on paper

---

*More: [simple guide](simple-guide.md), [the server](server.md), [several people](several-people.md), [Kubernetes](kubernetes.md), [how it works](how-it-works.md).*
