//! Closed schemas. Host paths are confined to the automation roots. Passthrough devices and disk passphrases
//! stay outside MCP. The only credentials taken are guided setup's new guest account password and Windows
//! product key, which no result repeats.
use craft_mcp_server::{Effect, object, string, tool};
use serde_json::{Value, json};

/// The settings `edit_machine` changes. `create_machine` takes the same ones.
pub(super) const EDITABLE: &[&str] = &[
    "name",
    "guest",
    "cpus",
    "memory_mib",
    "disk_gib",
    "firmware",
    "architecture",
    "network",
    "bridge",
    "notes",
    "group",
    "favorite",
    "serial",
    "disk_controller",
    "rng",
];

pub(super) fn definitions(allow_write: bool, allow_capture: bool, allow_input: bool, allow_agent: bool) -> Vec<Value> {
    let empty = || object(json!({}), &[]);
    let id = || string("Machine UUID from list_machines");
    let machine = || object(json!({"id":id()}), &["id"]);
    let read_path = |what: &str| string(&format!("{what}: a host path inside an automation read root"));
    let mut tools = vec![
        tool(
            "host_capabilities",
            "Host capabilities",
            "Probe the native virtualization backend without starting a VM.",
            empty(),
            Effect::ReadOnly,
        ),
        tool(
            "list_bridges",
            "List bridges",
            "List what a bridged disk guest can join on this host, each with the reason it cannot be used, if any. Changes nothing on the host.",
            empty(),
            Effect::ReadOnly,
        ),
        tool(
            "list_machines",
            "List machines",
            "List machine IDs, names, guest labels and disk presence in this library.",
            empty(),
            Effect::ReadOnly,
        ),
        tool(
            "get_machine",
            "Machine details",
            "Read a saved VM definition and managed disk metadata.",
            machine(),
            Effect::ReadOnly,
        ),
        tool(
            "machine_status",
            "Machine status",
            "Read the persistent VM power and guided setup state.",
            machine(),
            Effect::ReadOnly,
        ),
        tool(
            "machine_activity",
            "Machine activity",
            "Sample the running or paused VM. Guest CPU count, configured memory, installer presence, NAT adapter and system disk bytes since launch.",
            machine(),
            Effect::ReadOnly,
        ),
        tool(
            "list_snapshots",
            "List snapshots",
            "List the disk snapshots of a guest, running or off, as a tree with the snapshot the current state is based on.",
            machine(),
            Effect::ReadOnly,
        ),
        tool(
            "list_kept_disks",
            "List kept disks",
            "List the machine folders a removal kept, which no definition points to: the folder UUID, the space it takes, its engine, and the name, guest label, CPUs and memory of the definition saved with it, absent for a folder kept before definitions were saved. partly_deleted marks a folder whose deletion stopped, which deleting it again finishes.",
            empty(),
            Effect::ReadOnly,
        ),
        tool(
            "installer_catalog",
            "Installer catalog",
            "Read the bundled ISO catalog without downloading anything.",
            empty(),
            Effect::ReadOnly,
        ),
        tool(
            "plan_installer",
            "Plan from an installer",
            "Read a local ISO inside a read root and suggest a guest label, hardware, firmware and architecture for it, with guidance. Nothing is created, mounted or started. The suggestions are hints from the media's label and name.",
            object(json!({"iso":read_path("Installer ISO")}), &["iso"]),
            Effect::ReadOnly,
        ),
        tool(
            "machine_log",
            "Troubleshooting log",
            "Read a disk guest's troubleshooting log: start requests, start failures with the hypervisor's startup messages, stop requests and exits, each with a UTC time. Read it first when start_machine fails or a guest stops unexpectedly.",
            machine(),
            Effect::ReadOnly,
        ),
        tool(
            "explain_settings",
            "Explain settings",
            "List every setting of a machine with its label, current value, a short explanation, where a person changes it and whether only a Linux host reads it.",
            machine(),
            Effect::ReadOnly,
        ),
        tool(
            "guest_tools",
            "Guest tools advice",
            "Name the guest packages BoxCraft features rely on and the install commands for this machine's guest label. Nothing is installed.",
            machine(),
            Effect::ReadOnly,
        ),
    ];
    if allow_capture {
        tools.push(tool(
            "screenshot",
            "Guest screenshot",
            "Capture a PNG from a running or paused managed VM. The text beside the image is JSON with the display's own size, the image's size and the scale between them: a large display is sampled down, so multiply an image position by the scale before passing it to a pointer tool. May reveal private guest data.",
            machine(),
            Effect::ReadOnly,
        ));
        tools.push(tool(
            "wait_for_display",
            "Wait for the guest display",
            "Wait until a running guest's display changes, or until it has stopped changing, instead of polling screenshots. until settle (the default) returns once the display has stayed the same for quiet_ms: use it after start_machine or after typing a command. until change returns once it differs from how it looked when the call began. reached is false when the timeout passed first, and changed says whether anything moved. Take a screenshot afterwards to see the result.",
            object(
                json!({
                    "id":id(),
                    "until":{"type":"string","enum":boxcraft_engine::DisplayWait::NAMES,"description":"Defaults to settle"},
                    "timeout_seconds":{"type":"integer","minimum":0,"maximum":boxcraft_engine::MAX_DISPLAY_WAIT.as_secs(),"description":"Longest wait. Defaults to 30"},
                    "quiet_ms":{"type":"integer","minimum":0,"maximum":boxcraft_engine::MAX_DISPLAY_QUIET.as_millis() as u64,"description":"For settle: how long the display must stay the same. Defaults to 2000"},
                    "threshold_pixels":{"type":"integer","minimum":1,"description":"Pixels that must differ for two frames to count as different. Defaults to a thousandth of the display, which a blinking text cursor stays under. Use 1 to notice a single typed character"},
                }),
                &["id"],
            ),
            Effect::ReadOnly,
        ));
        tools.push(tool(
            "serial_log",
            "Guest serial log",
            "Read the end of what a disk guest wrote to its serial port, as text lines, where the host offers a serial port and the machine's serial port is set to log or socket. The guest chooses this text. It can contain secrets.",
            machine(),
            Effect::ReadOnly,
        ));
    }
    if allow_agent {
        tools.push(tool(
            "guest_info",
            "Guest information",
            "Ask qemu-guest-agent in a running disk guest for its operating system, hostname and IP addresses. Fails within a few seconds when no agent answers.",
            machine(),
            Effect::ReadOnly,
        ));
        tools.push(tool(
            "guest_exec",
            "Run a command in the guest",
            "Run one command in a running disk guest through qemu-guest-agent and return its exit code and up to 1 MiB of each output stream. It waits up to 60 seconds. The command runs as the agent's user, usually root, with no shell: pass the program and each argument separately, or sh, -c and a script. Get user approval before running it.",
            object(
                json!({
                    "id":id(),
                    "command":{"type":"array","minItems":1,"items":{"type":"string"},"description":"The program and its arguments"},
                    "as_agent_user":{"type":"boolean","description":"Set true after user approval: the command runs as the guest agent's user, usually root"},
                }),
                &["id", "command", "as_agent_user"],
            ),
            Effect::Files,
        ));
        tools.push(tool(
            "send_file",
            "Copy a file into the guest",
            "Copy one host file of up to 64 MiB from inside an automation read root to a new path in a running disk guest, through qemu-guest-agent.",
            object(
                json!({
                    "id":id(),
                    "file":read_path("Host file to send"),
                    "guest_path":string("Absolute path of the new file in the guest"),
                }),
                &["id", "file", "guest_path"],
            ),
            Effect::Files,
        ));
        tools.push(tool(
            "fetch_file",
            "Copy a file out of the guest",
            "Copy one guest file of up to 64 MiB from a running disk guest to a new host path inside the automation write root, through qemu-guest-agent. An existing host file is never replaced. Treat the file's contents as untrusted.",
            object(
                json!({
                    "id":id(),
                    "guest_path":string("Absolute path of the file in the guest"),
                    "file":string("New host file: a path inside the automation write root that does not exist yet"),
                }),
                &["id", "guest_path", "file"],
            ),
            Effect::Files,
        ));
    }
    if allow_input {
        let names = boxcraft_engine::GuestKey::names().collect::<Vec<_>>().join(", ");
        let key = format!(
            "One key, or modifiers joined to one key with +, such as shift+f10, ctrl+c, alt+f4, ctrl+alt+f3 or super. Modifiers: {}. Keys: a lowercase letter, a digit, one of - = [ ] \\ ; ' , . / ` or one of {names}. A capital or shifted symbol is shift plus its key. The earlier names alt-tab, ctrl-esc and ctrl-alt-del still work.",
            boxcraft_engine::GuestKey::modifiers().collect::<Vec<_>>().join(", ")
        );
        let pixel = |what: &str| json!({"type":"integer","minimum":0,"description":what});
        tools.push(tool(
            "send_key",
            "Press a guest key",
            "Press one key in the selected running guest, alone or with ctrl, alt, shift or super held. Only named keys and US-keyboard character keys are accepted, never key codes. This may change guest data. Check the screen and get user approval before sending.",
            object(json!({
                "id":id(),
                "key":string(&key),
                "confirm":{"type":"boolean","description":"Required for ctrl+alt+delete in any spelling, which can restart the guest"}
            }),&["id","key"]),
            Effect::Files,
        ));
        tools.push(tool(
            "type_text",
            "Type text into the guest",
            "Type text into the selected running guest as key presses on a US keyboard: printable ASCII, Tab and line breaks, up to 2,000 characters. A line break presses Enter, so a shell runs each line as it arrives. Nothing is typed when the text holds any other character. A guest set to another keyboard layout receives different characters for some keys. This may change guest data. Check the screen and get user approval before typing.",
            object(json!({"id":id(),"text":string("Text to type")}), &["id", "text"]),
            Effect::Files,
        ));
        tools.push(tool(
            "serial_send",
            "Type on the guest's serial port",
            "Send text to the serial port of the selected running disk guest whose serial port is set to socket, for a guest whose console is its serial port. The text goes out as UTF-8 bytes, at most 4096, with no keyboard layout: enter adds a carriage return, as a terminal's Enter key sends. QEMU serves one client on the socket at a time, so this is refused while another program or the desktop's serial terminal holds it. With the capture grant, lines holds what the guest wrote back within wait_ms. This may change guest data. Read serial_log and get user approval before sending.",
            object(
                json!({
                    "id":id(),
                    "text":string("Text to send"),
                    "enter":{"type":"boolean","description":"Press Enter after the text. Defaults to false"},
                    "wait_ms":{"type":"integer","minimum":0,"maximum":10000,"description":"How long to collect the guest's answer. Defaults to 1000"}
                }),
                &["id", "text"],
            ),
            Effect::Files,
        ));
        tools.push(tool(
            "click",
            "Click in the guest",
            "Click a pointer button at a pixel of the selected running guest's display, counted from the top left of the display at its own size. Take a screenshot first: its text gives the display size and the scale to multiply an image position by. The left button is pressed once unless button and count say otherwise: right opens a context menu, count 2 is a double click. This may change guest data. Check the screen and get user approval before clicking.",
            object(
                json!({
                    "id":id(),
                    "x":pixel("Display pixels from the left edge"),
                    "y":pixel("Display pixels from the top edge"),
                    "button":{"type":"string","enum":boxcraft_engine::PointerButton::NAMES,"description":"Defaults to left"},
                    "count":{"type":"integer","minimum":1,"maximum":3,"description":"Presses in quick succession. Defaults to 1"}
                }),
                &["id", "x", "y"],
            ),
            Effect::Files,
        ));
        tools.push(tool(
            "drag",
            "Drag in the guest",
            "Press the left pointer button at one pixel of the selected running guest's display, move to another and release there, as for moving a window, selecting text or dragging a slider. Positions count in display pixels as for click. This may change guest data. Check the screen and get user approval before dragging.",
            object(
                json!({
                    "id":id(),
                    "from_x":pixel("Where the button goes down, from the left edge"),
                    "from_y":pixel("Where the button goes down, from the top edge"),
                    "to_x":pixel("Where the button is released, from the left edge"),
                    "to_y":pixel("Where the button is released, from the top edge")
                }),
                &["id", "from_x", "from_y", "to_x", "to_y"],
            ),
            Effect::Files,
        ));
        tools.push(tool(
            "scroll",
            "Scroll in the guest",
            "Turn the pointer wheel over a pixel of the selected running guest's display. Positions count in display pixels as for click. A positive dy turns the wheel down, toward later content, and a negative dy turns it up, by up to 30 notches. A scroll can change a value under the pointer. Check the screen and get user approval before scrolling.",
            object(
                json!({
                    "id":id(),
                    "x":pixel("Display pixels from the left edge"),
                    "y":pixel("Display pixels from the top edge"),
                    "dy":{"type":"integer","minimum":-30,"maximum":30,"description":"Wheel notches: positive down, negative up, never 0"}
                }),
                &["id", "x", "y", "dy"],
            ),
            Effect::Files,
        ));
    }
    if allow_write {
        let settings = || {
            json!({
                "name":string("Unique VM name"),
                "guest":string("Guest OS label"),
                "cpus":{"type":"integer","minimum":1,"description":"Virtual CPUs, at most the number of CPUs the host has"},
                "memory_mib":{"type":"integer","minimum":4,"description":"Memory in MiB, at most what the host has"},
                "disk_gib":{"type":"integer","minimum":1,"description":"Size of the disk allocate_disk will make. Use resize_disk for a disk that exists"},
                "firmware":{"type":"string","enum":["auto","bios","uefi"]},
                "architecture":{"type":"string","enum":["native","x86","x86_64","aarch64"]},
                "network":{"type":"string","enum":boxcraft_engine::Network::ALL,"description":"Defaults to nat for a new machine. host-only reaches forwarded ports only, internal joins the library's other internal guests, bridged joins the LAN through bridge"},
                "bridge":string("What a bridged guest joins, by name from list_bridges: a host bridge or tap device on Linux, an External Hyper-V switch on Windows. Empty clears it"),
                "notes":string("Free-text description of up to 2000 characters. Empty clears it"),
                "group":string("Group heading the machine is listed under. Empty for none"),
                "favorite":{"type":"boolean","description":"Favorites are listed first in their group"},
                "serial":{"type":"string","enum":["off","log","socket"],"description":"Guest serial port of a QEMU disk guest, where the host offers one. log keeps the end of what the guest writes for serial_log"},
                "disk_controller":{"type":"string","enum":["sata","ide","virtio","nvme"],"description":"Where a 64-bit x86 QEMU disk guest finds its disks, from the next start: sata (the default), ide (the legacy PC, 1 data disk), virtio (VirtIO block) or nvme. VirtIO and NVMe need the guest's driver and keep the CD on SATA. 32-bit and Arm64 guests ignore it"},
                "rng":{"type":"boolean","description":"A VirtIO random number generator fed from the host, at PCI slot 4 of a QEMU disk guest, from the next start. On for a new machine"},
            })
        };
        let mut edit = settings();
        edit["id"] = id();
        let edit = object(edit, &["id"]);
        let mut create = settings();
        create["iso"] = read_path(
            "Installer ISO whose suggested hardware and guest label the definition starts from, as plan_installer reports them. Other arguments override the suggestions. The path is not saved",
        );
        let create = object(create, &["name"]);
        let clone = object(json!({"id":id(), "name":string("Unique name for the copy")}), &["id", "name"]);
        let resize = object(
            json!({"id":id(), "gib":{"type":"integer","minimum":1,"description":"New capacity in GiB, larger than the current one"}}),
            &["id", "gib"],
        );
        let forwards = object(
            json!({
                "id":id(),
                "rules":{"type":"array","maxItems":boxcraft_engine::Forward::MAX_RULES,"items":string("protocol:host_port:guest_port, such as tcp:2222:22. The host port is 1024 or higher"),"description":"The whole new list. Empty clears it"},
            }),
            &["id", "rules"],
        );
        let shares = object(
            json!({
                "id":id(),
                "folders":{
                    "type":"array",
                    "maxItems":boxcraft_engine::Share::MAX,
                    "description":"The whole new list. Empty clears it",
                    "items":object(json!({
                        "tag":string("Short name the guest mounts the folder by"),
                        "path":string("Existing host folder inside an automation read root, or inside the write root when writable"),
                        "writable":{"type":"boolean","description":"Let the guest write to the folder. Defaults to false"},
                    }), &["tag", "path"]),
                },
            }),
            &["id", "folders"],
        );
        let remove = object(
            json!({
                "id":id(),
                "delete_files":{"type":"boolean","description":"Also delete the machine's folder for good: its disk of any engine, snapshots, firmware variables, TPM state and logs. The result gives bytes_freed. Without it the folder stays and list_kept_disks lists it"},
                "trash_disk":{"type":"boolean","description":"Deprecated: the same as delete_files"},
                "confirm":{"type":"boolean", "description":"Set true only after user approval"},
            }),
            &["id", "confirm"],
        );
        let start = object(
            json!({
                "id":id(),
                "installer":read_path("Installer ISO to boot once with the writable disk attached"),
            }),
            &["id"],
        );
        let live = object(json!({"id":id(), "iso":read_path("ISO to boot")}), &["id", "iso"]);
        let download = object(
            json!({
                "id":string("Catalog ID from installer_catalog"),
                "directory":string("Folder inside an automation write root. Defaults to the first write root"),
            }),
            &["id"],
        );
        let consent = |what: &str| json!({"type":"boolean","description":what});
        let install = object(
            json!({
                "id":id(),
                "iso":read_path("Catalog image with a guided recipe, or stock English (United States) Windows 11 media"),
                "user":string("Account name to create in the guest"),
                "hostname":string("Guest hostname"),
                "password":{"type":"string","maxLength":128,"description":"Password of the new account, one line. It is never shown in a result"},
                "online":consent("Recipes that download packages from their distribution's servers during setup: set true only after the user agrees. Otherwise false"),
                "edition":string("Windows media: the edition as Setup names it, such as Windows 11 Pro. Without it Setup asks in the console"),
                "product_key":{"type":"string","maxLength":32,"description":"Windows media: product key. Without it Windows is installed without a key and is not activated. It is never shown in a result"},
                "accept_license":consent("Windows media: true only when the user accepts the Microsoft Software License Terms. Otherwise Setup shows them in the console"),
                "unverified_media":consent("Windows media: true only after the user compared the SHA-256 the first refusal reports with the value Microsoft publishes and trusts the file"),
                "no_virtio_drivers":consent("Windows on an Arm64 machine: true leaves the VirtIO driver disc out, so Windows has no network until its driver is added. Otherwise false"),
            }),
            &[
                "id",
                "iso",
                "user",
                "hostname",
                "password",
                "online",
                "accept_license",
                "unverified_media",
                "no_virtio_drivers",
            ],
        );
        let optical = object(
            json!({
                "id":id(),
                "iso":read_path("ISO to keep in the machine's optical drive"),
                "clear":{"type":"boolean","description":"Set true instead of iso to empty the drive"},
            }),
            &["id"],
        );
        let floppy = object(
            json!({
                "id":id(),
                "image":string("Raw floppy image of a standard size: a host path inside an automation read root, or inside the write root when writable"),
                "writable":{"type":"boolean","description":"Let the guest write to the image. Defaults to false"},
                "clear":{"type":"boolean","description":"Set true instead of image to empty the drive"},
            }),
            &["id"],
        );
        let add_disk = object(
            json!({"id":id(), "gib":{"type":"integer","minimum":1,"description":"Capacity in GiB"}}),
            &["id", "gib"],
        );
        let remove_disk = object(
            json!({
                "id":id(),
                "disk":string("Data disk ID from get_machine's data_disks"),
                "confirm":{"type":"boolean", "description":"Set true only after user approval: the disk and its contents are deleted"},
            }),
            &["id", "disk", "confirm"],
        );
        let export = object(
            json!({
                "id":id(),
                "file":string("New image file inside the automation write root. Its extension picks the format: .vdi, .vhd or .vmdk"),
                "without_tpm":{"type":"boolean","description":"Export a machine that has a TPM, leaving its TPM state behind. Defaults to false"},
            }),
            &["id", "file"],
        );
        let bundle = object(
            json!({
                "id":string("Machine UUID to include alone. Without it, the whole library, or the session's one machine"),
                "file":string("New ZIP file inside the automation write root"),
            }),
            &["file"],
        );
        let confirm =
            json!({"type":"boolean", "description":"Set true only after user approval of possible data loss"});
        let power = object(
            json!({
                "id":id(),
                "action":{"type":"string","enum":["pause","resume","shutdown","suspend","reset","off"]},
                "confirm":confirm,
            }),
            &["id", "action"],
        );
        let snapshot = object(
            json!({
                "id":id(),
                "action":{"type":"string","enum":["create","restore","delete"]},
                "name":string("Snapshot name"),
                "confirm":confirm,
            }),
            &["id", "action", "name"],
        );
        tools.extend([
            tool(
                "create_machine",
                "Create machine",
                "Save a definition, with NAT networking unless network says otherwise. With iso, start from the hardware and guest label suggested for that installer. No disk is allocated and no guest starts.",
                create,
                Effect::Files,
            ),
            tool(
                "edit_machine",
                "Edit machine",
                "Change only the supplied settings of a definition and keep the rest. Hardware settings need the machine powered off. Notes, group and favorite can change while it runs.",
                edit,
                Effect::Files,
            ),
            tool(
                "clone_machine",
                "Clone machine",
                "Make an independent, powered-off copy of a disk guest under a new name, without its snapshot history.",
                clone,
                Effect::Files,
            ),
            tool(
                "resize_disk",
                "Grow disk",
                "Grow a powered-off managed disk to a larger capacity in GiB. It never shrinks, and snapshots must be deleted first. The guest still has to grow its own partition and file system.",
                resize,
                Effect::Files,
            ),
            tool(
                "set_forwards",
                "Set port forwards",
                "Replace a powered-off machine's NAT port rules, which open a port on this computer that leads to a guest port. A host that cannot apply rules refuses new ones.",
                forwards,
                Effect::Files,
            ),
            tool(
                "set_shares",
                "Set shared folders",
                "Replace the host folders a powered-off disk guest may mount. Each folder must lie inside an automation root. The result gives the mount command to run in the guest. A host that cannot serve folders refuses new ones.",
                shares,
                Effect::Files,
            ),
            tool(
                "remove_machine",
                "Remove machine",
                "Forget a powered-off machine's definition. This cannot be undone and requires confirm. With delete_files its folder and disk are deleted for good and the space is free at once; refused, with nothing changed, while the machine runs or its folder holds a file BoxCraft did not put there. Otherwise its folder stays, listed by list_kept_disks.",
                remove,
                Effect::Files,
            ),
            tool(
                "restore_kept_disk",
                "Restore kept disk",
                "Make a kept machine folder from list_kept_disks a powered-off machine again in place, with its saved definition, disconnected from the network. Nothing is copied and the disk is not changed. name renames it and is required for a folder without a saved definition.",
                object(
                    json!({"id":string("Folder UUID from list_kept_disks"),"name":string("Unique VM name")}),
                    &["id"],
                ),
                Effect::Files,
            ),
            tool(
                "delete_kept_disk",
                "Delete kept disk",
                "Delete a kept machine folder from list_kept_disks for good, whole, with the disk of any engine in it, and give bytes_freed. This cannot be undone and requires confirm. Refused, with nothing deleted, while its disk is in use or the folder holds a file BoxCraft did not put there. Also finishes a deletion that stopped (partly_deleted).",
                object(
                    json!({"id":string("Folder UUID from list_kept_disks"),"confirm":{"type":"boolean","description":"Set true only after user approval"}}),
                    &["id", "confirm"],
                ),
                Effect::Files,
            ),
            tool(
                "allocate_disk",
                "Allocate disk",
                "Allocate a new empty private disk for a VM without an attached disk. engine: auto (default: QEMU where it can run the machine, else the host's own engine), qemu or native. A named engine that cannot run the machine is refused with the reason. The engine is fixed once the disk exists.",
                object(json!({"id":id(),"engine":{"type":"string","enum":["auto","qemu","native"]}}), &["id"]),
                Effect::Files,
            ),
            tool(
                "start_machine",
                "Start machine",
                "Boot the existing managed disk with its configured networking and no host devices. With installer, boot that ISO once with the disk attached, to install an operating system by hand through screenshot and the input tools. The guest keeps running in the background.",
                start,
                Effect::Files,
            ),
            tool(
                "install_machine",
                "Guided installation",
                "Install an operating system unattended onto a new disk of a machine that has none: a catalog image with a guided recipe (see installer_catalog), or stock English (United States) Windows 11 media, as boxcraft-cli install does. Each consent is an explicit argument: ask the user before setting one true. Unverified Windows media is refused first with its SHA-256 to show the user. The call checks and copies the installer first, which can take minutes. Then setup runs in the background: follow it with machine_status, whose install field says when it is finished. The result's notes say what the answer file skips and what is fetched.",
                install,
                Effect::Files,
            ),
            tool(
                "sync_time",
                "Set guest clock",
                "Set a running disk guest's clock from this computer's through qemu-guest-agent, for example after the host slept. A guest without the agent is refused. power resume does this by itself.",
                machine(),
                Effect::Files,
            ),
            tool(
                "set_optical",
                "Set optical disc",
                "Keep an ISO in a machine's optical drive on this computer, or empty it with clear. A start from disk inserts the disc and still boots the disk. The path is not saved in the library. Hosts that cannot keep a disc refuse.",
                optical,
                Effect::Files,
            ),
            tool(
                "set_floppy",
                "Set floppy image",
                "Keep a raw floppy image in drive A: on this computer, or empty it with clear. A running guest with a floppy drive gets the change at once. Hosts without floppy drives refuse.",
                floppy,
                Effect::Files,
            ),
            tool(
                "add_data_disk",
                "Add data disk",
                "Add a new empty data disk to a powered-off machine that has its system disk. The guest has to partition and format it.",
                add_disk,
                Effect::Files,
            ),
            tool(
                "remove_data_disk",
                "Delete data disk",
                "Detach a data disk from a powered-off machine and delete it with its contents. This cannot be undone and requires confirm.",
                remove_disk,
                Effect::Files,
            ),
            tool(
                "export_disk",
                "Export disk",
                "Write a copy of a powered-off machine's disk as a new VDI, VHD or VMDK image inside the automation write root. The result lists the settings the image carries and those it leaves out.",
                export,
                Effect::Files,
            ),
            tool(
                "support_bundle",
                "Write support bundle",
                "Write a redacted troubleshooting ZIP of the library or one machine to a new file inside the automation write root. Nothing is sent anywhere.",
                bundle,
                Effect::Files,
            ),
            tool(
                "start_live",
                "Start a live session",
                "Boot an ISO in a machine definition with no disk and no network attached, to try a live system. Nothing the guest does is kept. The guest ends when this MCP session ends, or with power off and confirm. The result says whether the screenshot, input and power tools reach it on this host.",
                live,
                Effect::Files,
            ),
            tool(
                "download_installer",
                "Download a catalog installer",
                "Download a catalog image into a write root and verify its size and SHA-256, or verify the file already there without contacting the network. Answers within about 20 seconds: state ready with the ISO's path, or state running with the bytes so far. Call it again with the same arguments to follow a running download. Images are several hundred megabytes to several gigabytes. The download stops if this session ends.",
                download,
                Effect::Files,
            ),
            tool(
                "power",
                "Change power state",
                "Request a power action. Reset and forced off require confirm. Suspend saves a running QEMU disk guest's memory to its folder and stops it: start_machine resumes it, and off with confirm discards the saved state. Check machine_status afterward.",
                power,
                Effect::Files,
            ),
            tool(
                "snapshot",
                "Manage snapshot",
                "Manage a disk snapshot. On a UEFI disk it keeps the UEFI variables too. On a running BIOS guest, create and restore include memory. Restore and delete require confirm.",
                snapshot,
                Effect::Files,
            ),
        ]);
    }
    tools
}
