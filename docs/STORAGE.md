# Persistent disks, snapshots and clones

A machine definition costs only its inventory entry. A **live ISO** starts a disposable guest without a writable disk. A **disk guest** can install an operating system and keep its changes between boots. Linux x86-64 uses a sparse QCOW2 image per machine. Apple silicon uses a QCOW2 image where QEMU is installed, and otherwise or [by choice](HOSTS.md#choosing-the-engine-of-a-new-disk-on-a-mac) a private sparse raw image with its EFI variables kept separately. Windows uses one dynamically expanding VHDX per machine with Hyper-V.

On Linux, install QEMU with KVM support and `qemu-img`. UEFI guests also need a firmware code file and its variables template, which BoxCraft [finds or you name yourself](HOSTS.md#uefi-firmware). See [host setup](HOSTS.md) and [console controls](CONSOLE.md). Use a private local library on a filesystem with enough room for the eventual disk contents and snapshots.

## Install on Apple silicon

In **New machine**, select an Arm64 UEFI installer ISO, set the disk size, then choose **Create and Install…**. Choose NAT in the machine's Network settings when the installer needs internet access. The installer opens in the embedded console and can write to the virtual disk. After it shuts down, choose **Start from disk** or clear the ISO and choose **Start VM**.

**Live preview** is separate and does not attach a writable disk or network. Guided setup, snapshots, cloning and host port forwarding are not available for these Apple raw disks. [Shared folders](#share-a-host-folder-with-a-linux-guest) are. [Port forwarding](#reach-a-guest-service-over-nat) works for a [QEMU disk on a Mac](HOSTS.md#qemu-disk-machines-on-a-mac). `boxcraft-cli forward --rule` refuses to save a rule for a machine whose disk Apple's framework or Hyper-V runs, and on any host other than Linux x86-64 and Apple silicon, and on Windows `share --folder` refuses a folder, because nothing would apply them. Showing and `--clear` still work, and entries saved on Linux are kept.

## Install on Windows

Hyper-V must be on and usable by your account, as for live media. In **New machine**, select an x86 installer ISO, set the disk size, then choose **Create and Install…**. BoxCraft asks Hyper-V to create `disk.vhdx` in a new folder under the library's `.machines` directory and records the machine, disk identity, firmware, architecture and capacity beside it in `hyperv-disk.json`. An existing folder is never reused or replaced. The installer runs in BoxCraft's own console with the disk attached. Shut the guest down, then choose **Start VM** to boot from the disk alone.

```powershell
boxcraft-cli create "Alpine lab" --firmware uefi --disk-gib 8
boxcraft-cli disk MACHINE_ID
boxcraft-cli start MACHINE_ID --installer C:\path\to\installer.iso
boxcraft-cli start MACHINE_ID
```

The CLI shows the guest in VMConnect and `start` waits until that window closes or the guest powers off. `disk --recover` reattaches a complete folder left by an interrupted allocation after checking its identity.

Each boot uses a temporary Hyper-V VM that attaches the disk and is removed afterwards. The disk stays. This has consequences:

- **The guest runs only while its console is open.** Closing the console, the desktop or VMConnect cuts power, so shut the guest down first. There is no background running or reconnect.
- **UEFI boot entries are not kept between boots.** The firmware starts the disk through its fallback loader, `\EFI\BOOT\BOOTX64.EFI`. Windows, Ubuntu, Fedora and Alpine install that file. Debian 13.8 does too: its installer wrote `\EFI\BOOT` on this host and the installed system started from the disk. A guest that only registers its own firmware entry, as a plain `grub-install` does, has its loader under `\EFI\<name>` alone. Before a start from disk without an installer ISO, BoxCraft attaches such a disk to Windows for a moment, without a drive letter, and copies that folder's `shimx64.efi`, `grubx64.efi` or `systemd-bootx64.efi` and the files beside it to `\EFI\BOOT`. It does this only when the fallback loader is missing and exactly one folder holds a loader, and it changes nothing else on the disk. A disk with two such folders is left alone and will not start until one loader is installed to the removable media path. This was checked with an Alpine install rearranged to that layout. BIOS guests are not affected.
- **Secure Boot is off and there is no TPM**, so Windows 11 Setup is not supported.
- **NAT uses Hyper-V's Default Switch.** Set the machine's network to NAT, in **Settings → Network** or with `boxcraft-cli edit MACHINE_ID --network nat`, to give the next disk boot one adapter there, also while an installer ISO is attached. Disconnected, the default, gives the guest no adapter. BoxCraft changes nothing in the host's network and refuses to start if the switch is missing. See the [Windows host notes](HOSTS.md#windows-handoff-test) for the cable command and guest drivers.
- **There is no port forwarding.** Saved rules are kept but not applied. Programs on this computer can connect to the guest's own address instead.
- A second start is refused while the disk is in use, by BoxCraft's lock on `hyperv-disk.json` and again by Hyper-V before the VM is created. Before each boot Hyper-V must report a dynamic VHDX of the recorded capacity with no parent disk.
- The machine folders inherit the permissions of the library's folder. Keep the library in a folder only you can use, on a local drive.

For a Hyper-V disk, import, export, guided setup, port forwarding and device passthrough are not available on Windows. Removing a machine keeps its folder, or [deletes it](#remove-a-machine) when you choose to delete its files. The CLI's [QEMU disks on Windows](#which-engine-a-disk-belongs-to) have import and export.

### Snapshots and clones on Windows

The `snapshot` and `clone` commands and the desktop's **Snapshots** and **Clone…** actions work on a powered-off Hyper-V disk, with BIOS or UEFI. Hyper-V checkpoints belong to a registered VM, and BoxCraft uses a temporary VM for each boot, so it does not use them.

- **A snapshot is a full copy of `disk.vhdx`**, saved beside it as `snapshot-NAME.vhdx`. Each snapshot takes as much host space as the disk file has at that moment, and creating or restoring one takes as long as copying and then rereading that file. On the test machine's SSD a 228 MiB disk file took about one second, so expect minutes for tens of gigabytes. BoxCraft does not check free space first. A full drive fails the copy and leaves the disk as it was.
- Create, restore and clone copy to `staging.tmp` in the machine folder, flush it, compare it byte for byte with its source and only then rename it into place. An interrupted operation leaves the current disk and the saved snapshots unchanged. The next snapshot edit removes a leftover `staging.tmp`.
- **Restoring discards every disk change made since the snapshot.** Deleting removes that one file. Renaming renames it. Two names may not differ only by letter case.
- The snapshots are shown as [a tree](#the-snapshot-tree) from the same `snapshots.json` record as on the other hosts, written around the rename or removal that publishes each change. The record's logic is covered by tests that run on every host. The Windows file operations were type-checked for this change and not run, and a snapshot made before the record existed shows no time.
- Every operation holds the lock on `hyperv-disk.json` and rechecks the library first. While the guest runs, all of them are refused with "This disk is already in use", including `list`. There are no snapshots with memory.
- **A clone is an independent copy** in a new machine folder with a new machine ID and disk ID, no snapshots, no forwarding rules and no shared folders. It is built in a folder beginning with `allocating-`, compared with the source, and published only if the library has not changed meanwhile. If registration fails, BoxCraft removes the copy. A power cut at that moment can leave a machine folder that is not in the library; delete it and clone again, because `disk --recover` does not register clones on Windows. The copy is byte-identical, so it keeps the identifier Hyper-V stores inside the VHDX and the guest's partition signature, accounts and keys. The original and the clone ran at the same time in a test.
- Deleting `disk.vhdx` by hand does not delete its snapshots, and removing a machine keeps them in its folder.

## Install manually and boot from disk

Build the CLI with `cargo build --locked -p boxcraft-cli`. These examples use the default inventory. Use the same `--library PATH` in both the desktop and CLI if you choose another location.

```sh
cli=target/debug/boxcraft-cli
"$cli" create "Debian lab" --iso /path/to/debian.iso --disk-gib 30 --firmware bios
```

Set `id` to the machine ID returned by create. The disk command returns a separate disk ID and the storage directory. Keep using the **machine ID** for subsequent commands.

```sh
id=REPLACE_WITH_MACHINE_UUID
"$cli" disk "$id"
"$cli" start "$id" --installer /path/to/debian.iso
"$cli" status "$id"
```

Open the running machine in the desktop and follow the installer. The ISO is read-only and gets first boot priority once. The installer can overwrite the writable virtual disk. Only supply installer media again when you intend to boot from it. After the guest shuts down, start the installed system with `"$cli" start "$id"`.

A whole session on Linux, from a new machine to a first snapshot, with the commands that report on it along the way:

```sh
"$cli" disk UUID
"$cli" start UUID --installer /path/to/installer.iso
"$cli" status UUID
"$cli" activity UUID
"$cli" log UUID
# Preview a redacted support bundle, then write it. Nothing is sent anywhere.
"$cli" support-bundle --machine UUID --dry-run
"$cli" support-bundle --machine UUID bundle.zip
"$cli" capture UUID installer.png
# Once installation has finished and the guest has powered off
"$cli" snapshot UUID create Clean
"$cli" start UUID
```

[Guided installation](GUIDED-SETUP.md) allocates its own new disk. Leave the definition diskless for that workflow. BoxCraft refuses to run the unattended installer against an existing disk.

## Take and restore a snapshot

With a guest powered off, a snapshot records the system disk's contents and, for a UEFI disk, its UEFI variables. A machine with [data disks](#add-data-disks) cannot create or restore one, and neither can one with a TPM, whose state stays outside. Memory, guest devices, host settings and network preferences stay outside it. A running BIOS guest on Linux x86-64 can be snapshotted with its memory, as described below.

A UEFI disk keeps its boot entries, Secure Boot keys and other firmware settings in `vars.fd`, beside the image. Each snapshot of such a disk saves a copy of that file in the machine's `snapshot-vars` folder, named by the snapshot, and a restore puts the disk and that copy back together, so a restored disk never boots with variables from another moment. The copy keeps the file's empty ranges, so it takes little space: about 1 MiB for an Arm64 guest whose file is 64 MiB. A rename moves the copy and a delete removes it. A snapshot made with `qemu-img` by hand has no copy, so restoring it is refused and nothing changes. A restore replaces the image first and then `vars.fd`. If BoxCraft is stopped in between, the next use of the disk finishes the restore, or undoes it when the image was not replaced yet, before anything else reads either file. A [Secure Boot change](HOSTS.md#secure-boot) replaces the variables file with one for another firmware build, so it is refused while the disk has snapshots.

![The Snapshots page on Linux with a name field, the automatic snapshot choices and one disk snapshot offering Restore, Rename and Delete](snapshots.png)

```sh
"$cli" snapshot "$id" create "Before upgrade"
"$cli" snapshot "$id" list
```

Start the guest, make a change, then shut it down. **Restoring discards every disk change made since the chosen snapshot, including saved files.** Take a second snapshot before restoring if you want to keep the current disk state.

```sh
"$cli" snapshot "$id" restore "Before upgrade" --confirm
```

To discard a saved point, use `"$cli" snapshot "$id" delete "Before upgrade" --confirm`. Deleting it leaves the active disk contents in place.

To rename a saved point, use `"$cli" snapshot "$id" rename "Before upgrade" --to "Clean install"`, or select it on the desktop Snapshots page and choose **Rename**. QEMU has no rename for an internal snapshot, so BoxCraft saves the same disk contents again under the new name and removes the old entry. The saved contents and the current disk stay the same. The snapshot keeps its place in the tree and the time it was taken, or takes the time of the rename if it had no record. Inside the image it moves to the end of the list and carries the time of the rename, which is what `qemu-img snapshot -l` shows.

Each image supports up to 128 named snapshots. Names start with an ASCII letter, may contain ASCII letters, digits, spaces, dots, underscores and dashes, and must fit within 64 characters with no trailing space. Snapshots share the original disk file. Losing that file loses the snapshots too.

Every offline create, restore, delete and rename runs against a temporary copy in the same private directory. BoxCraft checks the resulting snapshot list, runs a read-only `qemu-img check` and verifies that the original disk and metadata lease still match. Only then does it replace the image atomically. The machine and disk IDs stay the same across that replacement. Keep external disk tools closed while BoxCraft is working.

### The snapshot tree

Snapshots are listed as a tree. Each one sits below the snapshot it was taken from, and **Current state** sits below the snapshot the disk's present contents are based on. That is the snapshot taken or restored last, so it shows what a restore would leave behind and where a new snapshot will go.

![The Snapshots page on a Mac with a tree of four snapshots, one of them selected, and Current state below the snapshot it is based on](snapshot-tree.png)

- **Taking a snapshot** records the current state. The new snapshot becomes a child of the one the current state was based on, and the current state moves below the new one.
- **Restoring** moves the current state below the restored snapshot. **The current state is discarded unless you snapshot it first.** A snapshot taken after a restore becomes a sibling of the ones taken there earlier, which is how the tree branches.
- **Deleting** a snapshot moves its children, and the current state if it was based on it, up to its parent. Nothing else is lost: every snapshot holds its whole disk state.
- **Renaming** keeps the snapshot's place, children and time. An **automatic** snapshot takes part like any other and is marked as automatic. One that holds a running guest's memory is marked as including memory.

On the desktop, select a row with the pointer or the arrow keys, then choose **Restore**, **Rename** or **Delete**. The CLI and the MCP `list_snapshots` tool print the same tree:

```sh
"$cli" snapshot "$id" list
# {"snapshots":["Clean","Later"],"automatic":[],
#  "tree":[{"name":"Clean","parent":null,"parent_known":true,"taken":1797907578,"memory":false,"automatic":false,"depth":0},
#          {"name":"Later","parent":"Clean","parent_known":true,"taken":1797907580,"memory":false,"automatic":false,"depth":1}],
#  "current":{"parent":"Later","parent_known":true}}
```

`snapshots` and `automatic` hold the names as before. They and `tree` are in display order: a parent, then its children from the oldest. `taken` is in seconds since 1970 UTC. `parent` is `null` with `parent_known` true for a snapshot taken from a disk state that no remaining snapshot holds.

A QCOW2 image and a folder of VHDX copies only hold a flat list, so BoxCraft keeps the relations in `snapshots.json` in the machine folder. The disk remains the only authority on which snapshots exist, and the record only adds to it:

- A snapshot without a record, made by an older BoxCraft or with `qemu-img` by hand, is listed at the top level as **Parent unknown**, with the time the image gives. On a machine that had snapshots before this record existed, the current state is **Parent unknown** too until the next snapshot or restore.
- A record without a snapshot is ignored and removed by the next snapshot edit. What was taken from it counts as taken from its parent.
- The record is written before a new snapshot or a rename reaches the disk, and after a delete. An edit interrupted in between leaves a record the two rules above correct, so no snapshot is lost and none appears that the disk does not have. A rename that never reached the disk goes back to the old name.
- A restore cannot be told from the names. It is marked in the record before the disk changes and cleared after. If BoxCraft is stopped in between, the list says that it is unknown which snapshot the current state comes from until you restore again or take a new snapshot.
- A `snapshots.json` that cannot be read is treated as absent: every snapshot is listed with an unknown parent and a note, and the next snapshot edit writes a new record. Listing never writes the file.
- Memory and automatic are read from the image and the name, not from the record. The time comes from the record, or from the image for a snapshot without one. On a running guest such a snapshot shows no time.
- A clone starts without snapshots and without a record. Removing a machine with its files deletes the record with them.

### Snapshot a running guest

On Linux x86-64, the same commands work while a BIOS disk guest is running or paused, from the CLI, the MCP `snapshot` tool or **Machine → Snapshots…** for a guest running in the background. QEMU pauses the guest briefly and saves the disk state together with memory and device state inside `disk.qcow2`. The saved memory adds roughly the guest's used RAM to the file. BoxCraft does not check free space first. A full filesystem makes the save fail and leaves the guest running.

Restoring such a snapshot into the running guest replaces its disk, memory and devices, so the guest continues from the saved moment. It keeps running, or stays paused, as it was before the restore. **Everything since the snapshot is lost, including unsaved work in memory.** Status and activity requests can fail for the moment a save or load takes.

- Taking, restoring and deleting a snapshot of a running UEFI guest is refused, because QEMU saves the disk with memory but not the variables file an offline snapshot keeps. Power it off first. Listing works. Guided setup sessions are refused, because the installer's boot files are outside the snapshot.
- A snapshot taken while powered off holds no memory. A running guest refuses to restore it. Power off first.
- Restoring a memory snapshot while the guest is off restores only its disk, as if power had been cut at that moment. The guest then boots normally and may run a filesystem check.
- Memory only loads into the same virtual hardware. If memory size, CPU count, network mode or attached media differ from when the snapshot was taken, the load fails. BoxCraft then powers the guest off so stale memory cannot write to the disk. Restore the snapshot again while off to get its disk contents.
- Renaming needs a powered-off guest and refuses a snapshot that holds memory, because saving it again would discard that memory.
- QEMU refuses to save a guest with host USB or display devices assigned, or while the guest has a shared folder mounted. The guest keeps running.

### Automatic snapshots

On Linux x86-64, and on an Apple silicon Mac for a disk QEMU runs, a BIOS or UEFI disk guest can take a snapshot by itself before each start from disk. It is off by default. Turn it on per machine with the number of automatic snapshots to keep, from 1 to 32, on the desktop Snapshots page or from the CLI:

```sh
"$cli" auto-snapshot "$id" --keep 3
"$cli" auto-snapshot "$id"            # show the setting
"$cli" auto-snapshot "$id" --keep 0   # off, existing snapshots stay
```

- **When.** Each start from disk first saves the powered-off disk, then boots. The snapshot is named `Auto` with the UTC date and time, for example `Auto 2026-12-20 08.31.55`. The name stays in UTC while the desktop shows the snapshot's time in the computer's time zone, so a name never changes with the zone it is read in and never repeats when clocks go back. It holds the disk as the last session left it and no memory. Guided setup and disposable ISO sessions take none.
- **Retention.** The same edit deletes the oldest automatic snapshots beyond the number kept. Only names of exactly that form are deleted. A snapshot you created is never deleted, and renaming an automatic one keeps it for good. You cannot give a snapshot a name of that form yourself.
- **Failure never blocks the start.** With less than 1 GiB free, or less than the disk file's size plus 1 GiB on a filesystem without reflinks, the snapshot is skipped. So is one that fails for any other reason, such as the 128-snapshot limit. The guest starts anyway and the troubleshooting log (`"$cli" log "$id"`) records `Automatic snapshot skipped` with the reason, or the name taken and the names pruned. There is no option to stop the start instead.
- **Cost.** Like every offline snapshot edit, it works on a private copy of the disk file. On a filesystem without reflinks each start therefore copies the whole disk file first, which can take minutes for a large disk.
- **No timed snapshots.** Nothing is saved while the guest runs. That needs a supervisor that outlives the app and the CLI, and BoxCraft has none. A guest left running for days gets no automatic snapshot until its next start.
- A clone copies the setting with the other machine settings and starts with no snapshots. The setting is unavailable on Windows, where each snapshot is a full copy of the disk, and for a disk of Apple's framework. A UEFI disk's automatic snapshots save its variables too, like any other.

## Suspend a guest to disk

Suspending saves a running QEMU disk guest's memory and device state to its machine folder and stops QEMU. The next start resumes the guest where it was, with its programs still open. Nothing runs and no memory is used in between, and the saved state survives a restart of the host.

```sh
"$cli" suspend "$id"            # status reports suspended
"$cli" start "$id"              # resumes; "boot" reads "saved state"
"$cli" suspend "$id" --discard  # or: power "$id" off --confirm
```

In the desktop choose **Console → Suspend** while the guest is shown, or **Machine → Suspend**. The machine then reads **Suspended** and its start button reads **Resume**. **Discard saved state…** deletes the saved memory after a question: the guest then starts from its disk as after a power cut and loses unsaved work. The MCP and REST `power` action `suspend` does the same as the command, and a confirmed `off` discards.

- The state is a file of about the guest's memory size, `suspend.state`. BoxCraft checks for that much free space plus 1 GiB first. It is not written into `disk.qcow2`, so the snapshot list is unchanged and UEFI guests work.
- A resume starts QEMU with the arguments of the suspended session, including the installer disc it was started from, loads the state and deletes it before the guest runs again. A saved state is therefore never loaded twice.
- **A failed suspend leaves the guest running.** Once the state is complete QEMU stops, and only then does the machine count as suspended.
- **A failed resume starts nothing.** The disk is unchanged and the state is kept, so start again to retry or discard it.
- While suspended, changes to the settings, port rules, shared folders, snapshots, disk size, encryption and Secure Boot, and export and removal, are refused: resume and shut down first, or discard the state. As a second guard a resume is refused when the QEMU arguments, the size or modification time of the disk, a data disk or the UEFI variables, or the QEMU version differ from the suspend.
- Refused, with the reason: guided setup, live ISO sessions, encrypted disks (the saved memory would not be encrypted), a machine with a TPM, a guest with host USB or display devices, a guest whose floppy was swapped while it ran, a guest started by an older BoxCraft, and disks of Apple's Virtualization framework or Hyper-V. QEMU refuses a guest that has a shared folder mounted, and that guest keeps running.
- The guest's clock stands still while suspended. After a resume BoxCraft sets it through qemu-guest-agent when the guest runs it. Otherwise the guest corrects it by its own time service, or you set it.
- The saved state holds everything in the guest's memory, including keys and passwords. It stays in the private machine folder and is not part of an export or a clone. See [security](../SECURITY.md) before copying a machine folder.

## Make an independent copy

```sh
"$cli" clone "$id" "Debian test branch"
```

The source must be powered off. BoxCraft measures the required space, converts the current guest-visible sectors to a new standalone image and compares both disks before registering the copy. UEFI clones receive an independent copy of the variable store. The new machine has its own machine and disk IDs. BoxCraft derives a new virtual MAC address from the machine ID and clears host port forwarding rules and shared folders. Snapshot history and running state stay with the original. A machine with [data disks](#add-data-disks) cannot be cloned.

The installed OS still contains the original accounts, host keys and hostname. Review those identities before connecting a clone to a network.

## Grow a disk

On Linux x86-64, a powered-off disk can get a larger capacity. It never shrinks.

```sh
"$cli" resize "$id" 60
```

In the desktop, open **Settings**, choose **Storage**, enter a larger **Disk capacity** and save. This grows the system disk. [Data disks](#add-data-disks) keep their size. The guest sees a larger disk at its next boot. Its partitions and filesystems keep their size until you extend them inside the guest.

Delete the disk's snapshots first, or clone the machine and grow the clone. BoxCraft refuses to resize a disk that has snapshots, because restoring an older one would bring back the smaller capacity. Like a snapshot edit, the resize changes and checks a private copy of the image and then replaces the original, so it needs the same free space. A new capacity that [does not fit the free space](#which-engine-a-disk-belongs-to) of the library's volume is refused.

BoxCraft records the new capacity in `spec.json`, replaces the image and then updates the inventory. If it stops in between, the machine refuses to start or change and names the interrupted capacity. Run the same resize again to finish. No guest data is lost in either state.

## Add data disks

On Linux x86-64, and on an Apple silicon Mac for a disk QEMU runs, a powered-off machine with a system disk can get extra empty disks. A 64-bit machine takes up to 3, and a 32-bit machine or a 64-bit one with its disk controller set to IDE takes 1, because they use the drive slots the system disk and the optical drives leave free. They appear in the guest as further disks on the system disk's controller, in the order shown: IDE, SATA, VirtIO block or NVMe, see [the disk controller](#choose-the-disk-controller). An Arm64 guest sees them as VirtIO disks (`vdb` and on), and Windows on Arm as NVMe disks.

![The Storage tab of Machine settings on Linux with one 4 GiB data disk, an ISO in the optical drive and an image in the floppy drive](settings-storage.png)

```sh
"$cli" data-disk "$id" --add 20
"$cli" data-disk "$id"
```

In the desktop, open **Settings**, choose **Storage**, enter a size under **Data disks** and choose **Add data disk**. The disk is created at once. Other unsaved settings stay open. The guest sees a blank disk at its next start and partitions and formats it itself.

BoxCraft creates the image as `data-<disk-id>.qcow2` in the machine's folder with the same checks as the system disk. It is staged and inspected before it gets its name, and every start, edit and offline operation checks each data disk again. A missing or changed data disk blocks the machine until the file is back, so a guest never boots with a disk silently left out.

To remove one, use the disk ID from the list. **This deletes the disk file and everything on it for good.** It does not go to Trash.

```sh
"$cli" data-disk "$id" --remove DISK_ID --confirm
```

In Settings, choose **Remove…** beside the disk and confirm with **Delete disk**. If the file cannot be deleted after the disk was detached, BoxCraft reports where it was kept.

What the other disk operations do with data disks:

| Operation | Machine with data disks |
| --- | --- |
| Snapshot create and restore | Refused, powered off or running. A snapshot holds the system disk only, and restoring one would leave the data disks out of step. Listing, renaming and deleting existing snapshots still works. |
| Automatic snapshots | Cannot be turned on. If they were already on, each start skips the snapshot and says so in the troubleshooting log. |
| Clone | Refused. A clone copies one disk. |
| Resize | Grows the system disk as before. A data disk has a fixed size. Add a larger one and copy the data inside the guest. |
| `export-disk` | Exports the system disk only, as its help says. |
| `export-appliance` | Refused. The appliance holds one disk. |
| Remove and delete its files | Deletes the data disks together with the system disk. |
| Remove and keep its files | Leaves all files in place. |

Data disks are not available for UEFI boot order changes, hot-plug, existing or imported images, other bus types, or for a disk run by Apple's Virtualization framework or by Hyper-V. Those refuse to start or edit the disk of a machine whose library entry has data disks, and say which engine runs it.

## Choose the disk controller

A 64-bit x86 QEMU disk guest finds its disks on one controller, set in **Settings → Storage → Disk controller** or with `--disk-controller` on `create` and `edit`. It applies at the next start. A system installed on one controller may not start on another.

| Choice | Board | Disks | CD |
| --- | --- | --- | --- |
| SATA (`sata`, the default) | Q35 | SATA ports, up to 3 data disks | SATA |
| IDE (`ide`) | the legacy PC | IDE, 1 data disk | IDE |
| VirtIO block (`virtio`) | Q35 | PCI slot 5, data disks on 6 to 8 | SATA |
| NVMe (`nvme`) | Q35 | PCI slot 5, data disks on 6 to 8 | SATA |

VirtIO block needs the guest's driver: every Linux since 4.0 has it, and Windows needs the VirtIO driver disc before it is installed onto one. Its devices have the VirtIO 1.0 IDs only, so a guest whose driver knows only the older transitional IDs keeps SATA. A start from the disk names it to the firmware first, so OVMF tries it before the network even after a change of controller moved its boot entry. OVMF started from both on an Apple silicon Mac. A BIOS machine on VirtIO block or NVMe has not been tried. A 32-bit machine is always on IDE, and an Arm64 machine has VirtIO block, or NVMe for Windows, whatever is saved.

### Fixed PCI slots

Some guests look for a device in one PCI slot. The devices below have a fixed slot on bus 0, so turning another device on or off never moves them. Every other device, such as the display, the network card, the guest agent's channel, sound and the USB tablet, takes the lowest free slot in turn as before, so a machine saved without these devices keeps its layout until one is turned on.

| Slot | Device |
| --- | --- |
| 00:04.0 | The random number generator (**Settings → Devices**, `--rng`), on every QEMU disk guest |
| 00:05.0 | The system disk on VirtIO block or NVMe, x86-64 |
| 00:06.0 to 00:08.0 | Data disks on VirtIO block or NVMe, x86-64 |

The random number generator is on for new machines: it costs nothing, and a guest without its driver ignores it. A machine saved before it existed has it off, so its devices and any [saved state](#suspend-a-guest-to-disk) still fit.

## Keep a disc in the optical drive

On Linux x86-64, and on an Apple silicon Mac for a disk QEMU runs, the ISO you choose for a machine is remembered on this computer until you remove it. A disk run by Apple's Virtualization framework or by Hyper-V keeps the disc only until BoxCraft closes, and `optical --iso` refuses it with the engine that runs the disk. In the desktop, **Choose ISO…** on the machine overview or in **Settings → Storage** saves it, and **Clear ISO** or **Remove disc** forgets it. From the CLI:

```sh
"$cli" optical "$id" --iso /path/to/tools.iso
"$cli" optical "$id"
"$cli" optical "$id" --clear
```

**Start VM**, **Start from disk** and `start` without `--installer` insert the saved disc read-only and still boot the disk. **Boot installer…** and `start --installer` boot their disc once before the disk, as before, and use that disc instead of the saved one for that start. A guided installation clears the saved disc when it finishes.

The path is kept in `lab.json.media.json` beside the inventory, not inside it, so a library copied to another computer carries no host paths. Before each start BoxCraft checks that the saved file still exists and is a regular `.iso` file. If it is not, the start is refused with the path, until you choose another disc or remove it. A running guest can still eject the disc for its session with `device ID eject`.

## Use floppy images

On Linux x86-64, and on an Apple silicon Mac for a disk QEMU runs, an x86 or x86-64 machine with a system disk can have one floppy drive, A:, for installers and boot disks that come on floppies. The Arm board has no floppy controller, and Apple's framework and Hyper-V have no floppy drive, so saving an image is refused there with the reason. It is absent until you save an image, so a machine without one starts exactly as before. In the desktop, **Settings → Storage → Floppy drive → Choose floppy image…** saves it and **Remove floppy** forgets it. From the CLI:

```sh
"$cli" floppy "$id" --image /path/to/disk1.img
"$cli" floppy "$id"
"$cli" floppy "$id" --image /path/to/work-copy.img --writable
"$cli" floppy "$id" --clear
```

The image must be a raw floppy image of a standard size: 160, 180, 320 or 360 KB, 720 KB, 1.2, 1.44 or 2.88 MB, or the 1.68 MB DMF and 1.72 and 1.84 MB extended formats some installers ship on. BoxCraft reads only the size of the file. It never mounts, parses or runs an image. The guest sees a write-protected disk unless you tick **Let the guest write to this image** or pass `--writable`, and then it writes straight into your file, so give it a copy you can lose.

A floppy in the drive boots before the disk and before an installer disc, as on a real PC. A start with an empty drive goes on to the disk. Remove the floppy when the installer is done, or the guest boots the floppy again at its next restart. A disk that is not bootable stops at the guest's own "Non-System disk" message until you eject it and press a key.

**Change disks while the guest runs.** A guest started with a floppy keeps the drive for that session. When an installer asks for the next disk, run `floppy ID --image disk2.img` again or choose **Devices → Change floppy disk…** in the console, then answer the installer. `floppy ID --clear` and **Devices → Eject floppy disk** empty the drive. The output field `changed_in_running_guest` says whether a running guest got the change. Each change is also what the next start uses. A guest started without a floppy has no drive: save an image and start it again.

The path is kept in `lab.json.media.json` beside the inventory, like the saved disc, and is checked again before each start. A missing or resized file refuses the start with its path. Guided setup, live ISO sessions and software emulation have no floppy drive. Hyper-V and Apple guests are not offered one.

On QEMU 11.1, MS-DOS 6.22 was installed this way from its three setup disks with a change at each prompt and then started from the disk with the drive empty, and Windows 3.1 was installed on it from six disks. The FreeDOS 1.4 Floppy Edition started from its boot disk, partitioned and formatted the disk and took its first package disk. OS/2 Warp 4 started from its Installation Diskette with the CD attached and took Diskette 1, then did not go on at the prompt for Diskette 2, which is not yet explained. In the desktop, Settings showed a saved image and stored the write choice, and **Eject floppy disk** emptied the drive of a running guest. **Choose floppy image…** and **Change floppy disk…** open the system file dialog, which the test display did not have, so picking a file there is unchecked. There is no second drive (B:).

## Reach a guest service over NAT

Power off the machine before changing its network mode or rules. This example forwards TCP port 2222 on the host to port 22 in the guest, then displays the saved rules.

![The Port forwarding page on Linux with two TCP rules from 127.0.0.1 ports 2222 and 8080 to guest ports 22 and 80](port-forwarding.png)

```sh
"$cli" edit "$id" --network nat
"$cli" forward "$id" --rule tcp:2222:22
"$cli" forward "$id"
```

Start the guest and connect to `127.0.0.1:2222` on the host once the guest SSH service is listening. Each rule binds only to IPv4 loopback. This works for disk guests that QEMU runs: on Linux x86-64, and on an Apple silicon Mac for a QCOW2 disk, whether an Arm64 guest on Apple's hypervisor or an x86 guest under emulation. A machine whose disk Apple's framework or Hyper-V runs is refused with the reason, and its saved rules stay inactive. Rules apply at the next start from disk, not to a running guest. Choose TCP or UDP, a host port from 1024 to 65535 and a guest port from 1 to 65535. Each protocol and host port pair must be unique within the machine. A host port that another program or guest already uses refuses the start, and the message names the port and its rule.

Each edit replaces the entire list. Repeat `--rule` in one command to save up to 32 rules, or use `"$cli" forward "$id" --clear` to remove all of them. Disconnected, Internal and Bridged modes keep the rules inactive. Disposable ISO sessions and guided installation leave networking disabled.

## Isolate a guest with Host-only or Internal

Both modes are for Linux x86-64 disk guests and take effect at the next start.

![The Network tab of Machine settings on Linux with Disconnected, NAT, Host-only and Internal, Bridged unavailable, and the packet hold field](settings-network.png)

```sh
"$cli" edit "$id" --network host-only
"$cli" edit "$id" --network internal
```

**Host-only** keeps the guest off every network. The guest still gets the address `10.0.2.15` by DHCP, and this computer reaches it through the machine's port forwarding rules exactly as under NAT. The guest cannot open connections of its own: not to this computer, the LAN or the internet, and it has no DNS. Use it for a service you want to test from the host without letting the guest call out.

**Internal** connects the guest to the other running Internal guests of the same library and to nothing else. There is no DHCP server, so give each guest an address yourself, for example `ip addr add 10.9.0.1/24 dev eth0`, or use the IPv6 link-local addresses the guests assign themselves. A guest that waits for DHCP at boot starts a little slower. This computer has no address on that network and port forwarding rules are not applied. The traffic stays on this computer's loopback interface, but other programs on this computer can join it. See [security](../SECURITY.md).

**A slow link** can be simulated on a Linux x86-64 disk guest in NAT, Host-only or Internal mode. **Settings → Network → Hold packets (ms)**, or `"$cli" edit "$id" --network-delay-ms 100`, makes QEMU hold the adapter's packets in both directions and release them together every 100 ms from the next start. `"$cli" network-delay "$id" 100` changes a running guest at once for that session, and `0` turns it off. A reply from another machine arrives between one and two intervals later than it would have, 1.5 on average. A reply from QEMU's own gateway address `10.0.2.2` arrives up to one interval later. Transfers slow down sharply, to about 2 MB/s at 20 ms and 0.3 MB/s at 100 ms in a test download, but that is a side effect you cannot set. There is no fixed latency, bandwidth limit, packet loss or per-direction setting: QEMU has no mechanism for those that works without administrator rights.

**Bridged** puts the guest on the LAN: see [the next section](#put-a-guest-on-the-lan-with-bridged).

## Put a guest on the LAN with Bridged

A Bridged guest joins a network the host already has and gets its address from the LAN's DHCP server, like another computer. It joins what an administrator set up: BoxCraft never creates a bridge, a tap device or a virtual switch, never edits network configuration and never runs with administrator rights. Port forwarding rules do not apply. The choice takes effect at the next start from disk.

```sh
"$cli" bridges
"$cli" edit "$id" --network bridged --bridge br0
```

`bridges` lists what this host offers, and for each one that cannot be used, why and what an administrator would change. **Settings → Network → Bridged** shows the same list as choices, with the reasons below them and **Check again** to read the host anew. A start is refused before the guest runs when the saved name is missing or cannot be used, with the same reason. MCP has `list_bridges` and the `bridge` setting.

**Linux.** A disk guest that QEMU runs can join:

- A **bridge**, such as `br0` or libvirt's `virbr0`, through `qemu-bridge-helper`. The helper must be setuid root and runnable by your account, and `/etc/qemu/bridge.conf` must allow the bridge. Otherwise the refusal names the line to add, such as `allow br0`, or the command for the helper, such as `chmod u+s /usr/lib/qemu/qemu-bridge-helper`. BoxCraft looks for the helper beside the QEMU it runs, then in `/usr/lib/qemu` and `/usr/libexec`. When the file has both an `allow` and a `deny` line for the bridge, or BoxCraft cannot read it or a file it includes, the helper decides when the guest starts. A helper given its rights by file capabilities instead of setuid is refused.
- A **tap device** your account owns, made beforehand with `ip tuntap add tap0 mode tap user $USER`. QEMU opens it directly, with no helper and no scripts. A tap not attached to a bridge reaches only what the host routes to it, and the choice says so.

**Windows.** A disk guest that Hyper-V runs joins an **External virtual switch**, chosen by name. BoxCraft lists the switches through Hyper-V's WMI provider and adds the adapter to the temporary VM the same way, with the machine's MAC address, before the VM starts. The Default Switch and Internal or Private switches are listed with why they cannot be used. Creating an External switch needs an administrator, in Hyper-V Manager's Virtual Switch Manager. The console's cable command does not apply to a bridged adapter. This has not yet been tried on a Windows computer.

**Mac.** Refused, on both engines. Apple's Virtualization framework bridges a guest only for an app Apple has granted the restricted `com.apple.vm.networking` entitlement. On macOS 27.4 a test program signed ad hoc with that entitlement was killed at launch, and without it the configuration was refused. QEMU's `vmnet-bridged` and `vmnet-shared` networks, through Homebrew's QEMU 11.2, stopped with "cannot create vmnet interface: general failure (possibly not enough privileges)" without root. The vmnet network objects of macOS 26 and later offer shared and host modes only. Choose NAT.

## Share a host folder with a Linux guest

On Linux x86-64 and on Apple silicon, a disk guest can be offered up to 8 host folders. Power off the machine first. Each folder gets a tag of 1 to 31 letters, digits, hyphens or underscores, and is read-only unless you add `:rw`.

![The Shared folders page on Linux with one read-only host folder, its tag and the mount command to run in the guest](shared-folders.png)

```sh
"$cli" share "$id" --folder docs=/home/me/Documents --folder scratch:rw=/home/me/scratch
"$cli" share "$id"
```

The output lists each share with a `guest_mount` command. BoxCraft does not mount anything in the guest. After the next start from disk, run that command inside a Linux guest. The command depends on [the engine that runs the machine's disk](#which-engine-a-disk-belongs-to), and `share` and the Shared folders page print the one for this machine. QEMU, on Linux and on a Mac, serves the folders over 9p, so the guest's kernel needs 9p over virtio (the `9p` and `9pnet_virtio` modules):

```sh
sudo mkdir -p /mnt/docs && sudo mount -t 9p -o trans=virtio,version=9p2000.L,ro docs /mnt/docs
```

Apple's Virtualization framework, which runs a Mac's raw disks, serves the folders over virtiofs, so the guest's kernel needs the `virtiofs` module and the command is:

```sh
sudo mkdir -p /mnt/docs && sudo mount -t virtiofs -o ro docs /mnt/docs
```

In the desktop, a machine's page has a **Shared folders** section that lists each folder with its access. Choose **Add a folder…** or **Change shared folders…** there, or **Machine → Shared folders…**, add folders, then copy the command shown under each row. Each edit replaces the entire list, and `--clear` removes all of it. BoxCraft resolves links when saving and stores the real folder. A folder that is missing, replaced by a link or moved blocks the next start until you review the list. Tags and folders must be unique within the machine, and `/` cannot be shared. QEMU and Apple's framework enforce read-only on the host side, so remounting in the guest does not make it writable. On macOS, files the guest creates in a writable folder belong to your account, under either engine. On macOS 27 with Homebrew's QEMU 11.2, an Alpine 3.25 Arm64 guest on a QCOW2 disk read a host file from a read-only share, could not write to or delete from it even after remounting it read-write, and wrote a file to a writable share that the host then read. Clones start with no shared folders. Live ISO sessions and guided installation never receive host folders. Windows guests, automatic mounting and the Hyper-V host are not supported.

A writable folder lets the guest create, change and delete files there with your host account's permissions. Files keep the numeric owner the host assigns, so guest users may see unfamiliar owners. Links the guest creates appear as real links on the host. See [security boundaries](../SECURITY.md).

## Add a TPM

A disk guest on Linux x86-64 can have a TPM 2.0 device, and so can an Arm64 [QEMU disk guest on an Apple silicon Mac](HOSTS.md#qemu-disk-machines-on-a-mac). It is off by default. Install the `swtpm` package first, on a Mac with `brew install swtpm`. BoxCraft looks for `swtpm` on PATH, and on a Mac in Homebrew's folder too, and tells you when it is missing instead of starting the guest without the device.

```sh
"$cli" edit "$id" --tpm true
"$cli" start "$id"
```

In the desktop, choose **Settings → Security → Add a TPM 2.0 device**. The device appears at the next start from disk. A Linux guest shows it as `/dev/tpm0`. Guided setup and live ISO runs have no TPM, except [guided Windows setup](GUIDED-SETUP.md#windows-11-from-unverified-media) on a machine that has one.

On the Arm board the TPM is QEMU's `tpm-tis-device` without the physical presence interface (`ppi=off`), the small memory window through which a guest asks the firmware to clear the TPM at the next start: Apple's hypervisor maps memory in whole 16 KiB pages and QEMU 11.2 refuses to start with that 1 KiB window. Windows 11 Setup accepted this device as TPM 2.0. An x86 machine on a Mac, which runs under software emulation, gets no TPM: it is refused by name.

The TPM's keys and counters are kept in the `tpm` folder of the machine folder, unencrypted, and belong with the disk:

- **Removing the machine with its files** deletes them with the disk. Keeping its files keeps them.
- **A clone** starts with a new, empty TPM. Anything the original guest sealed to its TPM, such as a disk encryption key, cannot be unsealed in the clone.
- **Snapshots** are refused while the TPM is on, because they cannot include its state. An automatic snapshot before a start is skipped with a line in the troubleshooting log. Turn the TPM off with `--tpm false` to use them. The guest then starts without the device.
- **Exports never hold TPM state.** A disk or appliance export of a machine with the TPM on is refused, with nothing written, until you [agree to leave the TPM behind](#export-a-machine-that-has-a-tpm).
- **Turning the TPM off** keeps the `tpm` folder. Turning it on again brings the same TPM back. A snapshot restored in between is not matched to it. To discard the TPM for good, delete the `tpm` folder yourself while the machine is off.

Back up the `tpm` folder together with the disk. There is no reset command, no endorsement certificate and no migration of the state to another host. The desktop hides the setting on Windows, and on a Mac offers it only for an Arm64 machine whose disk QEMU runs. A machine that has it on does not start on Windows, on an Apple disk or as an x86 machine on a Mac, and `create`, `edit` and Settings refuse to turn it on there.

## Encrypt a disk

On Linux x86-64 a machine's system disk can be encrypted at rest with LUKS inside its QCOW2 file. BoxCraft never saves the passphrase. It asks at every start, and a lost passphrase cannot be recovered.

![The Disk encryption page on Linux for a disk that is not encrypted, listing what encryption does not cover above the passphrase fields](disk-encryption.png)

- **Create a disk encrypted.** Choose **Disk encryption…** from the machine menu before the machine has a disk, or pipe one line: `printf '%s\n' "$passphrase" | "$cli" disk "$id" --encrypt-stdin`.
- **Encrypt, decrypt or change the passphrase** of a powered-off disk on the same page, or with `"$cli" disk-encryption "$id" --encrypt`, `--decrypt` or `--change`. Each reads the passphrase as one line from a pipe. `--change` reads the current one and then the new one. Without a flag the command prints whether the disk is encrypted. Delete the disk's snapshots and remove its data disks first.
- **Start** from the desktop, which asks in a masked field that has the keyboard as it opens and takes Enter, or with `printf '%s\n' "$passphrase" | "$cli" start "$id" --passphrase-stdin`. A wrong or missing passphrase starts nothing. The [MCP server](MCP.md) cannot start an encrypted machine because it accepts no secrets.

A passphrase is one line of 1 to 512 bytes without control characters. Encrypting or decrypting writes a new image beside the old one, compares the two sector for sector, checks the new one and only then renames it over the old one, so a failure or a wrong passphrase leaves the disk as it was. An interrupted run can leave a file beginning with `encrypting-` or `snapshot-`, which BoxCraft never boots. Changing the passphrase adds a keyslot for the new one and erases the old one on a private copy published the same way. The data key stays the same, so a copy of the file made earlier still opens with the old passphrase.

The library records nothing about encryption: the image header says whether the disk is encrypted. qemu-img and QEMU read the passphrase from their standard input through a secret object, so it never appears in a process argument, an environment variable, the troubleshooting log or a support bundle. Only a passphrase change needs a second secret, which is held in an unnamed, already deleted file in memory-backed `/dev/shm` and read through BoxCraft's own file descriptor.

What is and is not covered:

- **Covered:** the guest-visible contents of the system disk file `disk.qcow2`.
- **Not covered:** the guest's memory while it runs, the EFI variables file `vars.fd`, TPM state, the serial log, screenshots, the troubleshooting log and the machine's name and settings. QEMU holds the key in memory while the guest runs.
- **Not wiped:** encrypting an existing disk frees the old unencrypted file without overwriting it, so its blocks can remain in the filesystem's free space. Create the disk encrypted to avoid that. Decrypting writes the contents to the host unencrypted.

Other disk operations with an encrypted disk:

| Operation | Behavior |
| --- | --- |
| Snapshots, powered off or running with memory, and automatic snapshots | Refused. An automatic snapshot is skipped with a line in the troubleshooting log and the guest still starts. |
| Clone, resize, disk export, appliance export | Refused. Remove the encryption, do the operation, then encrypt again. |
| Data disks | Refused, because a data disk would not be encrypted. A machine with data disks cannot be encrypted. |
| Import | Imported disks arrive unencrypted and can be encrypted afterwards. Encrypted VMware and VirtualBox inputs are refused as before. |
| Guided setup | Creates an unencrypted disk. Encrypt it after the install. |
| Boot installer, saved optical disc, NAT, shares, TPM | Work as usual after the passphrase is entered. |
| Remove and delete its files | Deletes the folder. Deleting frees the blocks without overwriting them. |
| Recover an interrupted allocation | Works. The image is inspected but not checked, because a check needs the passphrase. |

Remembering the passphrase in a system keyring, unattended unlock and key files are out of scope. Encryption was exercised with a BIOS test guest only, not with UEFI or an installed operating system. Windows and macOS hosts do not offer it.

## Where the files live

For an inventory called `lab.json`, storage lives under `lab.json.machines/<machine-uuid>/`. The directory is private to the current user.

| File | Purpose |
| --- | --- |
| `disk.qcow2` | Guest sectors and any internal disk snapshots |
| `data-<disk-uuid>.qcow2` | An added data disk. It never holds snapshots |
| `vars.fd` | Writable UEFI variables private to this guest, present for UEFI only |
| `snapshot-vars/` | The UEFI variables each snapshot of a UEFI disk was taken with, one file per snapshot named by its name in hexadecimal |
| `vars.fd.restoring`, `restore.json` | A restore's variables and the record of the image it replaces, present only while a UEFI restore runs |
| `vars.fd.before-secure-boot`, `vars.fd.without-keys`, `vars.fd.with-keys` | The variables file a [Secure Boot change](HOSTS.md#secure-boot) replaced, one at most, kept until the next successful start |
| `snapshots.json` | Which snapshot each snapshot and the current state were taken from, and when. See [the snapshot tree](#the-snapshot-tree) |
| `spec.json` | Machine and disk identity, boot profile, firmware choice and the advisory lock used during setup and offline operations |
| `clone.pending.json` | Temporary definition for an independent clone awaiting inventory registration |
| `runtime.json`, `qemu.pid` and local sockets | Session metadata and control channels for reconnecting to QEMU |
| `launch.json` | The QEMU arguments and disc of the last start, which a [suspended guest](#suspend-a-guest-to-disk) is resumed with |
| `suspend.state`, `suspend.json` | A suspended guest's memory and devices, and the record that makes them count. Both are deleted on resume or discard |
| `qemu.err` | On Windows, what QEMU printed in its last run. Elsewhere its startup messages go to the troubleshooting log |
| `tpm/`, `tpm.sock` | State of the machine's [TPM](#add-a-tpm) and the socket swtpm serves it on while the guest runs |
| `boxcraft.log`, `boxcraft.log.1` | Troubleshooting log of recent launches, at most 64 KiB each |
| `serial.log`, `serial.log.1`, `serial.fifo` | Guest serial output when the serial port is set to Log file or Socket, or for a manual installer start that [answers a Windows disc's key prompt](GUIDED-SETUP.md#windows-11-from-unverified-media), at most 1 MiB each, and the pipe QEMU writes it to |
| `serial` | Unix socket of the guest serial port when it is set to Socket |
| `captures/` | Traffic captures as `.pcap` files named after their UTC start time, at most 256 MiB each and 16 per machine, and a `.pcap.fifo` pipe beside the one being recorded |

Existing version 1 inventories remain readable. The next successful write upgrades the inventory to version 2. The disk records resolved architecture, firmware and logical capacity when allocated. Architecture and firmware become fixed while attached, and the capacity can only [grow](#grow-a-disk). Removing a machine from the library preserves its files unless you choose to delete them. Keep backups of the inventory and corresponding powered-off machine directories together. Re-registering an arbitrarily removed disk is outside the current workflow.

### Which engine a disk belongs to

A disk stays with the engine that created it, and BoxCraft never converts one. The engine is not saved in the library. It is read from the identity file in the machine folder: `spec.json` beside `disk.qcow2` is a QEMU disk, `apple-disk.json` beside `disk.raw` is a disk of Apple's Virtualization.framework, and `hyperv-disk.json` beside `disk.vhdx` is a Hyper-V disk. The host's own identity file wins when a folder holds both. On a Mac and on Windows the machine overview shows this as **Engine**. Linux has only QEMU disks and shows no such row.

QEMU comes first for a new disk wherever it can run the machine. On an Apple silicon Mac with QEMU installed the desktop and the CLI create and run [QCOW2 disks](HOSTS.md#qemu-disk-machines-on-a-mac). There the desktop's review page of a new disk and `disk --engine auto|qemu|native` [choose the engine](HOSTS.md#choosing-the-engine-of-a-new-disk-on-a-mac): QEMU by default where it was found, Apple Virtualization by name, and an engine that cannot run the machine is refused with the reason. Nothing changes the engine of a disk that exists. On Windows x64 with QEMU and the Windows Hypervisor Platform the CLI creates and runs [QCOW2 disks](HOSTS.md#qemu-disk-machines-on-windows) for BIOS machines, and the desktop still creates Hyper-V VHDX disks. The QCOW2 file operations (create, snapshot, grow, data disk, clone and export) pass on both against the real `qemu-img`, and the CLI offers them for QEMU disks there, except data disks: wherever this page says Linux x86-64 for [growing a disk](#grow-a-disk), [exporting a VirtualBox disk](#export-a-virtualbox-disk), [importing an appliance](#import-a-local-appliance), a VirtualBox machine, a [VMware machine](#import-a-cold-vmware-machine) or a standalone VDI, VHD or VMDK, [exporting an appliance](#export-a-powered-off-appliance), the same commands work on a QEMU disk on an Apple silicon Mac and on Windows x64. An import always makes a QEMU disk, so it needs QEMU able to run that machine there. The desktop on a Mac offers them for a QEMU disk, and the desktop on Windows does not yet. On a Mac the desktop also offers **Machine → Snapshots…** for a powered-off QEMU disk, BIOS or UEFI; a running guest must be powered off first, and there are no memory snapshots. `auto-snapshot` turns on [automatic snapshots](#automatic-snapshots) there. An Apple raw disk or a Hyper-V VHDX is refused by name. On Windows a guest that ended with its starting command shows `interrupted`, and like a killed QEMU on Linux it must be started and shut down once before its disk can be exported, resized or deleted with its machine. On Windows the machine folders have no owner or access check and the free-space check asks PowerShell, as the Hyper-V disks already do.

A sparse image grows as the guest writes. BoxCraft checks for 1 GiB of free space before allocation or a snapshot edit. Cloning requires the estimated image size plus that reserve. The logical capacity remains unreserved, but it must fit: creating a system disk or a data disk is refused when its capacity is larger than the free space of the library's volume, and growing a disk is refused when the new capacity minus the host space the disk's folder already holds is larger. The message names the free space. This is one reading when the disk is created or grown. It does not add up the disks of several machines, and it does not apply to an import or a clone. `create`, the MCP `create_machine` tool and the desktop still save a definition with a larger planned disk, because a definition allocates nothing, and say with the same message that its disk cannot be created yet. Where the free space cannot be read (a Linux host other than x86-64, or Windows when PowerShell does not answer), nothing is checked.

Snapshot edits try a filesystem reflink first. Without reflink support, BoxCraft measures the disk file’s data ranges and checks for enough space for those ranges plus the reserve. Copying a large disk can take time, even when deleting a snapshot. A filesystem that cannot report sparse ranges may prevent the operation. Monitor actual free space, especially when keeping multiple snapshots.

## Failure and recovery

- **Serial output** is off until you choose **Settings → Serial port** or `"$cli" edit UUID --serial log`. It applies to the next start from disk on Linux x86-64, and on an Apple silicon Mac for a disk QEMU runs, never to guided setup. A disk run by Apple's Virtualization framework or Hyper-V has no serial port. `"$cli" serial-log UUID` prints the last 64 KiB, with the end of the previous boot first. A new start moves the current file to `serial.log.1`. With `--serial socket`, the console's [serial terminal](CONSOLE.md#connect-to-a-guest-serial-socket) and `"$cli" serial-send UUID TEXT` talk to the port, `"$cli" serial-socket UUID` prints the socket path and whether the guest is running, and a local tool such as `socat - UNIX-CONNECT:serial` run inside the machine folder talks to it too. One client is served at a time. A socket port keeps the same capped log of what the guest writes, never what a client sends, so `serial-log` reads it as well. The guest must use its first serial port itself, for example with `console=ttyS0` on a Linux kernel command line. An Arm64 guest's first serial port is `ttyAMA0`. See [security](../SECURITY.md) before sharing serial output.
- **Traffic captures** record a running Linux disk guest's network adapter into a pcap file for Wireshark or `tcpdump -r`. `"$cli" capture-traffic UUID start` begins one in the machine folder's `captures` folder and `stop` ends it; `list` prints names, sizes and the folder, and `delete NAME` removes a finished one. A capture also ends when the guest stops or the file reaches 256 MiB, a machine keeps at most 16, and a start needs 256 MiB plus 1 GiB free. Packet times in a capture started long after power-on run ahead by the guest's running time. A capture holds everything the guest sent and received, see [security](../SECURITY.md) before sharing one.
- **A guest that will not start or stopped unexpectedly** leaves lines in its troubleshooting log. Read it with `"$cli" log UUID` or choose Troubleshooting log from the machine menu, where Copy log puts the text on the clipboard. Each entry has a UTC time. The log records start requests with CPU count, memory, firmware and network mode, start failures with the messages QEMU printed while starting, shutdown, reset and power-off requests, and an exit noticed at the next start or read. Host paths outside the machine folder are replaced with `<host path>`. The command line, guest screen, serial output, keystrokes and passwords are not recorded. QEMU detaches after startup, so later QEMU messages are not captured. When the file reaches 64 KiB it becomes `boxcraft.log.1` and replaces the previous one. To hand the log and a description of the host to someone else, choose **Support bundle** from the Help menu or run `"$cli" support-bundle FILE.zip`, with `--machine UUID` for one machine. Both show every entry first (`--dry-run` in the CLI) and replace your home, library and shared-folder paths and MAC addresses. See [what a bundle holds](../SECURITY.md).
- **A suspended guest that will not resume** keeps its saved state and its disk. The message names the cause: a changed setting or disc, a changed disk file, another QEMU version or a state file QEMU cannot read. Undo the change and start again, or discard the saved state with `"$cli" suspend "$id" --discard` and start from the disk. A `suspend.state` without `suspend.json` is what an interrupted suspend or discard leaves: it is never loaded and the next suspend replaces it.
- **Disk busy** means another operation may hold the metadata lease or QEMU may still own the image. Check the machine status and reconnect or shut down the guest. The OS releases a process’s locks on exit. Keep lock files in place.
- **Interrupted allocation** can leave a complete disk directory next to a definition that still has no disk. Choose **File → Reload library**, select that machine and choose **Recover disk**. The equivalent CLI command is `"$cli" disk "$id" --recover`. Recovery checks the saved identity, boot settings, firmware and image before attaching it. It leaves the machine powered off.
- **Interrupted clone** can leave a new disk without a library entry. Reload first. If the copy is absent, run `"$cli" disk "$id" --recover` against the same library with the **new clone UUID** from the error. If the app exited before reporting it, use the UUID of the directory containing `clone.pending.json`. The CLI verifies that pending definition and the disk before registering the copy. A conflicting name or identity prevents registration and keeps the pending files. Reload the desktop to see the recovered copy. No command runs the installer again.
- **Interrupted snapshot edit** can leave a file beginning with `snapshot-`. BoxCraft only boots the published `disk.qcow2`. Reopen **Snapshots** and choose **Refresh**, or run `"$cli" snapshot "$id" list`. If a restore was interrupted, the list cannot tell which disk contents are active and shows the current state with an unknown parent. Check a known guest file before deciding whether to restore again.
- **Incomplete staging** directories beginning with `allocating-` are outside the published machine path. Never replace managed files with temporary copies. Before cleaning up abandoned files, confirm that no process is still using them and preserve any data you need to investigate.
- **Damaged or missing files** require investigation. The managed path rejects redirected directories, linked files, backing chains and unexpected disk formats. Preserve the inventory and machine directory before attempting repair. Repeating allocation never overwrites an existing machine directory.

## Verification

Run these opt-in tests on Linux x86-64 with `qemu-img`, `qemu-io`, `flock`, QEMU with TCG and [UEFI firmware BoxCraft can find](HOSTS.md#uefi-firmware). Use a temporary filesystem with sparse file support and at least 1 GiB free. The smoke script also uses KVM. Fixtures and test disks are created in temporary directories.

```sh
cargo test --locked -p boxcraft-io --lib storage:: -- --include-ignored
cargo test --locked -p boxcraft-engine --test it storage:: -- --include-ignored
cargo test --locked -p boxcraft-engine --lib network:: -- --ignored
scripts/smoke-disk.sh
```


## Export a VirtualBox disk

On Linux x86-64, shut down a VM with a BoxCraft-managed disk, then export its current disk contents. The output extension selects VDI, VHD, or VMDK:

    boxcraft-cli export-disk MACHINE_ID ./machine.vdi

Install your distribution's qemu-img package (qemu-utils on Ubuntu). The command creates a standalone [VirtualBox-compatible disk](https://docs.oracle.com/en/virtualization/virtualbox/7.2/user/storage.html) and compares it with the original. Export supports disks up to 128 GiB and conservatively checks space for the full virtual capacity plus 1 GiB. The output must be a new filename outside the managed-disk folder. BoxCraft never changes the source or replaces an existing file.

In the desktop, select the powered-off machine and choose **Machine → Export…** (Ctrl+E, or Command+E on a Mac), or **Export…** in the machine's row menu. **Choose file…** opens a save dialog, and the ending of the file name chooses the format: `.vdi`, `.vhd` or `.vmdk` for the disk alone, `.ova` for [an appliance](#export-a-powered-off-appliance), or `.ovf` for the same appliance as a new folder with that name. **Export** runs in the background and the status line names the file written, or gives the engine's reason when it refuses. A name that already exists is turned down before anything runs. A disk that belongs to Apple's framework or to Hyper-V cannot be exported, and the page says so instead of offering a destination.

The result lists what the file holds (`carried`) and what it leaves out (`not_carried`), and the desktop's export page shows the same sentences before anything is written. Use the exported disk as the existing hard disk for a compatible VirtualBox VM. This transfers disk sectors, not the machine definition, snapshot history, EFI variables, or any TPM state. A machine with the TPM on is exported only with [`--without-tpm`](#export-a-machine-that-has-a-tpm). The destination still needs the matching guest architecture, firmware, and compatible hardware settings. BoxCraft continues to use its native managed storage; direct attachment of these formats, export of an Apple or Hyper-V disk, VHDX, legacy Parallels HDD, and VirtualBox guest boot validation are not part of this command.

## Import a local appliance

On Linux x86-64, BoxCraft can copy one trusted raw or standalone stream-optimized VMDK disk from a local OVF or a descriptor-first OVA. It creates a private standalone QCOW2, checks its guest-visible bytes against the source, and registers a new powered-off machine with networking disconnected. The original files are never changed.

In the desktop app, choose **Inspect appliance**, open the OVF or OVA, then choose the source architecture and firmware, confirm the source, and select **Import appliance**. The page selects the architecture and firmware the appliance states. The machine is named after the appliance, or after it with a number, such as `RT 2`, when a machine already has that name. A name that is taken is said at the name field, and **Import appliance** stays off until the name is free. The disk copy runs in the background. Import never powers on the new machine. The command-line equivalent is:

    boxcraft-cli inspect appliance.ova
    boxcraft-cli import-appliance appliance.ova --architecture x86_64 --firmware bios --trust-source

`--architecture` takes `x86`, `x86_64` or `aarch64` (`x86-64`, `amd64` and `arm64` work too, in any letter case), and `--firmware` `bios` or `uefi`. An Arm64 machine is UEFI only and is imported wherever QEMU can run one from a disk, which today is an Apple silicon Mac. Both flags may be left out for an appliance that states them: [one BoxCraft exported](#export-a-powered-off-appliance) states both, and another product's states UEFI when it carries VMware's `firmware` key. An appliance that says neither is refused until you choose, and a flag you give wins over the descriptor. A name a machine already has, the appliance's or one given with `--name`, is refused before anything is copied, with the clash named and a free name to pass with `--name`. `inspect` prints what the descriptor states under `machine`, the capacity it states for a single disk under `disk_bytes`, and under `not_carried` what an import of it will not bring. The processor count and memory are taken from the descriptor's virtual hardware section each on its own: one that is missing, listed twice, out of range or in an unknown unit shows as `null` and the import keeps the default of a new machine for it. What it does state goes through the same validation as a new machine's settings, and a value that fails it refuses the import with nothing registered.

The import takes the processor count and memory from the descriptor's hardware items when each is listed once in a unit BoxCraft knows, and the standard defaults otherwise. The guest label comes from a BoxCraft appliance or from `--guest`, and is `Imported appliance` otherwise. The label matters on Arm64: a machine whose label starts with `Windows` gets an NVMe disk and a USB disc drive, which Windows on Arm has drivers for, and any other label gets VirtIO devices. Its disk is rounded up to a whole GiB with zero-filled padding. UEFI requires [firmware on the host](HOSTS.md#uefi-firmware) and starts with new variables, so the firmware finds only the fallback loader on the disk, `\EFI\BOOT\BOOTX64.EFI` or `BOOTAA64.EFI`. BoxCraft does not look for that file, and an import does not say the guest will start. The machine arrives powered off, disconnected from the network, with Secure Boot and the TPM off. OVF descriptors must declare one virtual system and one supported disk, referenced by a plain adjacent filename. For VMDK, the descriptor must use the streamOptimized format URI and the virtual capacity must match the disk. OVA members must be simple regular files; the disk is capped at 128 GiB. Allow free space for both the staged raw bytes and the new disk.

`--trust-source` is required because BoxCraft does not authenticate manifests or signatures during import. Do not import untrusted appliances. Split or parent-backed VMDK, QCOW2-container appliances, links, external URLs, multi-VM appliances and hardware/network import are not supported in this workflow. The preview remains read-only until you explicitly choose Import. Every desktop host can preview OVF/OVA. The import makes a QEMU disk, so it runs on Linux x86-64 and, [where QEMU runs the machine](#which-engine-a-disk-belongs-to), on an Apple silicon Mac and from the CLI on Windows x64.

BoxCraft decodes the VMDK in process with the MIT-licensed [rust-img-vmdk](https://docs.rs/crate/rust-img-vmdk/0.7.0) block-device API. The reader receives only the selected member’s byte range, has no filesystem names to follow, and checks both stored and decoded sizes before staging. QEMU receives only the private staged raw bytes.

To run the synthetic, no-boot smoke on Linux with qemu-img installed, build the CLI and run `python3 scripts/smoke-appliance.py target/debug/boxcraft-cli`.

### VirtualBox migration coverage

[VirtualBox 7.2 documents](https://docs.oracle.com/en/virtualization/virtualbox/7.2/user/working-with-vms.html) OVF as a descriptor plus disk files and OVA as the single archive form. Stock exports typically use compressed VMDK. OVF/OVA exports flatten the current disk state; they do not carry over snapshot history.

| Source | Current BoxCraft capability | Remaining work |
| --- | --- | --- |
| Local OVF/OVA with one raw disk | Preview on all desktop hosts; copy and register on Linux x86-64 | No manifest authentication. Of the hardware only processor count, memory and firmware are read, and no network settings. |
| VirtualBox-style OVF/OVA with one stream-optimized VMDK | Preview; copy and register the bounded standalone format on Linux x86-64 | Checked with appliances VBoxManage exported from a synthetic disk (see the [compatibility check](#virtualbox-compatibility-check)), not with an installed guest. Multiple disks/systems and manifest verification need separate coverage. |
| Native `.vbox` VM settings | Cold x86-family machine on Linux x86-64 or supported QEMU hosts; Arm64 UEFI on Apple silicon QEMU; adjacent standalone VDI, VHD or sparse VMDK disks (multiple on Linux x86-64 and Apple silicon QEMU) | No snapshots, attached removable media, saved state, external paths or original controller/network settings. |
| Native VMware `.vmx` settings | Linux x86-64 CLI: one cold x86-family machine with one adjacent single-file growable VMDK | Hand-written fixtures only, not real VMware files. Workstation's default split disk, preallocated disks, snapshots, linked clones, suspended or encrypted machines and original devices are refused or not carried over. |
| Standalone VirtualBox VDI 1.1 | Linux x86-64 CLI and desktop: fixed and dynamically allocated, one disk, no snapshots | A loose disk does not provide machine settings. |
| Standalone VHD 1.0 | Linux x86-64 CLI: fixed and dynamically allocated, no parent | Differencing and split VHD and VHDX are not accepted. |
| Standalone sparse VMDK | Linux x86-64 CLI: self-contained streamOptimized and monolithicSparse | Flat, split, backing disks and other layouts are unsupported. |
| Standalone legacy Parallels HDD | Unsupported as machine import | Needs a distinct bounded reader. |
| Snapshots, backing files, saved memory state, encryption, raw-device mappings | Unsupported | Require separately verified chains or explicit export/flattening. Never open arbitrary paths or attach physical disks from an appliance. Saved state is not a substitute for a cold boot. |

In the desktop, **File → Add existing machine or disk…** (Ctrl+Shift+A, or Shift+Command+A on a Mac; also **Add existing** on the Get started page) opens a `.vbox` or `.vmx` settings file or a standalone `.vdi`, `.vhd` or `.vmdk` disk. Choosing a file only reads it: the page shows the name, firmware, processor count, memory and disk size it found and what an import does not carry over, and a file the engine refuses opens no page and gives the reason. Choose x86 bitness when the machine records an x86 platform; an Arm64 VirtualBox machine preselects its architecture. For a standalone disk choose its architecture, firmware and optionally its guest label, tick that the source is shut down and trusted, and choose **Import**. The page lists what the import will not carry over, the UEFI variables among them. The copy runs in the background with the same checks as the commands below, and the new machine is selected, powered off and disconnected from the network. `boxcraft-cli inspect FILE` prints the same reading as JSON. On an Apple silicon Mac the import runs in the desktop when QEMU can run the machine, the page names the engine, which is QEMU with an x86 guest emulated, and **Start VM** then boots it in the console. On Windows the desktop does not manage QEMU disks yet, so **Import** stays off there with that reason; use the commands below.

To copy a standalone VDI, VHD or sparse VMDK into a new powered-off machine, supply its source architecture and firmware:

```sh
boxcraft-cli import-disk ./legacy.vdi --name "Old VM" --architecture x86_64 --firmware bios
```

`--architecture aarch64 --firmware uefi` imports an Arm64 disk where QEMU can run one, and `--guest "Windows 11"` gives the machine the guest label a disk file cannot record, which on Arm64 [chooses its disk devices](#import-a-local-appliance). For a fixed or dynamically allocated VHD, use a .vhd path in the same command. The input is opened read-only. BoxCraft rejects parent-backed and snapshot VDIs, does not read another disk through a VDI, and builds a private managed copy from decoded sectors. The input VM should be shut down before import. A standalone `.vmdk` must have one embedded sparse extent; BoxCraft does not open files named inside disk descriptors.

To copy a trusted cold VirtualBox machine, place its standalone disks beside its `.vbox` file and shut down the source VM. The settings must reference each disk by a local basename and an attached UUID in the machine's media registry. For multiple disks, use one storage controller with distinct numbered slots; the lowest slot is imported as the system disk. Additional disks are copied and checked before any inventory is published, up to the host profile's data disk limit. Multiple storage controllers and snapshot chains still need separate handling.

```sh
boxcraft-cli import-virtualbox ./Guest.vbox --architecture x86_64 --trust-source
```

The import preserves the name, CPU count, RAM and supported BIOS/EFI firmware. For persistent UEFI, the host needs [UEFI firmware](HOSTS.md#uefi-firmware) (the `ovmf` package on Ubuntu). Select `x86` or `x86_64` explicitly because the VirtualBox x86 platform alone does not specify the guest bitness. For an Arm64 UEFI machine use `--architecture aarch64`; the desktop preselects this when the settings record the Arm platform. The recorded guest OS type is a hint, not a detection of the installed system. An Arm64 import still requires a host capable of running that profile. This is a powered-off copy with no inherited network, MAC address, port forwards, device/controller model, boot order, EFI variables or removable media. Only files owned by the importing user are accepted, and the source is left unchanged. Test the new VM before removing its source.

### Import a cold VMware machine

To copy a trusted cold VMware Workstation machine, shut it down in VMware, close it there, and point BoxCraft at its `.vmx` settings file. Its one virtual disk must sit beside that file:

```sh
boxcraft-cli import-vmware ./Guest.vmx --architecture x86_64 --trust-source
```

The import keeps the display name, CPU count, memory and BIOS or EFI firmware, and follows the same rules as the VirtualBox import: the settings file is read up to 1 MiB, the disk is looked up by plain file name in the same folder, only regular files you own without links are opened, nothing in the source folder is written, the copy is compared with the source before the machine is registered, and the machine is left powered off with networking disconnected. Optical drives, network cards, MAC addresses, controller models, shared folders, EFI variables and every other key are not carried over. Non-ASCII names are read only from a file that declares UTF-8.

| VMware disk layout (`createType`) | Result |
| --- | --- |
| `monolithicSparse`: growable, stored as a single file | Imported |
| `streamOptimized`: compressed single file | Imported |
| `twoGbMaxExtentSparse`: growable, split into multiple files | Refused |
| `monolithicFlat` and `twoGbMaxExtentFlat`: preallocated | Refused |
| `fullDevice`, `partitionedDevice` and `rawDisk` devices: physical disks | Refused |
| Any disk with a parent: snapshots and linked clones | Refused |

**Workstation's default disk is not accepted yet.** The New Virtual Machine wizard preselects **Split virtual disk into multiple files**, which writes `twoGbMaxExtentSparse`. Only machines created with **Store virtual disk as a single file** import directly. Convert a split or preallocated disk with VMware's own tool, `vmware-vdiskmanager -r SOURCE.vmdk -t 0 NEW.vmdk`, and point the machine at the new disk first. BoxCraft also refuses a suspended machine, an encrypted machine or one with a virtual TPM, more than one disk, and a machine with a `.lck` entry beside its files. Delete snapshots in VMware, or make a full clone of a linked clone, before importing. Each refusal names its reason and leaves the library unchanged.

This importer was built from the public `.vmx` key names and checked against hand-written settings files and disks made by `qemu-img` (`python3 scripts/smoke-vmware-import.py target/debug/boxcraft-cli`). No file written by a VMware product has been imported, so a check with real Workstation machines is still needed.

[VirtualBox's storage guide](https://docs.oracle.com/en/virtualization/virtualbox/7.2/user/storage.html) distinguishes the VDI, VMDK, VHD and legacy HDD containers. A successful disk copy does not prove a guest will boot. On Apple silicon and Windows an import always makes a QEMU disk; an Apple raw disk or a Hyper-V VHDX can neither be imported into nor exported. Migrated guests may require firmware, drivers or security devices not provided by the target host.

## See every disk and disc

**File → Disks and media…** is one page for everything the library keeps on this computer or points at, across all machines. While it is open, the top row's machine buttons (Settings, Choose ISO, Start) are switched off, as on the preferences and About pages, because the page is not about one machine. It has three sections, each a table you can sort by any heading:

![The Virtual disks section of Disks and media on a Mac: two machines' system disks and a kept Apple disk of 300 MiB selected, with its path, one sentence saying it was kept and how much deleting it frees, and Show in file manager, Restore as a machine and Delete](disks-and-media.png)

| Section | Rows |
| --- | --- |
| **Virtual disks** | Each machine's system disk and data disks, and every kept disk: a machine folder whose definition was removed without its disk |
| **Discs and floppies** | The files in the library's `Media` folder, and the disc or floppy image each machine points at elsewhere, such as an ISO in your Downloads folder |
| **Trash** | Shown only while it holds a folder: each folder a removal before this version moved there. Nothing moves to Trash now |

Every row shows what the guest sees (a disk's capacity, a disc's length), the space the file really takes on this computer, which for a sparse image is far less, its format and engine, and the machines that use it. A disc with the file name and length of a pinned [catalog](CATALOG.md) image is said to be named like it. The page does not read a disc, so it never calls one verified: `boxcraft-cli download ID FOLDER` checks the contents. The pinned driver disc for Windows guests is listed as a driver disc. The line above the table adds up the disks, the Media folder and Trash when it holds anything, and what deleting everything deletable would free.

Select a row to see its full path and what can be done with it. **Show in file manager** opens its folder, **Go to** selects the machine that uses it, and **Choose for a machine** gives a disc to a machine as **Choose ISO…** does. A file outside the library is listed with whether it still exists and is never offered for deletion.

What the page deletes, each after a question that names what goes, how much it frees and that it cannot be undone:

- **Delete…** on a file removes it from the `Media` folder for good. It is off while any machine has the file as its disc or floppy, and while a running or suspended guest was started with it, and the reason is written beside it.
- **Delete…** on a kept disk deletes its whole folder for good, with the disk of any engine (QEMU, Apple Virtualization or Hyper-V), its snapshots, firmware variables, TPM state and logs, as `kept-disks --delete` does. The space is free at once: the row goes and the totals drop. It is off while the disk is in use or while the folder holds a file BoxCraft did not put there, and one short line beside it says which. The row under the table says in one sentence what the folder is and how much deleting it frees.
- **Restore as a machine…** on a kept disk asks for the machine name, filled in with the saved one, and makes the folder a machine again as `kept-disks --restore` does: see [disks a removed machine left behind](#disks-a-removed-machine-left-behind). A kept disk is listed under the name of the machine it belonged to, or its folder ID when it was kept before BoxCraft saved definitions.
- **Delete for good…** and **Empty Trash…** delete one Trash folder or all of them. These are the folders a removal before this version moved to BoxCraft Trash, so their space is not stranded.

A machine's own disks have no delete button here. Remove the machine and choose to delete its files, or remove a data disk in its Settings.

```sh
"$cli" media
"$cli" media remove old-installer.iso --confirm
"$cli" media empty-trash MACHINE_ID --confirm
"$cli" media empty-trash --confirm
```

`media` prints the same list as JSON: `kind`, `place` (`library` or `outside`), `path`, `exists`, `logical_bytes`, `disk_bytes`, `format`, `engine`, `used_by` with each machine's ID, name, state and role, `catalog`, `trashed` and `kept_because`, which is the reason a row cannot be deleted and is `null` for one that can. `media remove` takes a file name in the Media folder, never a path. Both deleting commands refuse without `--confirm`. `empty-trash` without an ID reports each folder it deleted and each it kept with the reason, and fails when it could delete none.

### What is checked before anything is deleted

- The listing reads file names, sizes and BoxCraft's own small records. It opens no disk image and no disc, enters no folder inside `Media`, follows no link, and stops after 2,048 entries of a folder with a note saying so.
- A link in `Media` or in Trash is listed as a link and never followed or deleted, so a link that points outside the library cannot make BoxCraft delete something there.
- A Trash folder is checked completely before its first file goes: it must be a real folder directly inside the library's machine folder, hold no link, nothing that belongs to another account or filesystem and no folder this account cannot change, hold at most 20,000 entries, belong to no machine that is in the library, and not be locked by another BoxCraft. One that fails is kept whole and named with the reason.
- The disk image and its identity file are deleted last. If deleting stops partway, for example on an I/O error, the message names where it stopped and what is left stays in the Trash folder.
- A folder a removal moved to Trash with a small `trashed.json` is listed with the machine's name and the time. One trashed before that shows its machine ID.
- A kept disk is checked as a removal checks it, below.

Not there yet: restoring a disk from Trash as a machine, a checksum check from the page, moving, renaming or compacting a disk, snapshot copies on Windows as rows of their own, and an MCP tool for the Media folder and Trash. For a disk of Apple's framework or Hyper-V the desktop keeps a machine's chosen ISO only while the window is open, so the CLI lists such an outside disc only while a QEMU guest runs with it or is suspended. A QEMU disk on Linux x86-64 or an Apple silicon Mac [keeps its disc](#keep-a-disc-in-the-optical-drive) and is listed with it. A disc given to an Apple-framework guest at start is not recorded and is not seen as in use.

## Remove a machine

**Remove…** asks what to do with the machine's files, and names its folder and the space it takes on this computer:

- **Keep its files** removes the definition only. The folder stays, with the disk and everything else, and is listed as a [kept disk](#disks-a-removed-machine-left-behind) that can become the machine again or be deleted later.
- **Delete its files…** asks once more, saying how much it frees and that it cannot be undone, and starts on **Back**. **Delete files** then removes the machine and deletes its whole folder, so the space is free at once: the disk of any engine BoxCraft manages on this computer (QEMU, Apple Virtualization or Hyper-V), data disks, snapshots, UEFI variables, TPM state, saved state, logs, session files and the saved definition. The status line says how much was freed, and a screen reader hears it. Attached or downloaded ISOs outside the folder are never deleted.

A machine with no disk offers **Remove machine** only. While another task runs on the machine, **Delete its files…** waits, and a line beside the choices says so.

On a running guest the same question offers **Power off and keep its files** and **Power off and delete its files…**. The files are deleted once the guest has stopped and released its disk. If the disk is still held 30 seconds after the guest stopped, the machine is not removed and the status line gives the reason; remove it again once it is off. The CLI does not power a guest off for `remove`: it refuses a running machine and changes nothing.

```sh
"$cli" remove "$id"                                # keep its files
"$cli" remove "$id" --delete-files --confirm       # delete them for good
```

`--delete-files` prints `bytes_freed`, and `disk` with `state` `deleted`, `kept` with the reason when deleting stopped after the definition was removed, or `no_folder`. `--trash-disk` is an older name for `--delete-files`: it still works, deletes as `--delete-files` does and says so on standard error. The MCP tool `remove_machine` takes `delete_files` and requires `confirm`.

What is checked before anything is deleted, with nothing changed when a check fails:

- The machine and any live session of it are powered off, also when the session gives no status, and no other BoxCraft or guest holds its disk. A suspended guest must be resumed and shut down, or its saved state discarded, first.
- The folder is the library's own private machine folder. Every entry in it is one BoxCraft puts there for that engine, and the refusal names any other file: move it elsewhere first. A link anywhere in the folder, a file with a second name elsewhere and a file of another account are refused, so nothing outside the folder is ever deleted. On Windows a `hyperv-background` record, which says a Hyper-V VM may still hold the disk, is refused until BoxCraft has removed that VM.
- The definition is saved in the folder and removed from the library first, so a deletion that stops later leaves a named kept disk, never a definition without its disk.
- The folder is then renamed to `<machine ID>.deleting` and emptied, the identity and definition files last. If deleting stops partway, for example on an I/O error, the message names where. What is left is listed as a **Partly deleted disk** in Disks and media and as `partly_deleted` in `kept-disks`, and deleting it again, from the page, with `kept-disks --delete` or with the MCP tool `delete_kept_disk`, finishes the job.

The Hyper-V path is covered by unit tests and has not been run on a Windows host.

### BoxCraft Trash

Before this version, removing a QEMU disk machine with its disk moved the folder to a `.trash` sibling, which freed nothing until Trash was emptied, and an Apple or Hyper-V disk could not go there at all. Nothing moves to Trash now. Folders already there are still listed under **Trash** in Disks and media, with their size, until they are deleted, and `media empty-trash` still deletes them.

### Disks a removed machine left behind

Removing only the definition keeps the machine's folder, so its disk goes on taking space and no longer appears in the machine list. BoxCraft says so when it happens: the desktop's status line and the CLI result name the folder and the space its files take on this computer.

```sh
"$cli" remove "$id"
"$cli" kept-disks
"$cli" kept-disks --restore "$id"
"$cli" kept-disks --restore "$id" --name "Lab again"
"$cli" kept-disks --delete "$id" --confirm
```

Before the definition goes, `remove` saves it in the folder as `definition.json`, without what belongs to this computer rather than to the guest: shared folders, port forwarding rules, the remote display, the render node and starting at login. `remove` prints the folder under `kept`, with `bytes_on_host`, or `"kept": null` for a machine that had no folder. `kept-disks` lists every machine folder of this library that no definition points to, with its ID, path, engine and size, and the `name`, `guest`, `cpus` and `memory_mib` of the saved definition, which are `null` for a folder kept before BoxCraft saved one. It only reads folder names, file sizes and that small file.

`--restore UUID` makes a kept folder a machine again, in place: it is registered with its own ID and nothing is copied, moved or changed on the disk, so the image and its firmware variables stay byte for byte as they were. The saved definition comes back, powered off and disconnected from the network as an import is; the capacity, architecture, firmware and Secure Boot setting come from the disk's own identity file. `--name NAME` renames it. A folder kept before BoxCraft saved definitions has no name, so `--name` is required there, and every setting other than the disk is a new machine's: check CPUs, memory and the guest label in Settings, and add its data disks again if it had any. A name already in the library, a folder a definition points to, a disk another program has open and a disk that no longer matches its identity file are refused, and nothing is registered. The result lists what was left off in `notes`. The desktop does the same from [Disks and media](#see-every-disk-and-disc), and an MCP session with `--allow-write` from `list_kept_disks` and `restore_kept_disk`. `--delete UUID --confirm` deletes one folder for good, whole, with the disk of any engine, under the [same checks](#remove-a-machine) as `remove --delete-files`, and prints `bytes_freed`. Without `--confirm` it says how much it would delete and changes nothing. `--trash` is an older name for `--delete`, says so on standard error and deletes too. The MCP tool `delete_kept_disk` does the same and requires `confirm`.

The desktop lists kept disks under **Virtual disks** in [Disks and media](#see-every-disk-and-disc), and restores or deletes one from there. A kept disk cannot yet be attached to a definition that already exists, and a disk in Trash is not restored.

The CLI uses the same checks: `boxcraft-cli remove ID` removes the definition only; `boxcraft-cli remove ID --delete-files --confirm` also deletes the folder. Running or uncertain sessions, links and unknown files are refused. A machine is also kept while a live ISO session of it runs, with or without a disk, and while that session gives no status: power it off first. A running disk guest is refused the same way before its disk is opened, and so are a change to its settings or shared folders, a clone and an export: settings are not saved for the next start, because a guest suspended later would resume with hardware its saved state does not match. On a Mac a live ISO that Apple's framework runs, which happens only when QEMU is not installed, leaves no session record, so removing its machine is not refused yet.


## Export a powered-off appliance

`boxcraft-cli export-appliance MACHINE_ID ./machine.ova` produces one descriptor-first [OVF 1.x appliance](https://www.dmtf.org/sites/default/files/standards/documents/DSP0243_1.1.0.pdf) with a stream-optimized VMDK, from a stopped machine with one QEMU disk: x86 with BIOS, x86-64 with BIOS or UEFI, or Arm64 with UEFI. A machine with data disks is refused. The exporter checks every visible disk sector and will not overwrite an existing file. With `import-appliance` on the other side this moves a machine between two BoxCraft libraries or computers.

For separate files, run `boxcraft-cli export-appliance MACHINE_ID ./machine-files --loose-ovf`. The destination must be a new directory; BoxCraft publishes it only after both private files, `appliance.ovf` and `disk.vmdk`, are complete. Keep them together and use `./machine-files/appliance.ovf` as the import path.

The command prints what the appliance holds under `carried` and what it leaves out under `not_carried`, and the desktop's export page shows the same sentences before anything is written.

| In the appliance | How it is written |
| --- | --- |
| Disk contents | One stream-optimized VMDK, compared with the source sector by sector |
| Name, processor count, memory | The OVF name and the standard hardware items |
| Firmware | For UEFI, the `firmware` = `efi` key of VMware's OVF `Config` extension, which is the convention other products read, and BoxCraft's own section. BIOS writes no key, which readers take as BIOS. |
| Architecture and guest label | BoxCraft's own section, `MachineSection` in the namespace `https://github.com/storytold/boxcraft/ovf/1`, marked `ovf:required="false"` so that other products skip it. OVF has no architecture field. An x86 machine also carries VirtualBox's `Other` or `Other_64` guest type as before. No guest type is written for Arm64. |
| A TPM that was left out | A line in BoxCraft's section, so the import can say so |

| Not in the appliance | What that means for the copy |
| --- | --- |
| The UEFI variables file | It belongs to the firmware build of the computer that made it, and other products do not read it, so it stays with the source machine. The copy gets new variables: the boot entries, the boot order and Secure Boot keys are gone, and its firmware finds only the fallback loader on the disk, `\EFI\BOOT\BOOTX64.EFI` or `BOOTAA64.EFI`. Windows and most Linux installers put one there. BoxCraft does not look for it. A guest that registered only its own boot entry will not start until its loader is copied there, and the export says this instead of promising a boot. |
| The Secure Boot setting | The copy has Secure Boot off. |
| TPM state | Never exported. See below. |
| Snapshots, network setting, port rules, shared folders, discs and floppies | The copy starts powered off and disconnected. |
| Every other hardware setting | Display adapter, disk controller, network card, sound, clock and the rest start at their defaults. The descriptor lists an IDE controller for an x86 machine and a SATA controller for an Arm64 one and no network card. BoxCraft chooses an imported machine's devices from its architecture and guest label, not from these items. |

This is a cold migration, not a complete backup. For one-file OVA exports, the compressed archive member must fit the standard ustar size limit. The appliance is unsigned and contains the source disk data: export it only to a trusted destination.

### Export a machine that has a TPM

TPM state is never written to an export. A machine with the TPM on is refused, with nothing written, unless you agree to leave the TPM behind: `--without-tpm` on `export-disk` and `export-appliance`, or the tick **Export without the TPM and its state** on the desktop's export page, which keeps **Export** off until it is set. The source machine keeps its TPM and its state. The copy arrives with the TPM off, and the appliance records that a TPM was left out, so `inspect` and the import say so.

What the guest sealed to its TPM cannot be opened by the copy. For Windows that is the BitLocker key of an encrypted drive, so the copy asks for the BitLocker recovery key at start unless BitLocker or device encryption was turned off first, and Windows Hello PINs and passkeys, which have to be set up again. Windows 11 checks for a TPM when it is installed, not at each start. Turning the TPM on for the copy gives it a new, empty TPM, never the old one.

### What was checked

**2026-12-21 · macOS 27 on Apple silicon, Homebrew QEMU 11.2, from the CLI.** Alpine 3.24.1 Arm64 was installed from its ISO to a UEFI disk on Apple's hypervisor with a marker file, powered off and exported as an OVA. `import-appliance` with no flags made an Arm64 UEFI machine with the same name, guest label, 2 processors and 1024 MiB in a second library, disconnected, and it booted from its new variables through `\EFI\BOOT\BOOTAA64.EFI` and showed the marker. The same disk exported as a VMDK and brought back with `import-disk --architecture aarch64 --firmware uefi` booted with the marker too, and the loose OVF folder imported. Alpine 3.24.1 x86-64 went the same way on a UEFI disk under software emulation: installed, exported as an OVA, imported with no flags and booted with its marker through `\EFI\BOOT\BOOTX64.EFI`. Homebrew's QEMU 11.2.0 names an x86 variables template it does not install, so that run pointed `BOXCRAFT_UEFI_VARS` at an empty variable store written for the test; without one this Mac creates no x86-64 UEFI disk. An empty Arm64 machine labelled Windows 11 with the TPM on was refused by both exports with nothing written, exported with `--without-tpm`, and imported with its label, 4 processors and 4096 MiB, the TPM off and a new variables file. Started, it had the NVMe disk and plain framebuffer of a Windows machine on the Arm board and no TPM device. The ignored engine test `an_arm64_uefi_machine_with_a_tpm_round_trips…` repeats the export and import.

**Not checked.** No Windows guest was exported or imported, so what an installed Windows does at its first start without its TPM is described from Microsoft's documentation of BitLocker and Windows Hello, not observed: only the settings path above ran. No guest that lacks the fallback loader was tried. VirtualBox and VMware have not read a UEFI or Arm64 appliance written this way, and the earlier [VirtualBox check](#virtualbox-compatibility-check) covers BIOS appliances only. Linux and Windows hosts ran the unit tests in CI only. The desktop pages were not opened on this run.

Before importing on an x86 VirtualBox host, review the configuration with [`VBoxManage import ./machine.ova --dry-run`](https://docs.oracle.com/en/virtualization/virtualbox/7.2/user/vboxmanage.html). BoxCraft's tests reimport both OVA and loose OVF and compare the disk sectors. They do not boot the guest in VirtualBox.

## VirtualBox compatibility check

**2026-12-20 · VirtualBox 7.2.24 on Windows 11, BoxCraft on Linux x86-64.** One 64 MiB image with a boot signature, three random regions and holes went through every path below. Each result compares all guest-visible sectors with the source. VBoxManage produced and consumed the VirtualBox side.

| Direction | Input | Result |
| --- | --- | --- |
| VirtualBox to BoxCraft | Dynamic and fixed VDI, dynamic and fixed VHD, sparse VMDK, stream-optimized VMDK | Imported, identical |
| VirtualBox to BoxCraft | OVA exported as OVF 1.0 and 2.0 | Imported, identical. VirtualBox ends the archive at its last member, without end-of-archive blocks. |
| VirtualBox to BoxCraft | Loose OVF 1.0 and 2.0 with a manifest | Imported, identical. The manifest is not verified. |
| VirtualBox to BoxCraft | Native machine folder with a `.vbox` file and one VDI | Imported, identical, with its CPU count and memory |
| VirtualBox to BoxCraft | Flat VMDK, split VMDK, legacy OVF 0.9 OVA | Refused with an explanation |
| BoxCraft to VirtualBox | Exported VDI, VHD and VMDK | Opened and converted by VirtualBox, identical |
| BoxCraft to VirtualBox | OVA and loose OVF | Imported, identical, with CPU count and memory. No network adapter is created. |

At the time of these checks an appliance import took only its name from the descriptor. It now also reads the processor count, memory and firmware, which has not been repeated against VirtualBox's own appliances. Network settings are not read. A native VirtualBox machine keeps its CPU count and memory. Repeat this check after changing an importer or exporter and after a VirtualBox release.

**2026-12-21 · VirtualBox 7.2.24 and BoxCraft with QEMU 11.2, both on Windows 11.** VBoxManage made a dynamic VDI from the raw contents of an installed Alpine 3.25.1 disk (`convertfromraw`). `import-disk` copied it with every sector identical, and the copy booted under QEMU with its marker file. After a clean shutdown, `export-disk` wrote a VDI that VirtualBox read as a dynamic 4096 MB VDI, and `export-appliance` an OVA that VirtualBox imported as a BIOS machine with one disk. `clonemedium --format RAW` of each gave the same SHA-256 as the QCOW2 disk converted to raw. A machine VBoxManage created with 2 CPUs, 768 MiB and that VDI beside its `.vbox` file was imported with those settings and an identical disk. Neither machine was started in VirtualBox. The same host imported fixed and dynamic VHD, sparse and stream-optimized VMDK, a fixed VDI and a `.vmx` machine with Windows line endings, exported VHD, VMDK, OVA and loose OVF, and took its own OVA back, each with identical sectors by `qemu-img compare`. On macOS 27 the eight smoke scripts for these paths pass with Homebrew's QEMU 11.1.4, and a VDI exported from an installed Alpine disk booted after `import-disk`.
