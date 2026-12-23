# Guided OS setup

**The first persistent guest should reach a usable desktop or login prompt without making the user learn virtual hardware.** Treat this as a release requirement for the first supported installer, with the same priority as booting a VM. VMware Workstation Pro's assisted setup and VirtualBox's unattended install are the workflow references. BoxCraft calls it Guided setup.

## Available in the experiment

![An empty BoxCraft library on Linux offering New machine, Download an OS, Open appliance and Remote host](get-started.png)

Choose **New → Choose ISO**, use [Download ISO](CATALOG.md) or run `boxcraft-cli plan FILE.iso`. A local probe reads up to 16 volume descriptor sectors starting at sector 16, using the [ECMA-119 volume identifier layout](https://wiki.osdev.org/ISO_9660). A recognizable label has priority over the filename. The planner returns the evidence source, tentative architecture, proposed name, guest OS, CPU, memory and disk settings. Known profiles include Ubuntu, Fedora, Debian, Windows 10 and 11, Windows Server, FreeBSD, OpenBSD, FreeDOS, MS-DOS and several other Linux distributions. Every image in the download catalog is recognized at least by the filename it is saved under. Values are starting points. They do not assert vendor minimums, media authenticity or bootability.

Recognized media gets a compact hardware summary with **Customize hardware**. Changing the installer updates fields that still match the previous defaults. A user can start from a blank form or defer choosing media. Unknown images stay on the manual path. See the [Debian comparison](REFERENCE-AUDIT.md#interoperability-findings).

**Create machine** (or **Create only** when a start is available) saves settings and keeps the selected path in memory for this window only, or on Linux x86-64 and for a QEMU disk on an Apple silicon Mac [remembers it on this computer](STORAGE.md#keep-a-disc-in-the-optical-drive). With compatible media and an available host, **Create and Preview** on live-only hosts (or **Create and Start** on managed hosts) saves and boots a live ISO in one step. The live-only creation screen does not offer a virtual disk or network because neither is attached. Downloading or choosing media never starts it on its own. **Create and Install…** on supported managed hosts opens the existing disk review; it does not allocate a disk or start the installer until confirmed. **Start live ISO** opens the [guest console](CONSOLE.md) for trusted media. Check the [host, firmware and architecture combinations](HOSTS.md) before booting. A live session has no disk or network. On Linux x86-64, **Install OS** opens a second review step. Choose **Guided setup**, **Manual install** or **Blank disk**. Once a disk exists, **Start from disk** boots the disk and only inserts a remembered disc. See [storage and recovery](STORAGE.md).

For an existing powered-off machine, **Settings** lists its categories on the left: General, System, Display, Storage, Sound, Network, Serial port, Devices, Shared folders and Security. Name, guest label, CPU and memory can be changed without replacing the VM. An attached disk locks its architecture and firmware. On Linux x86-64, and for a QEMU disk on a Mac, its capacity can [grow](STORAGE.md#grow-a-disk) from Storage, never shrink. Persistent disk and network controls apply only to supported hosts; the live ISO path stays offline.

![BoxCraft proposing editable hardware for a verified Debian installer based on its ISO volume label](guided-setup.png)

![The General page of Machine settings on Linux, scrolled to group, notes, favorite and the three clipboard permissions](settings-general.png)

![The Hardware tab of Machine settings on Linux with CPU sockets, CPU model, nested virtualization, memory, the memory balloon and the TPM option](settings-hardware.png)

### Install Ubuntu Server unattended

1. Choose **Download ISO → Ubuntu Server 24.04.5 LTS**, **26.04.1 LTS** or **26.10** for amd64 or use a local copy of the same image. BoxCraft verifies the complete staged ISO against the pinned digest before allocating a disk. A name or volume label can suggest the workflow but cannot authorize it.
2. Use a Linux x86-64 KVM host, QEMU with VNC, SeaBIOS, qemu-img, xorriso, OpenSSL and writable private staging space under `/var/tmp` and `/dev/shm`. Allow about 5 GiB for installer staging in addition to guest storage. Choose x86-64, BIOS, at least two CPUs, 2048 MiB RAM and a new disk of at least 12 GiB.
3. Choose **Install OS → Guided setup**. Enter a new non-root account, hostname and a guest-specific password. Review the disk and network summary. **Install Ubuntu Server** prepares the installer and boots the guest without a virtual NIC or host devices.
4. Follow the console or detach and reconnect. The [Ubuntu autoinstall recipe](https://canonical-subiquity.readthedocs-hosted.com/en/latest/reference/autoinstall-reference.html) uses a separate NoCloud seed with a salted password hash. Host staging files are removed after launch. The guest may retain copies of installer data. The installer reports completion and powers off. A missing completion marker leaves the disk available for inspection.
5. Choose **Start from disk**, sign in, save a file and shut down cleanly. A second disk boot should keep the file. The installer cannot run unattended against an existing disk. Choose manual setup for other releases or firmware.

The review names the recipe it matched. Media without a recipe keeps **Guided setup** disabled and lists the exact images that have one. `boxcraft-cli install` and the [MCP tool](MCP.md) `install_machine` run the same guided setup through the same engine call.

![The Ubuntu Server guided installer asking for an account and showing the target disk, offline network and storage directory before installation](ubuntu-setup.png)

For a headless install, start with a new definition in a Bash shell. Keep the password out of the command line. Open the same library in the desktop to reconnect during installation or at login.

```bash
cli=target/debug/boxcraft-cli
iso=/path/to/ubuntu-24.04.5-live-server-amd64.iso
"$cli" create "Ubuntu lab" --iso "$iso" --cpus 2 --memory-mib 4096 --firmware bios
# Use the machine ID returned above.
id=REPLACE_WITH_MACHINE_UUID
read -r -s -p "New guest password " guest_password
printf '%s\n' "$guest_password" | "$cli" install "$id" "$iso" --user labuser --hostname lab --password-stdin
unset guest_password
"$cli" status "$id"
"$cli" activity "$id"
# After setup reports completion and the VM powers off
"$cli" start "$id"
```

### Install Ubuntu Desktop unattended

The same steps install **Ubuntu Desktop 24.04.5.1 LTS**, **26.04.1 LTS** or **26.10** for amd64 from **Download ISO**. They need x86-64, BIOS, two CPUs, 4096 MiB RAM and a new disk of at least 20 GiB. The desktop installer takes the same autoinstall seed disc as the server and shows its own progress window while it copies files. It installs the disc's default selection with no updates, extra drivers or codecs, because the guest has no network. The result starts at the graphical sign-in screen with the account you entered. NetworkManager handles a later switch to NAT, so the recipe writes no Netplan file.

### Install Debian unattended

The same steps install **Debian 13.8 netinst** for amd64 from **Download ISO**. It needs x86-64, BIOS, one CPU, 1024 MiB RAM and a new disk of at least 8 GiB. **Install Debian** boots the text installer with a [preseed file](https://www.debian.org/releases/trixie/amd64/apbs02.en.html) appended to its initrd, so no second disc is attached.

The netinst disc carries only the base system and the install runs with no network. The result is a console system with the account you entered in the sudo group, a locked root account, GRUB on the whole disk, the US keyboard, an English locale and UTC. No desktop, SSH server or standard task is installed. The recipe writes the Debian archive and security sources into the guest and enables DHCP on its first Ethernet adapter, so a later NAT boot can run `sudo apt update` and install more. The first boot with a network installs the [guest agent](#the-qemu-guest-agent) from that archive.

```bash
"$cli" create "Debian lab" --iso /path/to/debian-13.8.0-amd64-netinst.iso --firmware bios
printf '%s\n' "$guest_password" | "$cli" install "$id" /path/to/debian-13.8.0-amd64-netinst.iso --user labuser --hostname lab --password-stdin
```

### Install Alpine Linux unattended

The same steps install **Alpine Linux 3.25.1 Extended** for x86-64 from **Download ISO**. It needs x86-64, BIOS, one CPU, 1024 MiB RAM and a new disk of at least 2 GiB. **Install Alpine Linux** boots the disc's kernel with a second disc labelled `cidata`. Alpine's [tiny-cloud](https://gitlab.alpinelinux.org/alpine/cloud/tiny-cloud) finds it, creates the account from an `#alpine-config` document and runs [`setup-disk`](https://wiki.alpinelinux.org/wiki/Alpine_setup_scripts#setup-disk) in `sys` mode on `/dev/sda`.

The install runs with no network and takes about a minute. The result is a console system with the account you entered in the wheel group, `doas` that asks for its password, a locked root account, a swap partition, the US keyboard and UTC. The SSH server is switched off and tiny-cloud stays installed with its services disabled. The first Ethernet adapter uses DHCP, so a later NAT boot is online. The disc is the only package source during setup and is commented out afterwards. At the first boot with a network, the [guest agent job](#the-qemu-guest-agent) adds the Alpine main and community repositories of `dl-cdn.alpinelinux.org` and installs `qemu-guest-agent` from them.

![The console of an Alpine Linux guest during a guided install on Linux, with Guided install and Offline in the status line](guided-install.png)

The Alpine Standard images cannot be installed this way. Their disc carries no kernel or boot loader package, so `setup-disk` stops at `syslinux (no such package)` without a network. The 32-bit Extended image is not covered either, because every recipe needs an x86-64 machine.

```bash
"$cli" create "Alpine lab" --iso /path/to/alpine-extended-3.25.1-x86_64.iso --firmware bios
printf '%s\n' "$guest_password" | "$cli" install "$id" /path/to/alpine-extended-3.25.1-x86_64.iso --user labuser --hostname lab --password-stdin
```

### Install openSUSE Leap unattended

The same steps install the **openSUSE Leap 16.1** or **16.0 offline installer** for x86-64 from **Download ISO**. Both need x86-64, BIOS, two CPUs and a new disk of at least 20 GiB, with 4096 MiB RAM for 16.1 and 2048 MiB for 16.0. **Install openSUSE Leap** boots the Agama installer with an [Agama profile](https://agama-project.github.io/docs/user/reference/profile) on a second disc labelled `OEMDRV`, which the installer reads before it asks anything.

The offline disc carries its own package repository and the install runs with no network. The result is the default Leap selection as a console system with SELinux, Btrfs with snapshots and swap on the whole disk, the account you entered in the wheel group so `sudo` asks for its own password, and a locked root account. The recipe writes a NetworkManager connection that gives any Ethernet adapter DHCP, so a later NAT boot can run `sudo zypper refresh` and install more.

The smaller Leap network installers, the Tumbleweed Live images and the other Tumbleweed installers have no recipe. The network installers carry no packages, a Live image has no unattended installer, and a Tumbleweed snapshot leaves the download servers within days, so a pin on one cannot be fetched again.

```bash
"$cli" create "Leap lab" --iso /path/to/Leap-16.1-offline-installer-x86_64-Build60.2.install.iso --cpus 2 --memory-mib 4096 --disk-gib 20 --firmware bios
printf '%s\n' "$guest_password" | "$cli" install "$id" /path/to/Leap-16.1-offline-installer-x86_64-Build60.2.install.iso --user labuser --hostname lab --password-stdin
```

### Install Fedora Server, Rocky Linux or AlmaLinux unattended

The same steps install **Fedora Server 45** (the DVD image), **Rocky Linux 10.3 Minimal** or **AlmaLinux 10.3 Minimal (x86-64-v3)** for amd64 from **Download ISO**. Each needs x86-64, BIOS, one CPU, 2048 MiB RAM and a new disk of at least 8 GiB. Rocky Linux 10 and AlmaLinux 10 also need a host CPU with x86-64-v3. The install button boots Anaconda in text mode with a [kickstart file](https://pykickstart.readthedocs.io/en/latest/kickstart-docs.html) appended to its initrd, so no second disc is attached.

These discs carry their own packages and the install runs with no network. Fedora gets the Fedora Server environment, including the Cockpit web console, and the [guest agent](#the-qemu-guest-agent) from the DVD. Rocky Linux and AlmaLinux get the minimal environment, and the guest agent at the first boot with a network. The account you entered is in the wheel group for sudo, root is locked, automatic partitioning takes the whole disk, and the keyboard is US, the locale English and the clock UTC. NetworkManager asks for DHCP once the machine has a NAT adapter, and the distribution's own repositories are already configured.

The Fedora Workstation Live, Fedora Silverblue and Rocky Linux and AlmaLinux Boot images have no recipe. The Boot images carry no packages and must download them, which an offline install cannot do. The Workstation Live and Silverblue installers were not tested with a kickstart file. Choose manual install for them.

```bash
"$cli" create "Rocky lab" --iso /path/to/Rocky-10.3-20261113.0-x86_64-minimal.iso --firmware bios --memory-mib 2048
printf '%s\n' "$guest_password" | "$cli" install "$id" /path/to/Rocky-10.3-20261113.0-x86_64-minimal.iso --user labuser --hostname lab --password-stdin
```

### Install Arch Linux from the network

Arch Linux has no offline installer: its ISO is a live system that downloads every package. This recipe is therefore marked **online**, and it is the only kind of guided setup that touches the network.

- The **Arch Linux 2026.12.01** ISO from **Download ISO** is verified against its pinned digest like the other recipes. The installed system is **not** pinned: packages come from `geo.mirror.pkgbuild.com` and are whatever that server offers on the day. pacman checks each package signature against the keyring on the verified ISO.
- For this install only, the guest gets one adapter on QEMU user-mode NAT with no port forwards, whatever the machine's saved network is. NAT is not a firewall: the installer can reach anything your account can, including host and LAN services. Saved forwards and the saved network setting apply again from the first disk boot.
- You must agree first. The review shows the notice and a **Download packages from geo.mirror.pkgbuild.com during setup** checkbox, and **Install Arch Linux** refuses until it is ticked. The CLI needs `--online`; without it `install` prints the notice and creates nothing.

It needs x86-64, BIOS, one CPU, 2048 MiB RAM, a new disk of at least 8 GiB and a working internet connection on the host. The live ISO's cloud-init runs a script from a NoCloud seed disc that follows the [installation guide](https://wiki.archlinux.org/title/Installation_guide): one ext4 partition on the whole disk, `pacstrap` of `base`, `linux`, `grub` and `sudo`, GRUB on the disk, your account in the wheel group with sudo, a locked root account, an English locale, UTC and DHCP on the first Ethernet adapter. No desktop, SSH server or firmware package is installed. If a step fails, the console says so and the guest stays on for inspection; power it off and the disk is kept.

```bash
"$cli" create "Arch lab" --iso /path/to/archlinux-2026.12.01-x86_64.iso --firmware bios --memory-mib 2048
printf '%s\n' "$guest_password" | "$cli" install "$id" /path/to/archlinux-2026.12.01-x86_64.iso --user labuser --hostname lab --password-stdin --online
```

### Install FreeBSD unattended

The same steps install **FreeBSD 15.2 disc1** or **FreeBSD 15.1 disc1** for amd64 from **Download ISO**. Each needs x86-64, BIOS, one CPU, 1024 MiB RAM and a new disk of at least 8 GiB. **Install FreeBSD** boots the disc with its own loader, because there is no Linux kernel to start directly. BoxCraft adds an [`/etc/installerconfig`](https://man.freebsd.org/cgi/man.cgi?query=bsdinstall&sektion=8#SCRIPTING) to its private copy of the disc, which makes bsdinstall run without questions. That file holds no account data. The username, hostname and password hash sit on a seed disc in memory, which the new system reads once at the end of setup.

The install uses the base system packages on the disc and no network. The result is a console system on one UFS partition with swap, the account you entered in the wheel group with `/bin/sh`, the US keyboard and UTC. The base system has no sudo, so root gets the same password and `su` works from the new account. No SSH server is enabled. DHCP is set for any adapter, so a later NAT boot gets an address. The installer restarts when it finishes, which stops the guest. If a step fails, the installer shows its log and waits. Power the guest off; the disk is kept. A username FreeBSD already uses for a system account, such as `www`, fails this way.

```bash
"$cli" create "FreeBSD lab" --iso /path/to/FreeBSD-15.2-RELEASE-amd64-disc1.iso --firmware bios
printf '%s\n' "$guest_password" | "$cli" install "$id" /path/to/FreeBSD-15.2-RELEASE-amd64-disc1.iso --user labuser --hostname lab --password-stdin
```

For each of the FreeBSD 15.2 and 15.1 recipes on Linux KVM, at its minimum hardware, we verified the unattended install to the completion marker and guest exit in under two minutes, no staging directory left in `/var/tmp` or `/dev/shm`, a disk-only boot to a login prompt, sign-in as the new account, `su` to root, a file kept across a cold restart, and after switching to NAT a DHCP lease and an HTTPS fetch. Interrupted installs and the desktop review were not exercised.

### Install Linux on an Apple silicon Mac

On an Apple silicon Mac with Homebrew's QEMU (`brew install qemu xorriso`), guided setup installs the Arm64 images of five of the systems above, natively on Apple's hypervisor:

| Recipe | Catalog image | Minimum | Answers |
| --- | --- | --- | --- |
| Debian 13.8 arm64 netinst | `debian-arm` | 1 CPU, 1024 MiB, 9 GiB | The [Debian](#install-debian-unattended) preseed in the initrd |
| Ubuntu Server 24.04.5 arm64 | `ubuntu-server-arm` | 2 CPUs, 2048 MiB, 12 GiB | The [Ubuntu Server](#install-ubuntu-server-unattended) seed disc |
| Ubuntu Server 26.04.1 arm64 | `ubuntu-server-2604-arm` | 2 CPUs, 2048 MiB, 12 GiB | The same |
| Ubuntu Desktop 26.04.1 arm64 | `ubuntu-2604-arm` | 2 CPUs, 4096 MiB, 20 GiB | The [Ubuntu Desktop](#install-ubuntu-desktop-unattended) seed disc |
| Ubuntu Desktop 24.04.5 arm64 | `ubuntu-arm` | 2 CPUs, 4096 MiB, 20 GiB | The same, online: see below |
| Fedora Server 45 aarch64 DVD | `fedora-server-arm` | 1 CPU, 2048 MiB, 8 GiB | The [kickstart](#install-fedora-server-rocky-linux-or-almalinux-unattended) in the initrd |

The machine is an Arm64 [QEMU disk machine](HOSTS.md#qemu-disk-machines-on-a-mac) with UEFI, the `virt` board and the devices it always has there: a VirtIO disk, the installer and the seed disc on a VirtIO SCSI controller, VirtIO graphics and, after setup, a VirtIO network adapter. `plan` and the New page propose Arm64, UEFI and the image's usual hardware, and say that guided setup can install it. The disk is always a QEMU disk, whatever **Disk engine** would otherwise be picked; Apple Virtualization disks have no guided setup. A machine whose guest OS label starts with "Windows" is refused, because that label gives it the devices Windows has drivers for. As on Linux, QEMU starts the installer's own kernel and initrd from the disc directly, here through the UEFI firmware, with no network adapter unless the recipe is online. The answer files are the x86-64 recipes' with the Arm board's names in them: the disk is `/dev/vda`, the completion line goes to the board's serial port `/dev/ttyAMA0`, the Ubuntu Netplan file matches the `virtio_net` driver, and the Debian preseed also puts GRUB on the removable-media path of the EFI system partition. Each recipe's kernel command line adds `acpi=nospcr`: without it the kernel takes the serial port named in QEMU's firmware tables as its console, and the Debian installer was drawn there, into the install log, instead of on the screen.

**Ubuntu Desktop on Arm64.** Both desktop discs start the same way as the server: `/casper/vmlinuz` and `/casper/initrd` with `autoinstall`, and the desktop installer reads the [Ubuntu Desktop](#install-ubuntu-desktop-unattended) seed disc, writes no Netplan file and leaves NetworkManager to bring up the VirtIO adapter on NAT. They differ in where the installed system's kernel comes from:

- **26.04.1** installs offline. Its installed layer carries the kernel, as on a PC.
- **24.04.5** is an online recipe, like [Arch Linux](#install-arch-linux-from-the-network). On this disc only the live layer has a kernel: the layers it installs have none and its package pool has no kernel package. Offline, the installer stopped at "Unable to locate package linux-generic-hwe-24.04", reported "Setup stopped before completion was confirmed" and kept the disk. So the review shows the network notice and the **Download packages from ports.ubuntu.com during setup** box, `install` needs `--online`, and the guest has NAT during setup. The installer then takes the kernel and the day's updates from `ports.ubuntu.com`, which the BoxCraft pin does not cover.

Both leave the guest agent job of the [table below](#the-qemu-guest-agent), and the discs already install `spice-vdagent`. The desktop starts at the sign-in screen at 1280 × 800 on VirtIO graphics. While the 24.04.5 installer worked, its window stayed blank white; its progress was not drawn, and the install finished anyway.

The answer files are written to a private folder in the account's temporary directory, on disk, because a Mac has no memory-backed folder like `/dev/shm`, and removed once QEMU has opened them. The private copy of the installer disc is in `/var/tmp`, as on Linux.

An x86-64 image is refused on a Mac before anything is read, with the name of the Arm64 image of the same system where one has a recipe ("Use the Debian 13.8 arm64 netinst image instead."), and an Arm64 image is refused on Linux the same way. The other recipes have no Arm64 counterpart yet: Ubuntu Server and Desktop 26.10 for Arm64 have no recipe, the RHEL-family Arm64 images in the catalog are network installers, openSUSE Leap's offline installer is x86-64 only here, and Alpine's Arm64 Standard disc carries no kernel or boot loader package, like the x86-64 one.

```bash
iso=~/Downloads/debian-13.8.0-arm64-netinst.iso
id=$(boxcraft-cli create "Debian lab" --iso "$iso" | sed 's/.*"id":"\([^"]*\)".*/\1/')
printf '%s\n' "$guest_password" | boxcraft-cli install "$id" "$iso" --user labuser --hostname lab --password-stdin
```

**Observed on 2026-12-22.** Host: macOS 27.4 on an Apple M5 Max, Homebrew QEMU 11.2.0 on Apple's hypervisor with its edk2 `edk2-stable202608` firmware, xorriso 1.5.8. Each image was downloaded from the URL in the catalog and its SHA-256 matched the distribution's checksum file. In a scratch library, `create --iso` took `plan`'s settings (Arm64, UEFI, NAT; 2 CPUs and 2048 MiB for Debian, 4096 MiB for Ubuntu and Fedora), `install` with a synthetic account ran with nothing typed, `status` then said "Setup finished", no `boxcraft-setup-` folder was left in `/var/tmp` or the temporary directory, and `boxcraft-cli start` booted the disk alone on NAT.

| Recipe | Install | First start from disk on NAT |
| --- | --- | --- |
| Debian 13.8 arm64 netinst | 106 s | `guest-info` answered within 45 s with 10.0.2.15 and hostname and OS as entered. `sync-time` worked. `guest-exec` showed the account in `sudo`, root on `/dev/vda3`, `EFI/BOOT` and `EFI/debian` on the EFI system partition, the job gone and the system state `running`. `power shutdown` powered the guest off. |
| Ubuntu Server 26.04.1 arm64 | 4.5 minutes | `guest-info` answered within 30 s with 10.0.2.15. `sync-time` and `guest-exec` worked, the job was gone, the Netplan file matched `virtio_net`, and `qemu-guest-agent` had come from `archive.ubuntu.com` (`resolute-updates/universe arm64`). It answered again after a shutdown and a second start, with the system state `running`. |
| Ubuntu Server 24.04.5 arm64 | 2 minutes | `guest-info` answered within 20 s with 10.0.2.15. `sync-time` and `guest-exec` worked, and a little later the job was gone and the system state `running`. The sources and the agent package came from `ports.ubuntu.com`. |
| Ubuntu Desktop 26.04.1 arm64 | 5 minutes, offline | The GNOME sign-in screen at 1280 × 800 with the account. `guest-info` answered with 10.0.2.15 and the hostname, and `sync-time` worked. `guest-exec` showed the account in `sudo`, root on `/dev/vda2`, kernel 7.0.0-30 from the disc, `qemu-guest-agent` from `archive.ubuntu.com` (`resolute-updates/universe arm64`), `spice-vdagent` 0.23.0 installed, the job gone and the system state `running`. `power shutdown` powered it off. |
| Ubuntu Desktop 24.04.5 arm64 | 8 minutes, online with `--online` | The same sign-in screen at 1280 × 800, and the password signed in to the GNOME desktop and its welcome window. `guest-info` answered within 20 s of the start with 10.0.2.15, and `sync-time` worked. `guest-exec` showed the account in `sudo`, root on `/dev/vda2`, kernel 7.0.0-56 and `qemu-guest-agent` from `ports.ubuntu.com` (`noble-updates/universe arm64`), `spice-vdagent` 0.22.1 installed, the job gone and the system state `running`. An earlier offline attempt with the same answers stopped in the installer at "Unable to locate package linux-generic-hwe-24.04"; `status` said "Setup stopped before completion was confirmed. The disk was kept." Without `--online`, `install` refused before anything started and named the server. |
| Fedora Server 45 aarch64 DVD | 3 minutes | `guest-info` answered within 20 s with 10.0.2.15. `sync-time` worked and `guest-exec` showed the account in `wheel`, root on LVM and `EFI/BOOT` and `EFI/fedora`. As on x86-64, SELinux keeps the agent's commands from querying systemd or running `rpm`. |

Two faults turned up on the way, both fixed in what these runs used, the second by reading the existing Fedora install log again: on Debian, without `acpi=nospcr`, the installer drew on the serial port and its completion line fell outside the part of the log BoxCraft reads, and on Fedora the board's firmware cleared the screen on the serial port without ending the line, so the completion line followed those control codes on the same line and was not recognized; BoxCraft now ignores control codes at the start of a line. The desktop's install review ran on the Mac with the two Ubuntu Desktop recipes only: the [offscreen walk](SCREENSHOTS.md#look-at-the-desktop-without-a-screen) chose each ISO under **New**, pressed **Create and Install…**, filled in the account, for 24.04.5 ticked the network box, which the review showed unticked under its notice, pressed **Install Ubuntu Desktop**, waited for **Start VM** and pressed it. Both reached the sign-in screen at 1280 × 800 in the console, with a NAT address and the clock set through the agent. No install was interrupted. Signing in with the password was tried on Ubuntu Desktop 24.04.5 only; on the others the account's groups were read through the agent.

### The QEMU guest agent

Every Linux and FreeBSD recipe gives the installed guest `qemu-guest-agent`, which `guest-info`, `sync-time`, `send-file`, `fetch-file`, `guest-exec` and a clean shutdown need. The review shows a **Guest agent** paragraph that says where the package comes from, `install` prints the same text before it starts, and its result has it as `guest_agent`.

| Recipe | Where the agent comes from |
| --- | --- |
| Fedora Server 45, x86-64 and aarch64 | The DVD. The kickstart adds the `qemu-guest-agent` package to the Fedora Server environment. |
| openSUSE Leap 16.1 and 16.0 | The offline disc. The Agama profile adds the package to the default selection. |
| Arch Linux | `geo.mirror.pkgbuild.com`, with the other packages during the online install. |
| Debian 13.8, amd64 and arm64 | `deb.debian.org`, at the first boot with a network. |
| Ubuntu Server and Ubuntu Desktop | `archive.ubuntu.com`, at the first boot with a network. So do Ubuntu Server and Desktop 26.04.1 for Arm64, whose installed sources name that server too. |
| Ubuntu Server and Desktop 24.04.5 for Arm64 | `ports.ubuntu.com`, at the first boot with a network: their installed sources name the ports archive. |
| Rocky Linux and AlmaLinux 10.3 minimal | The distribution's mirrors, at the first boot with a network. |
| Alpine Linux 3.25.1 Extended | `dl-cdn.alpinelinux.org`, at the first boot with a network. |
| FreeBSD 15.2 and 15.1 | `pkg.FreeBSD.org`, at the first boot with a network. |

The discs of the second group do not carry the package, which was checked by listing each pinned image. Their recipes leave a one-shot job in the new system instead, so the install itself stays offline:

- On the systemd distributions, `boxcraft-guest-agent.service` runs `/usr/local/sbin/boxcraft-guest-agent` after `network-online.target`. It waits up to a minute for a default route. Without one it exits and stays enabled, so a guest kept offline boots normally and tries again next time. With one it installs the package with `apt-get` or `dnf`, on Debian and Ubuntu with `util-linux-extra`, whose `hwclock` the agent needs to set the clock, restarts the agent, then disables and deletes itself. A failed download leaves the unit failed and still enabled, and the next boot tries again. The agent's own udev rule starts it at every later boot.
- On Alpine, an OpenRC service of the same name does the same after `net`. When `/etc/apk/repositories` has no network repository it first adds the 3.25 `main` and `community` repositories of `dl-cdn.alpinelinux.org`. It also loads `virtio_console` and adds it to `/etc/modules`, then adds `qemu-guest-agent` to the default runlevel.
- On FreeBSD, the rc.d script `boxcraft-guest-agent` runs after `NETWORKING`, installs the package with `pkg`, sets `qemu_guest_agent_enable` and loads `virtio_console`, which `/boot/loader.conf` also loads at every boot. The boot waits for the download, which `pkg` starts by fetching the whole package catalogue.

The package is whatever that archive has on the day, checked by the guest's package manager against the distribution's keys, not by BoxCraft. A machine whose guest agent channel is turned off still gets the package, and the agent starts once the channel is back. Ubuntu Desktop, on x86-64 and Arm64, is the only recipe with a desktop, and its discs already install `spice-vdagent`; no recipe adds it. The guest's `spice-vdagentd` starts when the machine has the clipboard port, which BoxCraft adds only to a machine that shares the clipboard. A QEMU disk on a Mac gets it too, so the Arm64 desktops share [clipboard text](CONSOLE.md#operating-the-embedded-console) once a direction is allowed: Ubuntu Desktop 26.04.1 arm64 did, both ways, in a GNOME Wayland session.

Rocky Linux and AlmaLinux configure their agent to answer only some requests, in `FILTER_RPC_ARGS` in `/etc/sysconfig/qemu-ga`. Guest information, the clock and shutdown work; file copies and guest commands are refused by the guest. The recipes keep that default. `boxcraft-cli guest-tools UUID` gives the two commands that lift it.

**Observed on 2026-12-22.** Guided setup runs these x86-64 recipes only on Linux x86-64, and this was checked on an Apple silicon Mac with Homebrew QEMU 11.2.0. So the answer files were made by the recipes' own staging code from the pinned images, whose SHA-256 matched, and each install ran under QEMU's emulator with the device layout guided setup uses: a q35 machine, the disk and the discs on its SATA ports, no network adapter and the completion line on the serial port. Each new disk belonged to a QEMU machine in a scratch library, labelled with the guest OS and set to NAT with the e1000 card, and `boxcraft-cli start` booted it from disk with nothing typed in the guest.

| Recipe | Install | First boot from disk on NAT |
| --- | --- | --- |
| Alpine Linux 3.25.1 Extended | Completion line, 145 s | `guest-info` answered with 10.0.2.15 within about 100 s. The job had added the two repositories and `virtio_console` and deleted itself, `qemu-guest-agent` was in the default runlevel, and `sync-time`, `send-file` and `guest-exec` worked. It answered again after a shutdown and a second start. |
| Debian 13.8 netinst | Completion line, 12 minutes | First booted Disconnected: the job was enabled, inactive and the system state `running`, not degraded. Then on NAT `guest-info` answered with 10.0.2.15, the job had disabled and deleted itself, and `send-file` and `fetch-file` worked. `sync-time` failed for want of `hwclock`; after `util-linux-extra` was installed it worked, so the job now installs that package too. A second install with the final job booted straight to NAT: `guest-info` answered within about 2 minutes, `sync-time` worked and the job was gone. |
| Ubuntu Server 24.04.5 | Completion line, 17 minutes | `guest-info` answered with 10.0.2.15 within about 4 minutes. The apt sources named `archive.ubuntu.com`, the job had deleted itself and the system state was `running`. `sync-time` was refused until `util-linux-extra` was installed and the agent restarted, which the job now does. A second install with the final job, 14 minutes, answered `guest-info` and `sync-time` within about 4 minutes of the first boot, with the job gone and the system state `running`. |
| Fedora Server 45 DVD | Completion line, 31 minutes | `guest-info` answered at once and listed 10.0.2.15 once DHCP had finished. `sync-time`, `send-file`, `fetch-file` and `guest-exec` worked; SELinux kept a guest command from querying systemd. |
| FreeBSD 15.2 disc1 | Completion line, 109 s | The first boot waited about 12 minutes for `pkg` to fetch and unpack the package catalogue under emulation, then installed and started the agent. `guest-info` answered with 10.0.2.15, the rc.d script and its `rc.conf` entry were gone, `virtio_console` was loaded and in `/boot/loader.conf`, and `send-file` and `guest-exec` worked. It answered again after a shutdown and a second start. `sync-time` fails: the agent sets the hardware clock with `/sbin/hwclock`, which FreeBSD does not have. |
| AlmaLinux 10.3 minimal | Completion line, 28 minutes | `guest-info` answered with 10.0.2.15, `sync-time` worked, the job had deleted itself, its files had SELinux labels and the system state was `running`. `send-file` was refused by the agent's filter until it was lifted as above; then `send-file`, `fetch-file` and `guest-exec` worked. |

These install times are under emulation and say nothing about KVM. Ubuntu Server 26.04.1 and 26.10, the three Ubuntu Desktop images, Rocky Linux, both openSUSE Leap images, Arch Linux and FreeBSD 15.1 were not installed with these changes. On AlmaLinux the job ran with `systemctl start` where it now restarts the agent. Neither the desktop review nor `install` itself ran, because both refuse these recipes on a Mac. The Arm64 recipes did run through `install` on a Mac, see [Install Linux on an Apple silicon Mac](#install-linux-on-an-apple-silicon-mac).

### Boot and networking checks

On Linux KVM, we verified a disk-only boot, non-root login, a saved marker after a cold restart and no installer or seed in the disk boot. The CLI reports a successful install only after the guest writes its completion marker and QEMU exits. Sign in to verify the account.

A [late command](https://canonical-subiquity.readthedocs-hosted.com/en/latest/reference/autoinstall-reference.html#late-commands) writes a [Netplan configuration](https://netplan.readthedocs.io/en/stable/netplan-yaml/) for the virtual e1000 adapter inside the new guest. DHCP is optional at boot. A [systemd unit condition](https://manpages.ubuntu.com/manpages/noble/man5/systemd.unit.5.html) skips the network wait when the guest has only loopback. Switching a powered-off VM from Disconnected to NAT then enables DHCP on the next boot. No host network settings change. Older guests retain their original configuration.

On 2026-12-20, on Linux KVM at each recipe's minimum hardware, [the opt-in test](../scripts/smoke-ubuntu.py) passed for Ubuntu Server 26.04.1 and 26.10: install to the completion marker and power-off, no seed left behind, and two disk boots with a sign-in as UID 1000 and a file kept between them. Ubuntu Desktop 24.04.5.1, 26.04.1 and 26.10 installed to the marker and power-off with no staging directory left in `/var/tmp` or `/dev/shm`, booted from disk alone to the sign-in screen and reached the desktop with the new account's password. For these five, NAT after install, `sudo`, a cold restart on the desktops and interrupted installs were not exercised.

For the Debian recipe on Linux KVM, at its minimum hardware, we verified the unattended install to the completion marker and power-off, no staging directory left in `/var/tmp` or `/dev/shm`, a disk-only boot to a login prompt, sign-in as the new account, `sudo`, a file kept across a cold restart, and after switching to NAT a DHCP lease and `apt-get update` against the Debian archive. Interrupted installs were not exercised.

For the Alpine recipe on Linux KVM, at its minimum hardware, we verified the unattended install to the completion marker and power-off, no staging directory left in `/var/tmp` or `/dev/shm`, a disk-only boot to a login prompt with no optical drive, sign-in as the new account, `doas` with the account password, a locked root account, no tiny-cloud state or answer file on the disk, a clean shutdown from the power button, a file kept across a cold restart, and after switching to NAT a DHCP lease, `setup-apkrepos -1` and `apk add` from the Alpine mirror. A by-hand run of the same answers against the Standard image stopped at the missing `syslinux` package. Interrupted installs were not exercised.

For both openSUSE Leap recipes on Linux KVM, at their minimum hardware, we verified the unattended install to the completion marker and power-off in about 13 minutes, no staging directory left in `/var/tmp` or `/dev/shm`, a disk-only boot to a login prompt, sign-in as the new account in the wheel group, `sudo` with its own password, a file kept across a cold restart, and after switching to NAT a DHCP lease and an HTTPS request to download.opensuse.org. On 16.0 we also saw the locked root account and a successful `zypper refresh`. Interrupted installs, the desktop review and UEFI were not exercised.

For the three kickstart recipes on Linux KVM on 2026-12-20, each at its minimum hardware, we verified the unattended install to the completion marker and power-off, no staging directory left in `/var/tmp` or `/dev/shm`, a disk-only boot to a login prompt with the chosen hostname, sign-in as the new account with UID 1000 in wheel, `sudo`, a locked root password, a file kept across a cold restart, and after switching to NAT a DHCP lease and `sudo dnf makecache` against the distribution's repositories. Each install took about 20 minutes on a busy host. Interrupted installs, a host without x86-64-v3, the AlmaLinux x86-64-v2 image and the full DVD images of Rocky Linux and AlmaLinux were not exercised.

For the Arch Linux recipe on Linux KVM, at its minimum hardware and with the machine saved as Disconnected, we verified that `install` without `--online` prints the notice and creates no disk; that with `--online` QEMU ran with one NAT adapter and no `hostfwd`; the unattended install to the completion marker and power-off in about four minutes; no staging directory left in `/var/tmp` or `/dev/shm`; no password or hash in the library or its logs; a disk boot with no adapter to a login prompt, sign-in as the new account, `sudo`, a locked root account and about 0.9 GiB used; and after switching to NAT a file kept across the cold restart, a DHCP lease and `pacman -Sy` against the mirror. The packages were those of 2026-12-20; a later install gets later ones, which nobody has tested. The desktop review was checked by eye, but the install was started from the CLI. A failed download and an interrupted install were not exercised.

### Repeat the full test

Run [the opt-in Ubuntu test](../scripts/smoke-ubuntu.py) with an Ubuntu Server ISO that has a recipe on a Linux x86-64 KVM host. It needs the tools above, Python 3 with Pillow, a writable `/var/tmp` and enough space for staging and the guest. Allow several minutes for the full install and two cold boots.

```sh
scripts/smoke-ubuntu.py /path/to/ubuntu-24.04.5-live-server-amd64.iso
```

The test creates a private library, a disposable disk and a random guest-only password. It verifies shutdown, the serial completion marker, seed removal and the absence of installation media at disk boot. It uses the guest console to sign in twice. The first login checks UID 1000 and writes a random file. The second checks that UID and file again. The test removes the guest after shutdown. It retains the test directory if it cannot confirm exit.

### Resource recommendations

Blank definitions and unknown media start with **1 vCPU, 2 GiB RAM and 30 GiB disk**, matching the [GNOME Boxes 50.2 fallback](https://github.com/GNOME/gnome-boxes/blob/47570fdb97e59a9ee65bcfbdeacb3df4c3cb4a38/src/os-database.vala#L22-L41). The [Boxes assistant](https://github.com/GNOME/gnome-boxes/blob/47570fdb97e59a9ee65bcfbdeacb3df4c3cb4a38/src/assistant/assistant.vala#L98-L118) prefers recommendations from OS metadata. BoxCraft uses its own editable profiles for known media. Ubuntu Server defaults to two CPUs, 4 GiB of RAM and a 30 GiB disk. Smaller disks are allowed, including the 8 GiB Alpine profile. The starting size is a proposed logical capacity. Existing definitions keep their values.

### macOS on an Apple silicon Mac

macOS is installed from Apple's restore image, not from a recipe: see [macOS guests](HOSTS.md#macos-guests-on-a-mac-with-apple-silicon). On macOS 27 and later, in the guest and on the Mac, its first boot can be set up unattended with an account (name, full name, password, optional automatic login and Remote Login) through Apple's framework, from `boxcraft-cli install-macos --user` or **Unattended setup** on the desktop's macOS install page. Setup Assistant would show Apple's licence, so unattended setup starts only with `--accept-license` or the page's licence box ticked by you. Without it, you answer Setup Assistant in the console. On 2026-12-22, with macOS 27.4 on an M5 Max, `install-macos --user tester --password-stdin --accept-license` installed macOS 27.3.1 (26C91) onto a 40 GiB disk in about 6 minutes and started the first boot, which went straight to the login window with the new account and no Setup Assistant; the password signed in to the desktop.

## Add a recipe

A recipe is one file in `crates/io/src/guided/` plus its name in one list. The shared code in `crates/io/src/guided.rs` verifies the image, extracts the kernel and initrd, hashes the password, owns the private directories and removes them. The engine, CLI and desktop pick the recipe from the image and need no change.

1. **Pin the image.** The ISO must be a row in `crates/io/src/images.rs` with its size and SHA-256. Add the row first if it is missing, following [the catalog notes](CATALOG.md).
2. **Copy `crates/io/src/guided/debian.rs`** (answers inside the initrd), `ubuntu.rs` or `alpine.rs` (answers on a second disc) or `freebsd.rs` (answers added to the disc, which boots itself) to `yourdistro.rs` and fill in `RECIPE`. For another Anaconda disc that carries its packages, copy `rocky.rs`; it shares the kickstart text in `kickstart.rs` and only names the image and the package environment:

   | Field | Meaning |
   | --- | --- |
   | `os`, `release` | Shown in the review, the install button, progress and errors. |
   | `image`, `sha256` | Catalog ID and the digest again. The second pin means a catalog refresh cannot move a recipe onto media nobody tested. |
   | `cpus`, `memory_mib`, `disk_gib` | Smallest hardware you actually installed on. The engine and the review refuse less. |
   | `kernel`, `initrd`, `append` | Paths inside the ISO and the kernel command line. End `append` with `---`. Leave all three empty for an installer that is not a Linux kernel: the guest then boots the disc with its own loader. |
   | `online` | `None` for every installer that can finish from its disc. `Some("server.name")` only when the distribution cannot install offline; see the rule below. |
   | `agent` | `Agent::Setup` when the answer file installs `qemu-guest-agent` from the disc (or, for an online recipe, from its server). `Agent::FirstBoot(server)` when the disc lacks it and the answer file leaves the first-boot job from `guided/agent.rs`, which downloads it from that server. The review shows `agent_notice()`. |
   | `stage` | Your function. It renders the answer file and returns what to attach. |

3. **Write `stage`.** It receives `Stage { dir, iso, initrd, account, hash, devices }`. `dir` is a private directory on `/dev/shm`, or in the account's temporary directory on a Mac; write nowhere else. `devices` names the disk, serial port and network driver of the recipe's machine. `hash` is a salted SHA-512 crypt of the password. Return `Staged { seed, initrd }`:
   - `seed_iso(dir, label, files)` builds a second disc, attached read-only as the second optical drive. Use it for NoCloud, Kickstart `OEMDRV` or AutoYaST media.
   - `initrd_with(stage, files)` returns a copy of the initrd with your files added at its root. Use it for preseed and similar.
   - `disc_with(stage, files)` adds files to `iso`, the private copy of the installer disc under `/var/tmp`, and keeps its boot records. Use it when the installer only looks for answers on its own disc. That copy is on disk, so put nothing secret in it: have the file read the account from a `seed_iso` disc, as `freebsd.rs` does.
4. **Keep the answer file inside the contract.** Install offline from the disc alone, with no mirror or update step. If the distribution has no installer that can do that, set `online` to the one server the answer file downloads from and name no other. The shared code then shows the notice, requires the user's agreement, and attaches NAT without port forwards for the install; the recipe gets nothing else. Say in this file that the result is not pinned. Partition only the disk `Stage::devices` names (`/dev/sda` on a PC, `/dev/vda` on the Arm board). Create the account from `account.user` and `hash`; never write the plain password when the installer accepts a hash. Finish by writing the line `BOXCRAFT_INSTALLED` to the first serial port (`guided::MARKER`; `/dev/ttyS0` on a PC, `/dev/ttyAMA0` on the Arm board) and powering off. That line plus the QEMU exit is how completion is detected; a reboot would also stop the guest, without the line. An installer that can only restart, like bsdinstall, may end that way after writing the line.
   A further release of an installer that takes the same answers is a few lines: see `ubuntu_2604.rs`, which calls `ubuntu::server(release, image, sha256)`. It still needs its own pin, registration and real install.

5. **Register it.** Add the file name to `recipes!(ubuntu, debian, yourdistro);` in `crates/io/src/guided.rs`.
6. **Test.** Add a unit test for the rendered answer text beside the recipe. The registry tests already check the pin, the architecture and that no two recipes share an image size. Then install on a real KVM guest with a scratch `--library` and synthetic credentials, boot from disk, sign in, and check that no `boxcraft-setup-*` directory remains in `/var/tmp` or `/dev/shm`. Record what you saw in this file and in [the feature matrix](FEATURES.md).

Limits of the current shape, to extend when a recipe needs them:

- An x86-64 recipe runs on a PC with BIOS on Linux, and an Arm64 one (`arch: Architecture::Aarch64`) on the `virt` board with UEFI on an Apple silicon Mac; the answer file gets the board's disk, serial port and adapter names from `Stage::devices`. x86-64 UEFI is not covered.
- `disc_with` can add files to the disc but not to an image inside it. OpenBSD reads `auto_install.conf` only from the RAM disk built into its `bsd.rd` kernel or over the network, so it has no recipe.
- Seed media is an ISO. A floppy needs a drive added in `managed::start`.
- A recipe guest runs with `-no-reboot`, so an installer that restarts midway stops there. `Setup { restarts: true }` in `crates/host/src/managed.rs` lets a disc-booted guest restart: the disc is tried once and later boots use the disk. `Recipe` cannot ask for that yet.
- All recipes ask for the same username, hostname and password, checked by `guided::validate`. Windows keeps its extra answers in `guided::windows::Answers`, with their own fields in the review and flags in the CLI.

## Windows 11 from unverified media

On Linux x86-64, **Guided setup** and `boxcraft-cli install` can install Windows 11 from stock 64-bit English (United States) Microsoft media. On an Apple silicon Mac, `boxcraft-cli install` does the same for Microsoft's Arm64 media on an Arm64 machine, see [Windows on Arm on a Mac](#windows-on-arm-on-a-mac). Windows is not a recipe, because its image has no pinned digest. It follows the media rule below instead. The code is `crates/io/src/guided/windows.rs` and `Manager::install_windows`.

![The Windows 11 guided setup review on Linux asking for an account, edition and product key, with the licence terms left unticked and the note that the file cannot be verified](windows-setup.png)

**What it does.** On KVM, with at least 2 CPUs, 4096 MiB and a new disk of 64 GiB or more, the guest boots the installer disc's own loader with a second read-only disc holding `autounattend.xml`. The machine is either BIOS, or UEFI with [Secure Boot](HOSTS.md#secure-boot) on and a [TPM 2.0 device](STORAGE.md#add-a-tpm): the next paragraph says what differs. The [answer file](https://learn.microsoft.com/en-us/windows-hardware/customize/desktop/unattend/) wipes disk 0 and installs there, on one NTFS partition for BIOS, or on Microsoft's UEFI layout of a 260 MiB EFI system partition, a 16 MiB reserved partition and NTFS for the rest. It sets the computer name, US English and UTC, and creates one local administrator from the name and password entered. That account signs in once automatically. Its first commands turn automatic sign-in off again, write `BOXCRAFT_INSTALLED` to COM1 and shut down. Completion is therefore detected the same way as for Linux, and the line only appears if the new account could sign in. The guest has no network adapter during setup.

**BIOS or UEFI.** Windows 11 Setup checks for UEFI, Secure Boot and TPM 2.0.

- On a **UEFI machine with Secure Boot on and the TPM added**, Setup runs those checks itself and passes them. The answer file contains no `LabConfig` value. The TPM is attached during setup, which no other guided install does. Either Secure Boot setting passes: with **Supported, not enforcing** the firmware has no keys enrolled and Windows afterwards reports Secure Boot as off.
- On a **BIOS machine** nothing can pass, so the answer file sets the Setup `LabConfig` values that skip the TPM and Secure Boot checks, and setup runs without the TPM. This is the fallback for a host without Secure Boot firmware or swtpm.
- An x86-64 UEFI machine without both is refused, with the requirements.
- An **Arm64 machine on a Mac** always has UEFI. With Secure Boot on, from an [Arm Secure Boot build](HOSTS.md#secure-boot-for-arm64-guests-on-a-mac) installed on the Mac, and the TPM, Setup runs every check itself and the answer file skips none. QEMU's own Arm build has no Secure Boot, so without such a build the answer file skips the Secure Boot check. It skips the TPM check too when the machine has no TPM.

The planner (`plan`, `create --iso` and the New machine page) proposes UEFI, Secure Boot and the TPM for 64-bit Windows 11 media when this computer has Secure Boot firmware and swtpm, with **Enforcing** when a variables file with enrolled keys is installed, and BIOS otherwise. Its guidance line says which and why. On an Apple silicon Mac it proposes a TPM for Arm64 media when QEMU can run that disk and swtpm is installed, and with it Secure Boot when an Arm Secure Boot build is installed, **Enforcing** when its variables file has keys enrolled. The line says so, or names `brew install swtpm` when swtpm is missing, and says that guided setup, from the desktop or `boxcraft-cli install`, can install the media, with the VirtIO drivers added, and whether Setup's Secure Boot check is skipped. For media that guided setup does not take on this computer, it names the kind it does take.

**The disc's key prompt.** Microsoft's UEFI disc loader shows "Press any key to boot from CD or DVD" for about five seconds and then gives up, after which the firmware tries the empty disk. BoxCraft answers it as part of the guided start: the firmware writes `BdsDxe: starting Boot… DVD-ROM`, or `… USB HARDDRIVE` for the Arm board's USB disc drive, to the serial port that already carries the completion line, and when that line appears BoxCraft sends Enter through QEMU's monitor three times, one second apart. The first lands in the prompt and the Windows loader ignores the rest. It does this for the first start only: after Setup's restarts the firmware starts the disk's own Windows Boot Manager entry. If the firmware line does not appear within 90 seconds, setup is stopped and the reason is reported, and the new empty disk is kept. On BIOS the disc starts without a key.

**The same prompt in a manual install.** A manual installer start, from **Manual install**, `boxcraft-cli start UUID --installer` or automation, answers the prompt the same way when the machine starts with UEFI and the disc's volume label and boot catalog say it is Microsoft's 64-bit media, in any language. `start` returns once the key is sent, a few seconds after the guest starts. The firmware line is read from a serial log: a machine whose serial port is off gets the [capped `serial.log`](STORAGE.md#where-the-files-live) for that start, which then also holds whatever Setup writes to the port, and a machine set to Log file keeps its own. A machine whose serial port is a socket is not answered, because only one client can read it, and neither is any other disc or a Windows host. If the firmware line does not appear within 90 seconds the guest is left running, the start reports that the prompt was not answered, and you can restart the guest and press a key yourself. The key is sent once per start, so Setup's restarts go on to the disk. Windows 11 build 26300.9457 Arm64 media on an Arm64 machine on an Apple silicon Mac showed Setup's **Select language settings** page 90 seconds after `start`. x86-64 media on Linux was not run with this change.

**What it never answers for the user.**

- Edition: written only when typed, as the image name Setup shows (`Windows 11 Pro`). Otherwise Setup shows its **Select Image** list in the console. BoxCraft cannot list editions because it does not read the UDF file system on the disc.
- Product key: written only when typed. No generic or placeholder key is ever embedded. With none, the file carries an empty key element, which is the answer file's form of **I don't have a product key**: Setup goes on and Windows is installed without a key and is not activated. BoxCraft never activates Windows.
- Licence terms: accepted in the file only when the user accepted them. Otherwise Setup shows them in the console and waits.

**What the review tells the user.** Which of the cases above applies: that Setup runs its own checks and BoxCraft presses a key at the disc's prompt, that the machine starts with BIOS and the file tells Setup to skip its TPM 2.0 and Secure Boot checks, or on an Arm64 machine which of the two checks is skipped. Windows Setup accepts no password hash, so the answer disc holds the password itself. It lives in a private `/dev/shm` directory that is removed once QEMU has opened it. A Mac has no such memory-backed folder: there the disc is written to a private folder in the account's temporary directory, on disk, and removed the same way, and the review says so. The desktop review shows this text beside the fields, and the CLI prints it before it starts.

**Media rule.** Microsoft's download links expire and differ by edition and language, so a Windows image cannot be pinned the way catalog images are, and BoxCraft never calls one verified. `windows::media` reads the volume label and boot catalog and refuses anything that is not stock 64-bit `EN-US` media, x64 (`X64FRE`) with a BIOS boot entry or Arm64 (`A64FRE`) with a UEFI one, because the answer file fits nothing else. Media for the other architecture than the machine's is refused by name. The UEFI case also needs the disc's UEFI boot entry, which stock media has beside the BIOS one. That is evidence of fit, not of authenticity. The label does not tell Windows 11 from Windows 10, and only Windows 11 has been installed. `windows::prepare` then refuses unless the caller passes the user's explicit confirmation of an unverified file. The desktop review shows the file's SHA-256 with a button that opens Microsoft's download page, where the published values are, and takes the confirmation as its own checkbox, which appears only once the digest is on screen. Leaving guided setup clears that checkbox and the licence acceptance. The CLI refuses without `--unverified-media` and prints the SHA-256 in that refusal. A label or filename never selects this path on its own, and it never matches a pinned recipe.

```sh
printf '%s\n' "$PASSWORD" | boxcraft-cli install UUID Win11_English_x64.iso --user tester --hostname lab \
  --password-stdin --edition "Windows 11 Pro" --accept-license --unverified-media
```

`--product-key-stdin` reads a key from a second line of the pipe. `--accept-license` is your own acceptance of the Microsoft terms. The machine's own settings select the case: create it with `--firmware uefi --secure-boot capable --tpm true`, or with `--firmware bios`.

**Observed on 2026-12-20.** Media: Windows 11 build 26300.9457, `CCCOMA_X64FRE_EN-US_DV9`, whose SHA-256 matched the value on Microsoft's download page. Host: QEMU 11.1.1 with KVM, shared with many other jobs. Edition `Windows 11 Pro`, no product key, licence accepted, synthetic account.

1. The opt-in engine test, with 2 CPUs, 4096 MiB and 64 GiB. Setup found the answer file on the second optical drive and skipped its language pages, then stopped at **Product key** although the edition was named. After one click on **I don't have a product key** the rest ran alone: the `LabConfig` values were honoured, the named edition was installed, first-run setup finished with no network, the COM1 line arrived and the guest powered off. It took 51 minutes. The test passed, but only with that click.
2. With the empty key element, `boxcraft-cli install` ran with no input at all and finished in 30 minutes, using 18 GiB on the host. No staging directory was left in `/dev/shm` or `/var/tmp`. The first start from disk, with no disc attached, signed the account in without asking for the password: automatic sign-in ran once more than asked. The second start showed the lock screen, the typed password signed in, and the desktop appeared at 1024 × 768.
3. The desktop review, with 4 CPUs, 8192 MiB and 80 GiB and an answer file that turns automatic sign-in off again. It started once the SHA-256 was on screen and the confirmation ticked, ran with no input and finished in 17 minutes. The first start from disk, with no disc attached, showed the lock screen. The typed password signed in and the desktop appeared.
4. The opt-in engine test again, with the final answer file: it passed with no input in 16 minutes.

5. On 2026-12-21, UEFI with Secure Boot and the TPM, on a host whose only Secure Boot firmware is QEMU's own build with no keys enrolled (**Supported, not enforcing**). `create --iso` proposed UEFI, that setting and the TPM, and `boxcraft-cli install` with 4 CPUs, 8192 MiB and 64 GiB ran with no input: BoxCraft answered the disc's key prompt, Setup passed its own requirement check with no `LabConfig` value in the answer file, and the completion line arrived after 20 minutes, with 17.7 GiB used on the host. The first start from disk, with no disc attached, showed the lock screen and the typed password signed in. In an elevated PowerShell there, `Confirm-SecureBootUEFI` answered `False`, because no keys are enrolled, `Get-Tpm` showed `TpmPresent` and `TpmReady` true, `Win32_Tpm` reported specification version 2.0, and `$env:firmware_type` was `UEFI`. Turning Secure Boot off afterwards, which replaces the variables file, still started that Windows through its fallback loader. The opt-in engine test with `BOXCRAFT_WINDOWS_SECURE_BOOT=capable` then passed with no input in 19 minutes.

Not tried: **Enforcing**, because this host has no variables file with enrolled keys, the desktop review in the UEFI case, a typed product key, an empty edition or unticked licence in a guided run, Windows 10, Windows Server, other languages or builds, and activation. No x86-64 Windows guest was given a network.

### Windows on Arm on a Mac

On an Apple silicon Mac with Homebrew's QEMU, `boxcraft-cli install` runs the same answer-file install for Microsoft's Arm64 media on an Arm64 [QEMU disk machine](HOSTS.md#qemu-disk-machines-on-a-mac), and adds [the VirtIO drivers](#the-network-driver) Windows lacks from a disc made of the drivers the package carries, or downloaded first where it carries none. It needs `brew install xorriso`, and `brew install swtpm` for a machine with a TPM. The desktop offers it on the install review page of an Arm64 machine whose guest OS is Windows, when the ISO is Microsoft's English (United States) Arm64 image and the **Disk engine** is QEMU: the page shows the same notice as the CLI on the checks skipped and where the answer disc is written, the file's SHA-256 to compare, and the licence box, which is left unticked. The desktop does the same from its install review page: the driver disc is attached by itself, made from the drivers the package carries or downloaded with progress and a cancel button, and the page says which before **Install** is pressed. On 2026-12-22 a whole install also ran from the desktop: New → the Arm64 ISO → **Create and Install…** → account, edition, licence and SHA-256 → **Install Windows**, with the disc made from the bundle. Setup powered the guest off by itself, and **Start VM** then signed in with a working network.

```sh
id=$(boxcraft-cli create "Windows 11" --guest "Windows 11" --architecture aarch64 --firmware uefi \
  --cpus 4 --memory-mib 8192 --disk-gib 80 --network nat --tpm true | sed 's/.*"id":"\([^"]*\)".*/\1/')
printf '%s\n' "$PASSWORD" | boxcraft-cli install "$id" Windows11_Client_arm64_en-us.iso --user tester \
  --hostname lab --password-stdin --edition "Windows 11 Pro" --accept-license --unverified-media
```

What differs from the x86-64 install:

- **The machine.** The guest OS must be set to a name that starts with "Windows" (`--guest "Windows 11"`), because that is what gives the machine the devices Windows has drivers for: an NVMe disk, USB drives for the installer and the answer disc, and the plain framebuffer. Another label is refused with the requirements.
- **The checks.** With `--secure-boot enforcing` (or `capable`), which needs an [Arm Secure Boot build](HOSTS.md#secure-boot-for-arm64-guests-on-a-mac) on the Mac, Setup checks Secure Boot itself. QEMU's own Arm build has none, so on a machine with Secure Boot off the answer file sets `BypassSecureBootCheck`. With `--tpm true` the TPM is attached during setup and Setup checks it itself. Without, the file also sets `BypassTPMCheck`. `create --iso` picks both when this Mac has them. The answer file's components are `arm64`, with the same UEFI disk layout.
- **Completion goes through a VirtIO serial port.** Windows has no driver for the Arm board's serial port, so there is no COM1. With the driver disc, the machine gets a VirtIO serial port named `boxcraft.install` during setup, and the first sign-in writes the `BOXCRAFT_INSTALLED` line there before it shuts down, so `status` says "Setup finished". Without the disc (`--no-virtio-drivers`) the line never arrives: `status` says that the guest powered off and that completion is unconfirmed. Start from disk and sign in to check.
- **The answer disc is on disk, not in memory**, in a private folder of the account's temporary directory, until QEMU has opened it.
- **The VirtIO drivers come from a disc BoxCraft makes from its bundle, or downloads**, see the next section. With `--no-virtio-drivers` nothing is downloaded and Windows has no network afterwards.

#### The network driver

An Arm64 machine's network adapter is VirtIO, and Windows on Arm has no driver for it, nor for any other adapter QEMU offers, see [the host notes](HOSTS.md#qemu-disk-machines-on-a-mac). So guided setup on such a machine adds the driver as part of the install:

1. A BoxCraft package carries [the Windows 10 and 11 drivers from that disc](BUNDLED-SOFTWARE.md#the-virtio-drivers-for-windows). `install` checks each bundled file against the list built into BoxCraft and makes a small driver disc of them in a private temporary folder, and nothing is downloaded. Without the bundle (a development build, or a package built with `BOXCRAFT_NO_VIRTIO_WIN=1`), `install` prints what it is about to fetch and from where, then looks for `virtio-win-0.1.302.iso` in the library's Media folder, beside the library file. If the file is there, its size and SHA-256 are checked against [the pin](CATALOG.md#the-virtio-driver-disc-for-windows). If not, the disc (837 MiB) is downloaded there from the Fedora Project's server and checked the same way. A file of that name that does not match is left alone and the install stops before any disk exists.
2. The disc is attached read-only as a third USB disc drive, after the installer and the answer disc. Nothing boots from it.
3. The answer file's `specialize` pass, which runs in the installed Windows before any account exists, runs `pnputil /add-driver` on every driver folder's `w11\ARM64\*.inf` on the drive that holds `NetKVM\w11\ARM64\netkvm.inf`: network, VirtIO graphics (`viogpudo`), memory balloon, serial, entropy and the rest. Windows gives disc drives letters in an order nobody fixed, so the command tries D to Z.
4. Setup still runs with no network adapter and on the plain framebuffer, so its first-run pages have no network to ask about and no account to sign in to. The drivers wait in Windows' driver store.
5. A machine whose display is Automatic is set to VirtIO graphics (`--display virtio`) when Setup starts. Setup itself keeps the framebuffer. At the first start from disk Windows installs the network and graphics drivers on their devices by itself, and the screen can be set to sizes other than 800 × 600. A display chosen by name is kept.

6. The first sign-in installs the disc's QEMU guest agent as a service that starts with the next boot, so `guest-info`, `sync-time`, `guest-exec` and file copies work from the first start from disk. The disc has only an x64 build, which runs on Windows on Arm through its x64 emulation. Its installer fails there when it registers its VSS provider (error 1722, seen 2026-12-22), so the files are only extracted (`msiexec /a`) and the service is made with `sc create`, with the command line the installer would give it. BoxCraft never takes snapshots of a running guest through VSS, so nothing needs the provider.

`--no-virtio-drivers` skips all six steps. BoxCraft includes only the Windows 10 and 11 drivers from the disc; the [bundled software](BUNDLED-SOFTWARE.md#the-virtio-drivers-for-windows) page lists them and their licence. The driver folder is the disc's own for Windows 11, the only Windows installed this way.

**A guest that was installed without the disc** gets the driver afterwards with two commands on the Mac and one in Windows. `boxcraft-cli guest-tools UUID` prints all three for the machine.

```sh
boxcraft-cli download virtio-win ~/Downloads
boxcraft-cli start UUID --installer ~/Downloads/virtio-win-0.1.302.iso
```

The disc is not bootable, so the firmware goes on to the disk and Windows starts with the disc in a USB drive. Sign in, open **Command Prompt** with **Run as administrator**, and type:

```bat
cmd /c "for %d in (D E F G H I J K L M N O P Q R S T U V W X Y Z) do @if exist %d:\NetKVM\w11\ARM64\netkvm.inf for /d %f in (%d:\*) do @if exist %f\w11\ARM64\*.inf pnputil /add-driver %f\w11\ARM64\*.inf /install"
```

That adds every driver of the disc. After a shutdown, `boxcraft-cli edit UUID --display virtio` gives the guest VirtIO graphics, whose driver is then in Windows.

BoxCraft cannot type this for you unprompted or run it through a channel: a guest without a network driver has no agent that answers. `boxcraft-cli type-text` can type it into the prompt you opened.

**Observed on 2026-12-21.** Media: Windows 11 build 26300.9457, `CCCOMA_A64FRE_EN-US_DV9` (`Windows11_Client_arm64_en-us_26300_9457.iso`, SHA-256 `8992f2d2cfd2fa647e579e9eb31fc21f34da8333c29b6170fde17d2ed6623e9c`, which the owner of the test Mac supplied as Microsoft's stock image and which was not compared with a published value). Host: macOS 27.4 on an Apple M5 Max, Homebrew QEMU 11.2.0 on Apple's hypervisor, swtpm 0.10.2, xorriso 1.5.8. Machine as in the commands above: 4 CPUs, 8192 MiB, 80 GiB, TPM on. Edition `Windows 11 Pro`, no product key, licence accepted, account `user`.

1. `boxcraft-cli install` ran with no input. BoxCraft answered the disc's key prompt when the firmware named the USB drive, Setup found the answer file on the second USB drive, passed its requirement check with only `BypassSecureBootCheck` in the file, so it accepted the TPM, and copied Windows. After two restarts, each of which let the disc's prompt run out and went on to the disk's Windows Boot Manager, the guest powered off 23 minutes after the start, with 12.6 GiB used on the host. No completion line arrived and `status` said so. No answer folder was left in the temporary directory.
2. `start` from disk, with no disc attached, showed the lock screen within 75 seconds. The typed password signed in and the desktop appeared at 800 × 600, the plain framebuffer's size. `tpmtool getdeviceinformation` said TPM present, version 2.0, manufacturer IBM, initialized and ready for storage. `mode` listed no COM port. `ipconfig` listed no adapter. `power shutdown` powered the guest off through ACPI.
3. A password of 7 characters is refused by guided setup's own rule of 8 to 128, so the account was installed with an 8-character one and changed afterwards in Windows, through Ctrl+Alt+Del and **Change a password**. The next start signed in with the new one. Guided setup has since dropped its minimum length: any password of 1 to 128 printable ASCII characters is accepted, and its strength is your choice.

4. **With the driver disc**, later the same day, on a new machine made by the same commands in a scratch library. `install` printed the notice with the disc's name, size and address, downloaded `virtio-win-0.1.302.iso` into the library's Media folder in about half a minute, checked it and started QEMU with it as a third USB disc drive and with no network adapter. Setup ran with no input, so no first-run page waited for a network or an online account, and the guest powered off 26 minutes after the start, with 12.9 GiB used on the host. `start` from disk, with no disc attached and the machine on NAT, showed the lock screen within 75 seconds and the typed password signed in. In a Command Prompt there, `ipconfig` listed **Ethernet adapter Ethernet** with the address 10.0.2.15 and the gateway 10.0.2.2, `ping -n 2 10.0.2.2` got both replies, and `curl.exe` fetched `https://example.com` with status 200. `pnputil /enum-drivers /class Net` listed `netkvm.inf` as `oem0.inf` from Red Hat, Inc., version 100.103.104.30200, signed by Microsoft Windows Hardware Compatibility Publisher. Nobody typed anything in Windows before the network worked. A `curl.exe -I` to `www.microsoft.com` had not answered after about 40 seconds and was stopped; that was not looked into.
5. **Adding the driver afterwards**, on that guest. In an administrator Command Prompt, `pnputil /delete-driver oem0.inf /uninstall` removed the driver and `ipconfig` listed no adapter, as in a guest installed without the disc. After a shutdown, `download virtio-win` found the disc in the Media folder and checked it, and `start --installer` with it reached the lock screen from the disk. The command `guest-tools` prints, typed with `type-text` into an administrator Command Prompt, answered "Driver package installed on device: PCI\VEN_1AF4&DEV_1000", and `ipconfig` and `ping` then showed 10.0.2.15 and both replies again.
6. **Every driver and VirtIO graphics**, on 2026-12-22, on a guest installed with the network driver only. With the disc attached, the all-drivers command added each Windows 11 Arm64 driver of the disc ("Driver package added successfully" for each). After a shutdown and `edit --display virtio`, `start` showed the lock screen at 1280 × 800 instead of 800 × 600, the password signed in and the desktop and taskbar drew normally. The x64 guest agent installer from the same disc stopped with exit code 1603, its log naming error 1722 in `qga-vss.dll` registration, and no QEMU-GA service was left.

Not tried on a Mac: a machine without the TPM (`BypassTPMCheck`), a typed product key, an empty edition or unticked licence, other builds and languages, a full install with `--no-virtio-drivers`, a download that fails or is interrupted, a guest that never had the driver, the remote display, and anything in the desktop. The driver step is written for x86-64 answer files too, but no x86-64 machine has a VirtIO adapter, so the engine refuses the disc there and nothing was run.

**Windows 11's own checks in a manual install.** With no answer file, Setup on a BIOS guest without the TPM said the PC must support TPM 2.0 and Secure Boot. With **Add a TPM 2.0 device** it accepted the TPM on BIOS and on UEFI and said only that the PC must support Secure Boot. A UEFI machine with Secure Boot on and the TPM passes, as the guided run above did, also when no keys are enrolled and nothing is enforced. BoxCraft answers the disc's key prompt in a manual install on such a machine too.

**Repeat the engine test.**

```sh
BOXCRAFT_WINDOWS_ISO=/path/to/Win11_English_x64.iso BOXCRAFT_WINDOWS_ACCEPT_LICENSE=yes \
  BOXCRAFT_WINDOWS_EDITION="Windows 11 Pro" \
  cargo test -p boxcraft-engine --test it windows_installs -- --ignored --nocapture
```

Setting `BOXCRAFT_WINDOWS_ACCEPT_LICENSE` is your own acceptance of the Microsoft terms. `BOXCRAFT_WINDOWS_KEY` is optional. `BOXCRAFT_WINDOWS_SECURE_BOOT=capable` or `enforcing` runs the UEFI case with that Secure Boot setting and the TPM. Unset, the test runs the BIOS case. The test needs KVM, xorriso and about 70 GiB in `/var/tmp`, waits up to two hours, passes only if the completion line arrives and deletes its disk. To check sign-in, install with the CLI into a scratch `--library` instead, start from disk twice and type the password.

## Target workflow across guest families

| Step | What the user sees | Behavior to implement |
| --- | --- | --- |
| 1. Source | Choose a local ISO, physical drive, verified download, network install or install later. Drop an image on the manager to start. | Read locally without mounting. Report media type, OS family and release, architecture, edition choices, installer languages, boot modes and evidence. Offer correction on every detection. |
| 2. Method | Guided, manual or deferred, with a reason if guided setup is unavailable. | Match a versioned recipe against content, target architecture, backend, firmware and guest requirements. A filename alone must never authorize automation. |
| 3. Identity | Name, hostname, account, keyboard, region, language and time zone, prefilled where reasonable. | Ask once for supported values. Offer SSH public keys for server images. Prompt for password confirmation, Windows edition and an optional applicable product key only when required. Never infer license consent. |
| 4. Destination | Recommended CPU, memory, firmware, TPM, disk and network with one Advanced expander. | Show host headroom, eventual versus initial allocation, target path and which settings will change. Warn if another VM already owns the destination. A new private disk is the default. |
| 5. Review | A single summary of installation, privacy settings, networking and guest integration. Offer create-only or install now. | Revalidate source identity and permissions, free space, keys, drivers and required devices. No irreversible changes before confirmation. Existing disks require a separate explicit workflow. |
| 6. Install | Progress for preparation, guest setup, restarts, tools and completion. View console at any time. | Provision a fresh disk, attach temporary media, boot once, monitor real events and record restart-safe phase transitions. Surface unexpected prompts. No blind keystroke injection or invented progress. |
| 7. Finish | Guest at login, network status, tools status, optional clean snapshot. | Switch to disk boot, eject installation media, remove temporary inputs, verify login readiness and report degraded integration independently of OS success. |

**Happy path.** Select a supported Ubuntu Server image, accept recommended hardware, set a username and SSH public key, review and start. Return to find the guest at login. The installer asks no further questions. A reboot starts from the new disk. The user can close the manager during installation and reconnect to the same job.

### Recipe priorities

| Release gate | Family | Input and proof |
| --- | --- | --- |
| M1 first installed guest | Ubuntu Server LTS and Debian netinst, first tested amd64 releases | Use [Subiquity autoinstall and NoCloud](https://canonical-subiquity.readthedocs-hosted.com/en/latest/howto/autoinstall-quickstart.html) with a separate seed and a supported boot path. Verify a non-root account, disk boot, ejection and offline behavior. Do not assume desktop media accepts the same settings. |
| M2 desktop labs | Windows 11 and supported Windows Server editions | Use [Windows Setup answer files](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/update-windows-settings-and-scripts-create-your-own-answer-file-sxs?view=windows-11) generated via craft-xml. Select the reviewed image index, provision UEFI and vTPM and test setup, reboot and tools. Hand off interactive OOBE steps when required. |
| M2 Linux breadth | Fedora, RHEL-compatible systems, Ubuntu Desktop, Debian and openSUSE | Version-test [Kickstart](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/html/automatically_installing_rhel/adding-the-kickstart-file-to-a-uefi-http-or-pxe-installation-source), Subiquity, preseed and AutoYaST recipes separately. Keep manual installs available on unsupported releases. |
| M3 expansion | Other editions, ARM and custom images | Add a capability-tested recipe per family. Handle guest drivers and unattended tools independently. Version preset changes and keep a manual fallback. |

### Implementation contract

- Split the current suggestion into **media evidence**, **requested settings** and a **resolved installation plan**. The plan references a versioned recipe, the selected media fingerprint, hardware, temporary devices and secret handles. A recipe renderer accepts only validated fields and writes into a private per-run directory. Media content cannot supply commands, host paths or URLs to fetch.
- Use dedicated platform credential stores or short-lived secret handles. Avoid plaintext where the guest supports alternatives. Some installers require recoverable secrets on temporary media. Warn the user, restrict permissions and remove media and guest-side cached answers on completion, cancellation or recovery. Never persist secrets in JSON, process arguments, diagnostic bundles, snapshots, history or telemetry. Avoid unattended autologin by default.
- Report phases as prepared, provisioning, installing, awaiting input, rebooting, integrating, ready, cancelled or failed. Save durable IDs of resources the job owns. Reconnect by ID after restart. A retry must resume or explicitly roll back, never create a second disk accidentally.
- Give every desktop step a headless equivalent. Plan outputs are redacted. Starting installation requires explicit confirmation of a matching plan and dedicated secret input. Do not expose privileged actions through the read-only RPC server.

### Tests that gate promotion

1. A renamed ISO with a reliable product signature selects the correct recipe. A misleading filename, conflicting architecture, corrupt volume descriptor, UDF-only image or unknown edition never triggers automatic provisioning.
2. Changing the OS recalculates defaults while retaining explicit user edits. Switching to manual or deferred discards all pending secret handles. Editing a preset cannot change the user's original ISO.
3. Under low free space, duplicate destination, missing firmware, incompatible architecture or an unavailable backend, the plan explains the blocker before any allocation. No implicit emulation or fallback to an older security profile.
4. Interrupt each phase, reopen the manager, reconnect and resume or safely discard job-owned resources. Replacing the ISO after review requires review again. A failed tools install does not reinstall the OS.
5. Run end-to-end with owned test media, synthetic secrets and isolated networks. Confirm first disk boot, account, locale, tools, seed cleanup and absence of secrets from process arguments, logs, inventory and exported artifacts. Track user prompts, time to login and recovery failures per recipe.
