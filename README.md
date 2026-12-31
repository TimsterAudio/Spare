# Spare

Keeps a spare copy of one Windows computer's files on another: a laptop in a drawer that has everything on it, just in case. One program, `spare.exe`, runs on both. Once it's set up there's nothing to do: whenever the laptop is on and on the same network, the backup runs by itself.

![The main computer](docs/main.png)

The user manual is in [`docs/manual`](docs/manual/index.html).

## Setting it up (about five minutes, once)

You need both computers on, and on the same home network. Put `spare.exe` on each.

**On the laptop, first:**

1. Open `spare.exe` and choose **This is the backup laptop**.
2. Press **Allow**, then **Yes** when Windows asks. That lets the main computer reach it.
3. It shows a 6-digit code. Leave it on.

**On the main computer:**

1. Open `spare.exe` and choose **This is my main computer**.
2. It finds the laptop. Type the code.
3. Tick the folders to keep safe, and press **Start backing up**.

![Choosing folders](docs/folders.png)

The first backup can take hours if there are a lot of photos and films; small files go first. Set the laptop not to sleep while it's plugged in until that's done (Windows Settings → System → Power).

The first time, Windows may say it "protected your PC", because Spare isn't code-signed: choose **More info**, then **Run anyway**. Spare copies itself to a place of its own, so the downloaded file can be deleted afterwards.

## Every day

- **A green tick by the clock** means everything is backed up. Amber: worth a look. Red: needs someone. Click it to open Spare. Closing the window leaves Spare working.
- **It runs every 30 minutes** while the laptop is around, and as soon as it turns up.
- **If the laptop hasn't been seen for two weeks**, Spare opens its window and asks for it to be turned on.
- **If the main computer fails**, open the laptop: Documents are in Documents, Pictures in Pictures.

![The laptop](docs/laptop.png)

## Taking the laptop away

The laptop can be used while it's away. Before leaving, open Spare on it: it says whether it's **ready**, or whether to turn on the main computer first for a fresh copy.

Back home, turn the laptop on, sooner or later. The main computer then asks one question:

![Bringing work back](docs/bring-back.png)

- **Changed on the laptop only:** it replaces the one on the main computer, whose older version is kept for 60 days in `Spare kept files\Before bringing back`.
- **New on the laptop:** it goes in the same folder.
- **Changed on both:** you get both. The laptop's is named `Letter (from the laptop)`.
- **Deleted on the laptop:** nothing happens to the one on the main computer. A file that was renamed or moved comes back as a new one, beside the old.

Nothing depends on doing it promptly. This covers the folders being backed up; email and files saved elsewhere on the laptop don't come back.

## A USB drive as well

Plug one into the main computer, open **Settings**, choose **Use a USB drive** and click the drive. The same folders are then copied to it whenever it's plugged in, with or without the laptop: straight away, then every 30 minutes.

- Everything goes in a folder called `Spare backup`, as ordinary files that open on any computer. The rest of the drive isn't touched.
- Deleted and replaced files are kept for 60 days there too, and a sudden big change stops it in the same way.
- Only the drive that was chosen is written to. Spare knows it again even if its letter changes.
- Pulled out part way, it carries on next time. After two weeks without it, Spare asks for it.
- The files on it aren't encrypted, so keep it somewhere safe. A drive formatted as FAT32 can't take files over 4 GB; exFAT can.

## A new or repaired main computer

Open `spare.exe` on it and choose **This is my main computer**. On the laptop, choose **Settings**, then **Pair again**, and type the code. It then offers to put everything back in its usual place. Backups wait until that's finished. A USB drive has to be chosen again; what's on it stays.

## What it does with your files

- **One way, unless you say so.** Files go from the main computer to the laptop. Nothing on the main computer changes unless someone there chooses to bring files back.
- **Nothing is thrown away at once.** A file that's deleted or replaced on the main computer is kept on the laptop for 60 days, in `Spare kept files\Old versions`. A file saved many times a day is kept once for that day. If the laptop runs short of room, the oldest of these go first.
- **Work done on the laptop is safe.** A file changed there is left alone, and offered back. If the same file changes on the main computer too, the laptop's version goes to `Spare kept files\Changed on this laptop`, and is still offered.
- **A sudden big change stops it.** If a large share of the files are changed or deleted at once (ransomware, a failing disk, or just a big tidy-up), Spare pauses, leaves the laptop's copies as they are and asks. A folder that can't be found is never taken to mean "delete it all".
- **It's private.** The two computers talk directly, encrypted, and only to each other. Nothing goes to the internet.

## What it doesn't do

- **It copies files, not Windows.** Programs, their settings and Outlook's own set-up don't come across. Install the programs on the laptop once.
- **It can't wake the laptop.** The laptop has to be on and awake.
- **Files that are open and locked** (an Outlook data file, say) go the next time they're closed.
- **Files kept only in OneDrive's cloud** are left out, and Spare says how many.
- **Empty folders** aren't copied.

## If it can't find the laptop

- Check that both are on the same network. Guest Wi-Fi often keeps computers apart.
- Choose **It isn't finding the laptop** and type the address the laptop shows under its code.
- Another security program (Norton, McAfee and so on) may have a firewall of its own: let Spare through there, for TCP and UDP port 47625.

## Updating

Open the new `spare.exe` on each computer. It replaces the old one and keeps the settings. Both need the same version: if they differ, Spare says which one to update.

## Trying it out

`SPARE_HOME=/some/folder cargo run` uses make-believe Documents, Pictures and so on inside that folder, and installs nothing. Folders inside its `USB drives` folder stand for drives. Two of them with different folders (and `SPARE_NAME`s) will find each other on one computer.
