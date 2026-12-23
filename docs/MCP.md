# BoxCraft MCP server

Use `boxcraft-cli mcp` to give a local MCP client read access to a BoxCraft library, and with grants the means to create a machine, install an operating system from an ISO and operate it. The server reads newline-delimited JSON-RPC from standard input and writes replies to standard output. It uses `craft-mcp-server` for protocol negotiation, schemas, argument validation and image results. There is no network listener.

## Connect a client

Build the CLI with `cargo build --locked -p boxcraft-cli`. A client that uses an `mcpServers` configuration can start the debug build with the following entry. Substitute absolute paths on your host. Omit `--library` and its value to use the desktop's default library. The two `--automation-…-root` folders are required: see [host files](#host-files-and-the-automation-roots).

```json
{
  "mcpServers": {
    "boxcraft": {
      "command": "/absolute/path/to/boxcraft/target/debug/boxcraft-cli",
      "args": [
        "--library", "/absolute/path/to/lab/library.json",
        "mcp",
        "--automation-read-root", "/absolute/path/to/installers",
        "--automation-write-root", "/absolute/path/to/downloads"
      ]
    }
  }
}
```

The parent process chooses the library and grants when it starts the server. By default the client can see all UUIDs in that library. Add `--machine UUID` after `mcp` to expose one guest. Both inventory interfaces filter out other machines. This scope applies to every guest operation, including screenshots, and disables machine creation. Host capabilities and the bundled catalog remain available. Use a separate library for experiments. Anyone who controls this server's input can exercise all enabled tools, so use a trusted client and review its approval settings. Closing standard input ends the server. Persistent guests keep running.

## Default tools

| Tool | Arguments | Result |
| --- | --- | --- |
| `host_capabilities` | None | Host OS, architecture, native backend and probe status |
| `list_bridges` | None | What a bridged disk guest can join on this host, each with why it cannot be used, if it cannot. Changes nothing on the host |
| `list_machines` | None | UUIDs, names, guest labels and disk presence |
| `get_machine` | `id` | Saved definition and disk metadata |
| `machine_status` | `id` | Persistent guest power and guided installation state |
| `machine_activity` | `id` | Live or paused VM state, vCPUs, configured RAM in bytes, network adapter (`nat` is true in any connected mode), optical media and cumulative system disk bytes read and written since launch |
| `list_snapshots` | `id` | The [snapshot tree](STORAGE.md#the-snapshot-tree) of a disk, running or off: `snapshots` and `automatic` with the names, `tree` with one object per snapshot (`name`, `parent`, `parent_known`, `taken`, `memory`, `automatic`, `depth`), `current` with the parent of the present disk state, and a `note` when parents are unknown. Empty for a definition without a disk. It writes nothing |
| `list_kept_disks` | None | Machine folders a removal kept, which no definition points to: folder UUID, host space, engine, and the saved definition's name, guest label, CPUs and memory (null for a folder kept before definitions were saved). No paths. A single-machine session sees only its own |
| `installer_catalog` | None | Bundled ISO catalog with URLs, sizes and digests. No downloads |
| `machine_log` | `id` | The troubleshooting log of a disk guest as lines, as `boxcraft-cli log` prints: start requests, start failures with the hypervisor's startup messages, stop requests and exits. Read it first when a start fails |
| `explain_settings` | `id` | Every setting with its label, value, a short explanation, where a person changes it and whether only a Linux host reads it, as `config --explain` prints |
| `guest_tools` | `id` | The guest packages BoxCraft's features rely on and the install commands for the machine's guest label, as `guest-tools` prints. Nothing is installed |
| `plan_installer` | `iso`, a path inside a read root | Suggested guest label, CPUs, memory, disk size, firmware and architecture for a local ISO, with where the suggestion came from and guidance, as `boxcraft-cli plan` prints. Nothing is created, mounted or started |

## Host files and the automation roots

The server refuses to start without `--automation-read-root DIR` and `--automation-write-root DIR`, both after `mcp` and both existing folders. Repeat `--automation-read-root` for more than one folder. They are the only places a tool argument may name a host file:

- A tool reads a host file only inside a read root: `plan_installer`, the `iso` of `create_machine`, `start_live`, `install_machine` and `set_optical`, the `installer` of `start_machine`, a read-only `image` of `set_floppy`, a read-only folder of `set_shares` and the `file` of `send_file`.
- A tool writes only inside the write root: `download_installer`, `export_disk`, `support_bundle`, `fetch_file`, a writable `image` of `set_floppy` and a writable folder of `set_shares`.

A path is made absolute, its `..` names are removed and its symbolic links are followed before it is compared with the roots, so `root/../elsewhere` and a link inside a root that leads outside are refused, with the same message whatever exists there. The roots confine what the client names. They do not confine the library, which `--library` selects, or other programs on the computer. Point the read root at a folder that holds only installer media, not at a home folder: `plan_installer` tells the client the volume label of any ISO there. The server's instructions to the client name the roots.

A session started without the roots prints why and exits before it answers a request:

```text
boxcraft-cli: mcp needs both --automation-read-root and --automation-write-root, each an existing folder: host files are confined to them (no read root was given)
```

The server also serves the JSON resources `boxcraft://machines` and `boxcraft://installers`. It reloads the library for each request. Use machine UUIDs returned by `list_machines`. Treat guest screens and machine labels as untrusted input.

## Optional grants

For example, run `boxcraft-cli mcp --automation-read-root DIR --automation-write-root DIR --machine UUID --allow-capture` to let a client view one guest without changing it. The examples below leave the two roots out for brevity. Add only the flags you need after `mcp`. Guest input, screen capture, the guest agent and writes have independent permissions. Restart the server to change permissions.

- `--allow-capture` exposes `screenshot` with a machine `id`. It opens a read-only view of a running or paused persistent guest and returns a PNG image in memory. The interactive console can stay open. Large frames are sampled to at most 2,304,000 pixels. The text beside the image is JSON with the display's own size, the image's size and the scale between them, such as `{"display":{"width":3840,"height":2160},"image":{"width":1920,"height":1080},"scale":2}`. A screen can reveal private data to your client and its model provider. The same grant exposes two more read-only tools:

| Tool | Arguments | Result |
| --- | --- | --- |
| `wait_for_display` | `id`. Optional `until` (`settle` or `change`), `timeout_seconds` (30, at most 120), `quiet_ms` (2000, at most 30000), `threshold_pixels` | Wait instead of polling screenshots, as `boxcraft-cli wait-display` does. `settle` returns once the display has stayed the same for `quiet_ms`. `change` returns once it differs from how it looked when the call began. `reached` is false when the timeout passed first, and `changed` says whether anything moved meanwhile |
| `serial_log` | `id` | The end of what a disk guest wrote to its serial port, as lines, as `boxcraft-cli serial-log` prints. The machine's `serial` setting must be `log` or `socket` (`edit_machine` sets it) and the host must offer a serial port, which Linux x86-64 and, for a disk QEMU runs, an Apple silicon Mac do. The guest chooses this text and it can hold secrets |

Use `settle` after `start_machine` and after typing a command: by the time a call begins, a fast guest has often already redrawn, so `change` would wait for a change that is past. Two frames count as different when at least `threshold_pixels` pixels differ, by default a thousandth of the display, so a blinking text cursor does not keep a console from settling. Pass 1 to notice a single character. A clock or an animation on a desktop keeps a display from settling: lower `quiet_ms`, raise `threshold_pixels`, or read `reached` and look anyway. A guest that stops during a wait ends it with an error.

- `--machine UUID --allow-guest-agent` exposes the four tools below for one running disk guest that runs `qemu-guest-agent`. `--allow-library-guest-agent` exposes them for every machine of the library, as `--allow-library-input` does for input. This is the strongest grant: `guest_exec` runs any program in the guest as the agent's user, usually root, and the file tools copy between the guest and the automation roots. Give it only for guests whose contents and network reach you would hand to the client. Without an agent in the guest each tool fails within a few seconds with the engine's text.

| Tool | Arguments | Effect |
| --- | --- | --- |
| `guest_info` | `id` | The guest's operating system, hostname and IP addresses, as `guest-info` prints |
| `guest_exec` | `id`, `command` (the program and each argument as separate texts), `as_agent_user` | Run one command, wait up to 60 seconds and return the exit code and up to 1 MiB of each output stream, as `guest-exec --as-agent-user` does. `"as_agent_user": true` is required as the acknowledgement that it runs as the agent's user. There is no shell unless the command is one |
| `send_file` | `id`, `file` inside a read root, `guest_path` | Copy one host file of up to 64 MiB to a new guest path, as `send-file` does |
| `fetch_file` | `id`, `guest_path`, `file` inside the write root | Copy one guest file of up to 64 MiB to a new host path, as `fetch-file` does. An existing host file is never replaced. Treat what a guest hands back as untrusted |
- `--machine UUID --allow-input` exposes the six tools below for one running guest only. `--allow-library-input` exposes them for every machine in the selected library instead, including machines the session creates, so a session that also has `--allow-write` and `--allow-capture` can build a machine, start it and operate it without a restart. That wider grant lets the client type and click in any running guest of the library: whatever those guests hold, are logged in to or can reach on the network is within the client's reach. Give it a library made for the purpose, and prefer `--machine UUID --allow-input` for a guest that already exists. With `--machine`, `--allow-library-input` covers that machine only. Each tool can select a destructive installer action or run a command in the guest, so require approval for input. Paused guests reject all but `serial_send`, whose text waits in the serial port until the guest runs. They reach a guest that runs in the background: a QEMU disk guest, or an Apple disk guest that `boxcraft-cli start` left running. A guest in the desktop's own console on a Mac or on Hyper-V has no control channel and is not reached.

| Tool | Arguments | Effect |
| --- | --- | --- |
| `send_key` | `id`, `key`. Optional `confirm` | Press one key, alone or with modifiers held. See [keys](#press-keys-in-a-guest) |
| `type_text` | `id`, `text` | Type text on a US keyboard |
| `serial_send` | `id`, `text`. Optional `enter` and `wait_ms` (1000, at most 10000) | Send text to the serial port of a disk guest whose `serial` is `socket`, as `boxcraft-cli serial-send` does: UTF-8 bytes, at most 4096, with a carriage return after them when `enter` is true. With `--allow-capture` too, `lines` holds what the guest wrote back within `wait_ms`. QEMU serves one client on the socket at a time, so the call is refused, with nothing sent, while another program or the desktop's serial terminal holds it |
| `click` | `id`, `x`, `y`. Optional `button` (`left`, `middle` or `right`) and `count` (1 to 3) | Press a pointer button at a display pixel. The left button once by default. `count` 2 is a double click |
| `drag` | `id`, `from_x`, `from_y`, `to_x`, `to_y` | Press the left button at one pixel, move to another through points between them and release there |
| `scroll` | `id`, `x`, `y`, `dy` | Turn the wheel over a pixel by `dy` notches, at most 30: down for a positive number and up for a negative one |

`type_text` types what a US keyboard can: printable ASCII, Tab and line breaks, up to 2,000 characters, and refuses the whole text when it holds anything else. A line break presses Enter. A guest set to another keyboard layout receives different characters for some keys. In a QEMU guest each character's key goes down and up in one step, at about 40 characters a second, so 2,000 characters take under a minute and the call returns once the last key is in. A call that fails part-way is an error that says how many characters were typed. On an Apple silicon Mac an Alpine 3.25 Arm64 guest took three 1,500-character commands in a row and one of 2,000 characters unchanged.

The pointer tools count pixels from the top left of the display at its own size, and refuse a position outside it before anything is pressed. `screenshot` samples a large frame down, so multiply a position read from its image by the `scale` it reports. A reply means the guest's pointer device took the events. Check the next screenshot to see the result. A horizontal wheel, a drag with another button and holding a button or key across calls are not offered.

- `--allow-write` exposes the twenty-two tools below for a library, or all but `create_machine`, `clone_machine` and `restore_kept_disk` for a single machine. This gives the client permission to change disks and control guests. A `confirm` field acknowledges data loss within a tool call. Anyone with the write grant can supply it. Require interactive client approval for destructive calls.

| Tool | Arguments | Effect |
| --- | --- | --- |
| `create_machine` | Required `name`. Optional `guest`, `cpus`, `memory_mib`, `disk_gib`, `architecture`, `firmware`, `network`, `bridge`, `notes`, `group`, `favorite`, `serial`, `iso` | Save a definition, with NAT networking unless `network` is `disconnected`, `host-only`, `internal` or `bridged`. `bridge` names what a bridged guest joins, from `list_bridges`. With `iso`, a path inside a read root, the definition starts from what `plan_installer` suggests for it and the other arguments override that, as `boxcraft-cli create --iso` does. The path is not saved. `cpus` above the host's CPU count and `memory_mib` above the host's memory are refused with that count or amount in the message. Disk allocation and boot are separate. A `warning` field says when the planned disk is larger than the free space of the library's volume |
| `edit_machine` | `id` and any of `name`, `guest`, `cpus`, `memory_mib`, `disk_gib`, `architecture`, `firmware`, `network`, `bridge`, `notes`, `group`, `favorite`, `serial` | Change only the supplied settings, as `boxcraft-cli edit` does. Hardware settings need the machine powered off, and a disk fixes its capacity, architecture and firmware. `notes`, `group` and `favorite` change while it runs. Other settings stay with the CLI and desktop |
| `clone_machine` | `id`, `name` | Make an independent, powered-off copy of a disk guest without its snapshots, as `clone` does |
| `resize_disk` | `id`, `gib` | Grow a powered-off managed disk, as `resize` does. It never shrinks and snapshots must be deleted first. The guest grows its own partition |
| `set_forwards` | `id`, `rules` | Replace the NAT port rules with a list of `protocol:host_port:guest_port` texts such as `tcp:2222:22`, as `forward --rule` does. An empty list clears them. A host that does not apply rules refuses new ones |
| `set_shares` | `id`, `folders`, each with `tag`, `path` and optional `writable` | Replace the host folders a disk guest may mount, as `share --folder` does. A folder must lie inside a read root, or inside the write root when `writable` is true. The result gives the mount command for the guest. An empty list clears them. A host that does not serve folders refuses new ones |
| `remove_machine` | `id`, `confirm`. Optional `delete_files` (`trash_disk` is an older name for it) | Forget a powered-off machine, as `remove` does. It requires `"confirm": true` in both forms. With `delete_files` its whole folder is deleted for good, as `remove --delete-files` does, and the result gives `disk` (`deleted`, `kept` with a `reason`, or `no_folder`) and `bytes_freed`. Refused, with nothing changed, while the machine runs or its folder holds a file BoxCraft did not put there. Without it the folder stays and `list_kept_disks` lists it |
| `delete_kept_disk` | `id` from `list_kept_disks`, `confirm` | Delete a kept machine folder for good, with the disk of any engine, as `kept-disks --delete` does, and give `bytes_freed`. Requires `"confirm": true`. Refused, with nothing deleted, while its disk is in use or the folder holds a file BoxCraft did not put there. Also finishes a deletion that stopped (`partly_deleted`) |
| `restore_kept_disk` | `id` from `list_kept_disks`. Optional `name` | Register a kept machine folder in place as a powered-off machine, disconnected from the network, with the definition saved there. Nothing is copied and the disk is not changed. `name` renames it and is required for a folder without a saved definition. A name in use is refused |
| `allocate_disk` | `id` | Allocate a new empty managed disk for a diskless definition |
| `start_machine` | `id`. Optional `installer` | Boot an existing managed disk with the saved network settings and no passthrough. With `installer`, a path inside a read root, boot that ISO once with the writable disk attached, as `boxcraft-cli start --installer` does. The guest keeps running in the background after the session ends. A `notice` in the result names something to fix in the guest, such as NAT whose gateway will not answer DNS on a Mac with a local DNS proxy |
| `start_live` | `id`, `iso` | Boot an ISO inside a read root in a machine with no disk and no network attached, as `boxcraft-cli live` does. The guest is a child of the server and ends when the MCP session ends. `reachable` says whether `screenshot`, input and `power` reach it: true for a QEMU guest, false on a host that shows a live guest only in its provider's own window |
| `download_installer` | `id` from `installer_catalog`. Optional `directory` inside the write root, which is the default | Download a catalog image and verify its size and SHA-256, as `boxcraft-cli download` does. A verified file already there is not downloaded again. The call answers within about 20 seconds with `"state":"ready"` and the `iso` path, or `"state":"running"` with `bytes` and `total_bytes`: call it again with the same arguments to follow it. Ending the session stops a running download and removes its partial file. To use the ISO in the same session, put the write root inside a read root or pass the same folder as both |
| `install_machine` | `id`, `iso` inside a read root, `user`, `hostname`, `password`, and the four consents `online`, `accept_license`, `unverified_media` and `no_virtio_drivers`, each `true` or `false`. Optional `edition` and `product_key` | [Guided setup](GUIDED-SETUP.md) onto a new disk, as `boxcraft-cli install` does and through the same engine call: a catalog image with a recipe, or stock English (United States) Windows 11 media. See [guided setup](#guided-setup) |
| `sync_time` | `id` | Set a running disk guest's clock from this computer's through qemu-guest-agent, as `sync-time` does. A guest without the agent is refused |
| `set_optical` | `id` and `iso` inside a read root, or `"clear": true` | Keep an ISO in the machine's optical drive on this computer, or empty it, as `optical --iso` and `--clear` do. A start from disk inserts it and still boots the disk. The path is not saved in the library |
| `set_floppy` | `id` and `image`, or `"clear": true`. Optional `writable` | Keep a raw floppy image in drive A:, or empty it, as `floppy` does. A read-only image lies in a read root and a writable one in the write root. A running guest with a floppy drive gets the change at once, which `changed_in_running_guest` reports |
| `add_data_disk` | `id`, `gib` | Add an empty data disk to a powered-off machine that has its system disk, as `data-disk --add` does |
| `remove_data_disk` | `id`, `disk`, `confirm` | Delete a data disk and its contents, as `data-disk --remove --confirm` does. `disk` is an ID from `get_machine`'s `data_disks`, and `"confirm": true` is required |
| `export_disk` | `id`, `file` inside the write root. Optional `without_tpm` | Write a powered-off machine's disk as a new VDI, VHD or VMDK image chosen by the extension, as `export-disk` does. The result lists what the image carries and leaves out |
| `support_bundle` | `file` inside the write root. Optional `id` | Write a redacted troubleshooting ZIP of the library, of one machine, or in a single-machine session of that machine, as `support-bundle` does. An existing file is never replaced and nothing is sent anywhere |
| `power` | `id`, `action` | Request `pause`, `resume` or `shutdown`. `resume` also sets the guest clock through qemu-guest-agent, as `power resume` does, and `time_sync` says `set` or why not. `suspend` [saves a running QEMU disk guest to disk](STORAGE.md#suspend-a-guest-to-disk) and stops it: `start_machine` resumes it and a confirmed `off` discards the saved state. Forced `off` and `reset` require `"confirm": true`. Poll `machine_status` for the result |
| `snapshot` | `id`, `name`, `action` | `create` a disk snapshot, which on a UEFI disk keeps its UEFI variables too. On a running BIOS guest on Linux x86-64 it includes memory and `restore` resumes from it. Both `restore` and `delete` require `"confirm": true` |

The engine enforces the same host, disk and VM checks as the CLI. A grant does not enable unsupported backends. Tool arguments cannot switch libraries, name a host path outside the automation roots, attach host devices or send key codes outside the key grammar. The only credentials a tool takes are the new account password and Windows product key of `install_machine`. Import, appliance export, disk encryption, the remote display and the settings `edit_machine` does not list are not offered and stay with the CLI and desktop. No tool reaches the guest agent without the guest-agent grant.

## Guided setup

`install_machine` runs the same engine call as `boxcraft-cli install`, so it chooses between a recipe and Windows media, checks the consents and decides on the VirtIO driver disc in the same way. The machine must have no disk yet, and the host must run guided setup: x86-64 recipes need a Linux x86-64 host, the [Arm64 recipes](GUIDED-SETUP.md#install-linux-on-an-apple-silicon-mac) an Apple silicon Mac with a QEMU disk, and Windows media needs Linux x86-64 or, for Windows 11 on Arm, an Apple silicon Mac. Elsewhere the call answers with the engine's reason.

- Each consent is a required argument, `true` or `false`, so the client answers it rather than inherits a default. Set one to `true` only after asking the user. `online` agrees that a recipe downloads packages from its distribution during setup. `accept_license` accepts the Microsoft Software License Terms, which Setup shows otherwise. `unverified_media` says the user compared the file's SHA-256 with Microsoft's. The first call with Windows media and `unverified_media` false is refused with that SHA-256 to show the user. `no_virtio_drivers` leaves the driver disc out of Windows on an Arm64 machine.
- A Windows-only answer for a recipe, or `no_virtio_drivers` for a machine that needs no driver, is refused by name.
- `password` is one line of at most 128 characters and `product_key` one line of at most 32. Neither appears in a result or an error, and the server writes no log. The password is still in the client's own transcript, so use a password made for the guest.
- The call checks and copies the installer before it answers, which can take minutes for a large image, and downloads the 837 MiB driver disc first in a development build that does not carry the drivers. It then answers with `state`, `install`, the recipe, `notes` (what Setup checks and what is fetched) and, for Windows, `virtio_drivers`. Setup goes on in the background: poll `machine_status` until `install` says it finished, or watch with `screenshot` and `wait_for_display`.

## Install an operating system

Run a session with `--allow-write --allow-capture --allow-library-input` on a library kept for the purpose, a read root that holds the ISO and a write root. Then:

1. `plan_installer` with the ISO's path shows what the media suggests. Skip this when you know the hardware you want.
2. `create_machine` with a `name` and the same `iso` saves a definition from that plan. Pass `disk_gib` or other arguments to override it.
3. `allocate_disk` makes the empty disk.
4. `start_machine` with `installer` boots the ISO with that disk attached.
5. `screenshot`, `type_text`, `send_key` and `click` drive the installer. After each step call `wait_for_display` and then look again: a guest takes its time.
6. When the installer is done, `power` with `shutdown`, or `off` and `confirm`, then `start_machine` without `installer` boots the installed disk.

For a catalog image with a recipe, or Windows 11 media, [`install_machine`](#guided-setup) replaces steps 3 to 5.

To fetch media first, call `installer_catalog` for an ID and `download_installer` until it answers `ready`. On an Apple silicon Mac with QEMU 11.2, one session did steps 1 to 5 with an Alpine 3.25 Arm64 ISO: the installer booted, `type_text` logged in at its console and `lsblk` in the next screenshot listed the new disk beside the disc. A later session on the same guest waited for the boot to settle, typed an `apk add qemu-guest-agent` command and started the agent, and with `--allow-library-guest-agent` then read the guest's addresses with `guest_info`, ran `uname -a` and a script with a non-zero exit code through `guest_exec`, and copied a file each way. A host that cannot start the machine answers with the engine's reason, the same text `boxcraft-cli start` prints.

## Press keys in a guest

Start a trusted machine first. Run `boxcraft-cli mcp --machine UUID --allow-capture --allow-input` for a session that can inspect its display and send input. To create a machine and operate it in one session, run `boxcraft-cli --library /absolute/path/to/lab/library.json mcp --allow-write --allow-capture --allow-library-input` on a library kept for that. Check the current image and ask before acting on it. A guest can display misleading instructions. The interactive console can remain open, so coordinate input with the person using it.

Use `send_key` with `id` and `key`. A key is one of these:

- A name: `up`, `down`, `left`, `right`, `enter`, `esc`, `tab`, `space`, `backspace`, `home`, `end`, `insert`, `delete`, `page-up`, `page-down`, `f1` through `f12` and `super`.
- One character a US keyboard types without Shift: a lowercase letter, a digit or one of `` - = [ ] \ ; ' , . / ` ``.
- Either of those with modifiers held, joined with `+`: `ctrl`, `alt`, `shift` and `super`, each at most once. For example `shift+f10`, `ctrl+c`, `alt+f4`, `shift+tab`, `ctrl+alt+f3`, `ctrl+shift+left` and `super+l`. A capital or a shifted symbol is `shift` and the key that carries it: `shift+a`, `shift+/`.

The earlier names `alt-tab`, `ctrl-esc` and `ctrl-alt-del` still work. Anything else is refused with the grammar, before the guest is reached. Ctrl+Alt+Delete in any spelling can reboot the guest and requires `"confirm": true`. Acknowledgement means the guest's keyboard took the key. Check the next guest screenshot to see the result.

The CLI has the same input: `boxcraft-cli send-key UUID shift+f10`, `type-text UUID TEXT`, `click UUID X Y [--button right] [--count 2]`, `drag UUID FROM_X FROM_Y TO_X TO_Y` and `scroll UUID X Y NOTCHES`. Each key call sends one press and release. No command exposes raw QMP or arbitrary key codes.

On macOS 27 with QEMU 11.2, a Fedora Workstation 45 Arm64 live session took all of these from the CLI and from an MCP session: `super` closed and opened the overview, a drag moved a window and moved another to the next workspace, `alt+f4` closed a window, a right click on the desktop opened its menu, a double click on a header bar maximized the window, the wheel moved a list down and back up, a middle click on a running app's dash icon opened a second window, `ctrl+f` and `shift+home` opened a search field and selected its text, and `ctrl+alt+f3` and `ctrl+alt+f2` switched to a text console and back. A paused guest refused each of them. An Apple background guest takes the same calls through its helper's key and pointer lines, which tests cover as text only: no gesture or combination has been exercised in such a guest.

## Try a read-only session

Run this from the repository root after building the CLI. Each request must fit on one line of at most 64 KiB. Batches are rejected. JSON results arrive as text content. Check both JSON-RPC errors and tool results with `isError` set.

```sh
mkdir -p /tmp/boxcraft-media
target/debug/boxcraft-cli mcp --automation-read-root /tmp/boxcraft-media --automation-write-root /tmp/boxcraft-media <<'JSON'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"example","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_machines","arguments":{}}}
JSON
```

## Test an isolated guest

Run [`scripts/smoke-mcp.py`](../scripts/smoke-mcp.py) on a Linux x86-64 KVM host with Cargo, GNU binutils, QEMU including `qemu-img` and `qemu-io`, Python 3 and Pillow. The opt-in test builds the CLI, checks that the server refuses to start without the automation roots and that media tools refuse a path outside them, edits, explains and removes a machine, waits for the fixture's display to settle and to change after a key, checks that the guest agent tools need their own grant, exercises the combinations of grants, sends a key under the library-wide input grant, creates a temporary library and disk, restores a snapshot and boots the original [BIOS fixture](../scripts/boot-disk-test.S). It checks live disk counters and the guest banner in a PNG, rejects input during pause, resumes the VM, verifies that F2 changes a cell from blue to green inside the BIOS guest, confirms power-off and removes the temporary files. It needs no downloaded guest image.
