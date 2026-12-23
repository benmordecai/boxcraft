use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::mpsc;

const OURS: &str = "0A1B2C3D-0000-4000-8000-123456789ABC";
const THEIRS: &str = "FFFFFFFF-0000-4000-8000-123456789ABC";
const DISK: &str = r"C:\Users\me\BoxCraft\lab.machines\0190\disk.vhdx";

type Call = (String, String, Vec<(String, Value)>);

/// Hyper-V as a table. A query answers by the class it names and, when it quotes a value, by the objects
/// that carry it; each call is recorded.
#[derive(Default)]
struct Fake {
    objects: Vec<Object>,
    returns: BTreeMap<&'static str, u64>,
    calls: RefCell<Vec<Call>>,
}

fn object(class: &str, path: &str, props: &[(&str, Value)]) -> Object {
    Object {
        path: path.into(),
        class: class.into(),
        props: props.iter().map(|(name, value)| ((*name).to_owned(), value.clone())).collect(),
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

impl Cim for Fake {
    fn query(&self, wql: &str) -> Result<Vec<Object>, String> {
        let class = wql.split(" FROM ").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap_or_default();
        let quoted = wql.split('\'').nth(1).map(|value| value.trim_end_matches('%').to_owned());
        Ok(self
            .objects
            .iter()
            .filter(|o| o.class == class)
            .filter(|o| {
                quoted.as_ref().is_none_or(|value| {
                    // The realized-type filter is not an instance filter.
                    value.starts_with("Microsoft:Hyper-V")
                        || o.props.values().any(|v| v.text().is_some_and(|t| t.contains(value.as_str())))
                })
            })
            .cloned()
            .collect())
    }
    fn get(&self, path: &str) -> Result<Object, String> {
        self.objects.iter().find(|o| o.path == path).cloned().ok_or(format!("no {path}"))
    }
    fn call(&self, path: &str, method: &str, args: &[(&str, Value)]) -> Result<BTreeMap<String, Value>, String> {
        let args = args.iter().map(|(name, value)| ((*name).to_owned(), value.clone())).collect();
        self.calls.borrow_mut().push((path.into(), method.into(), args));
        let mut out = BTreeMap::from([(
            "ReturnValue".to_owned(),
            Value::U32(self.returns.get(method).copied().unwrap_or(0) as u32),
        )]);
        if method == "GetVirtualSystemThumbnailImage" {
            // 2 × 1 pixels of RGB565 after WMI's length: red, then white.
            out.insert("ImageData".into(), Value::List([0u8, 0, 0, 4, 0x00, 0xf8, 0xff, 0xff].map(Value::U8).to_vec()));
        }
        Ok(out)
    }
}

impl Fake {
    fn methods(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|(_, method, _)| method.clone()).collect()
    }
    fn arg(&self, method: &str, name: &str) -> Vec<Value> {
        let calls = self.calls.borrow();
        let found = calls.iter().filter(|(_, m, _)| m == method);
        found.filter_map(|(_, _, args)| args.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())).collect()
    }
}

/// Our VM and the owner's own VM, both with this disk attached.
fn fake(state: u16) -> Fake {
    let disk = |vm: &str, path: &str| {
        object(
            "Msvm_StorageAllocationSettingData",
            &format!("disk-{vm}"),
            &[
                ("InstanceID", text(&format!(r"Microsoft:{vm}\83F8638B\0\0\L"))),
                ("HostResource", Value::List(vec![text(path)])),
            ],
        )
    };
    let system = |vm: &str, name: &str| {
        object(
            "Msvm_ComputerSystem",
            &format!("system-{vm}"),
            &[("Name", text(vm)), ("ElementName", text(name)), ("EnabledState", Value::U16(state))],
        )
    };
    let owned = |class: &str, path: &str, extra: &[(&str, Value)]| {
        let mut props = vec![("SystemName", text(OURS))];
        props.extend_from_slice(extra);
        object(class, path, &props)
    };
    Fake {
        objects: vec![
            disk(OURS, &DISK.to_ascii_uppercase()),
            disk(THEIRS, DISK),
            system(OURS, &format!("BoxCraft-{}", "0".repeat(32))),
            system(THEIRS, "My own VM"),
            object("Msvm_VirtualSystemManagementService", "service", &[]),
            object(
                "Msvm_VirtualSystemSettingData",
                "vssd",
                &[("VirtualSystemIdentifier", text(OURS)), ("InstanceID", text(&format!("Microsoft:{OURS}")))],
            ),
            owned("Msvm_Keyboard", "keyboard", &[]),
            owned("Msvm_SyntheticMouse", "mouse", &[("EnabledState", Value::U16(2))]),
            owned(
                "Msvm_VideoHead",
                "head",
                &[
                    ("CurrentHorizontalResolution", Value::U32(2)),
                    ("CurrentVerticalResolution", Value::U32(1)),
                    ("EnabledState", Value::U16(2)),
                ],
            ),
        ],
        ..Default::default()
    }
}

fn ours(fake: &Fake) -> Vm {
    owned(fake, &format!(r"\\?\{DISK}")).unwrap().unwrap()
}

#[test]
fn only_the_vm_boxcraft_named_is_found_and_removed_never_the_owners_own() {
    let hyper_v = fake(2);
    // The path Hyper-V keeps differs in case and has no long-path prefix.
    let vm = ours(&hyper_v);
    assert_eq!((vm.id.as_str(), vm.state), (OURS, State::Running));
    reclaim(&hyper_v, DISK).unwrap();
    assert_eq!(hyper_v.methods(), ["RequestStateChange", "DestroySystem"]);
    assert_eq!(hyper_v.arg("RequestStateChange", "RequestedState"), [Value::U16(3)]);
    assert_eq!(hyper_v.arg("DestroySystem", "AffectedSystem"), [text(&format!("system-{OURS}"))]);
    // Without our VM there is nothing to do, even though the owner's VM has the same disk.
    let mut theirs = fake(2);
    theirs.objects.retain(|o| !o.path.ends_with(OURS));
    assert_eq!(state(&theirs, DISK).unwrap(), State::Gone);
    reclaim(&theirs, DISK).unwrap();
    assert!(theirs.calls.borrow().is_empty());
}

#[test]
fn a_start_removes_a_powered_off_vm_and_refuses_one_that_still_runs() {
    let off = fake(3);
    before_start(&off, DISK).unwrap();
    // Already off: no power request, only the removal.
    assert_eq!(off.methods(), ["DestroySystem"]);
    for running in [2, 32768, 32770] {
        let busy = fake(running);
        assert_eq!(before_start(&busy, DISK).unwrap_err(), RUNNING);
        assert!(busy.calls.borrow().is_empty());
    }
}

#[test]
fn power_requests_map_to_hyper_v_states_and_a_guest_without_shutdown_keeps_running() {
    let hyper_v = fake(2);
    let vm = ours(&hyper_v);
    assert_eq!(power(&hyper_v, &vm, Control::Pause).unwrap(), Done::On(Some(Said::Paused)));
    assert_eq!(power(&hyper_v, &vm, Control::Resume).unwrap(), Done::On(Some(Said::Running)));
    assert_eq!(power(&hyper_v, &vm, Control::Reset).unwrap(), Done::On(None));
    assert_eq!(power(&hyper_v, &vm, Control::PowerOff).unwrap(), Done::Off);
    assert_eq!(hyper_v.arg("RequestStateChange", "RequestedState"), [9, 2, 11, 3].map(Value::U16));
    // No shutdown service: nothing is cut, and the user is told to power off instead.
    assert_eq!(power(&hyper_v, &vm, Control::Shutdown).unwrap_err(), NO_SHUTDOWN);
    assert_eq!(hyper_v.methods().len(), 4);
    // A refused request is an error, never a success.
    let mut denied = fake(2);
    denied.returns.insert("RequestStateChange", 32769);
    assert!(power(&denied, &vm, Control::PowerOff).unwrap_err().contains("Hyper-V Administrators"));
}

fn console() -> (mpsc::SyncSender<Control>, Receiver<Control>, Link, mpsc::Receiver<Notice>) {
    let (tx, rx) = mpsc::sync_channel(256);
    let (notices, events) = mpsc::channel();
    (tx, rx, Link { frame: Default::default(), notices }, events)
}

#[test]
fn the_console_draws_types_and_sends_only_the_last_move_before_a_click() {
    let hyper_v = fake(2);
    let vm = ours(&hyper_v);
    let (tx, rx, link, events) = console();
    tx.send(Control::Key(0x61, true)).unwrap();
    tx.send(Control::Key(0x61, false)).unwrap();
    let tx = RefCell::new(Some(tx));
    let ticks = std::cell::Cell::new(0);
    // The first poll has learned the display size and that the guest runs its mouse driver.
    let end = serve(&hyper_v, &vm, &rx, &link, &|| {
        ticks.set(ticks.get() + 1);
        if ticks.get() == 1
            && let Some(sender) = tx.borrow().as_ref()
        {
            for x in 0..50 {
                sender.send(Control::Pointer(x, 7, 0)).unwrap();
            }
            sender.send(Control::Pointer(60, 7, 1)).unwrap();
            sender.send(Control::Pointer(60, 7, 0)).unwrap();
        }
        if ticks.get() == 3 {
            tx.borrow_mut().take();
        }
    });
    // Closing the console leaves the guest running: nothing cut its power.
    assert_eq!(end, Ended::Detached);
    assert!(hyper_v.arg("RequestStateChange", "RequestedState").is_empty());
    assert_eq!(hyper_v.arg("PressKey", "keyCode"), [Value::U32(0x41)]);
    assert_eq!(hyper_v.arg("ReleaseKey", "keyCode"), [Value::U32(0x41)]);
    // 50 moves, a press and a release: the moves collapse into one position before the press.
    let positions = hyper_v.arg("SetAbsolutePosition", "HorizontalPosition");
    assert!(positions.len() < 5 && positions.contains(&Value::I32(60)), "{positions:?}");
    assert_eq!(hyper_v.arg("SetButtonState", "IsDown"), [Value::Bool(true), Value::Bool(false)]);
    let frame = link.frame.lock().unwrap().take().unwrap();
    assert_eq!((frame.width, frame.height), (2, 1));
    assert_eq!(frame.pixels[..4], [255, 0, 0, 255]);
    assert!(matches!(events.try_recv(), Ok(Notice::Running { .. })));
}

#[test]
fn the_console_ends_when_the_guest_is_off_or_its_power_is_cut() {
    // The guest powered itself off: the first poll ends the console, and nothing else is asked.
    let off = fake(3);
    let vm = Vm { state: State::Running, ..ours(&off) };
    let (_tx, rx, link, _events) = console();
    assert_eq!(serve(&off, &vm, &rx, &link, &|| {}), Ended::Off);
    assert!(!off.methods().contains(&"RequestStateChange".to_owned()));
    // Power off from the console.
    let on = fake(2);
    let (tx, rx, link, _events) = console();
    tx.send(Control::PowerOff).unwrap();
    assert_eq!(serve(&on, &ours(&on), &rx, &link, &|| {}), Ended::Off);
    assert_eq!(on.arg("RequestStateChange", "RequestedState"), [Value::U16(3)]);
}

#[test]
fn without_the_guests_mouse_driver_the_pointer_is_dropped_with_one_warning() {
    let mut hyper_v = fake(2);
    for o in &mut hyper_v.objects {
        if o.class == "Msvm_SyntheticMouse" {
            o.props.insert("EnabledState".into(), Value::U16(3));
        }
    }
    let vm = ours(&hyper_v);
    let (tx, rx, link, events) = console();
    let tx = RefCell::new(Some(tx));
    let ticks = std::cell::Cell::new(0);
    serve(&hyper_v, &vm, &rx, &link, &|| {
        ticks.set(ticks.get() + 1);
        if ticks.get() == 1 {
            let sender = tx.borrow_mut().take().unwrap();
            for buttons in [1, 0, 1, 0] {
                sender.send(Control::Pointer(5, 5, buttons)).unwrap();
            }
        }
    });
    assert!(!hyper_v.methods().iter().any(|m| m.starts_with("Set")));
    let warnings =
        events.try_iter().filter(|n| matches!(n, Notice::Message { text: m, .. } if m == NO_POINTER)).count();
    assert_eq!(warnings, 1);
}

#[test]
fn buttons_and_the_wheel_are_sent_only_when_they_change() {
    // A drag keeps the left button down. Right is Hyper-V button 2 and middle is 3.
    assert!(button_changes(1, 1).is_empty());
    assert_eq!(button_changes(1, 1 | 4), [("SetButtonState", Value::U32(2), Some(true))]);
    assert_eq!(
        button_changes(1 | 4, 2),
        [
            ("SetButtonState", Value::U32(1), Some(false)),
            ("SetButtonState", Value::U32(3), Some(true)),
            ("SetButtonState", Value::U32(2), Some(false)),
        ]
    );
    // Only the press of a wheel bit scrolls.
    assert_eq!(button_changes(0, 8), [("SetScrollPosition", Value::I32(120), None)]);
    assert!(button_changes(8, 0).is_empty());
    assert_eq!(button_changes(0, 16), [("SetScrollPosition", Value::I32(-120), None)]);
}

#[test]
fn the_guests_own_report_is_read_from_its_items_and_nothing_else() {
    let item = |name: &str, data: &str| {
        format!(
            r#"<INSTANCE CLASSNAME="Msvm_KvpExchangeDataItem"><PROPERTY NAME="Data" TYPE="string"><VALUE>{data}</VALUE></PROPERTY><PROPERTY NAME="Name" TYPE="string"><VALUE>{name}</VALUE></PROPERTY><PROPERTY NAME="Source" TYPE="uint16"><VALUE>2</VALUE></PROPERTY></INSTANCE>"#
        )
    };
    let items = [
        item("FullyQualifiedDomainName", "lab"),
        item("OSName", "Windows 11 Pro"),
        item("OSMajorVersion", "10"),
        item("NetworkAddressIPv4", "172.26.1.5;127.0.0.1"),
        item("NetworkAddressIPv6", "fe80::1"),
    ];
    let line = guest_line(&items.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(line, "Windows 11 Pro\t10\tlab\t172.26.1.5;127.0.0.1\tfe80::1");
    // Escapes are undone, and a control character the guest wrote cannot end a field early.
    let hostile = [item("OSName", "A &amp; B\tC")];
    assert_eq!(guest_line(&hostile.iter().map(String::as_str).collect::<Vec<_>>()), "A & B C\t\t\t\t");
    // Until the daemon names its OS there is no report.
    assert_eq!(guest_line(&[item("FullyQualifiedDomainName", "lab").as_str()]), "");
    assert_eq!(guest_line(&["<INSTANCE><PROPERTY NAME=\"Name\""]), "");
}

#[test]
fn the_cable_and_a_file_copy_change_only_this_guests_settings() {
    let mut hyper_v = fake(2);
    let port = |vm: &str| {
        object(
            "Msvm_EthernetPortAllocationSettingData",
            &format!("port-{vm}"),
            &[("InstanceID", text(&format!(r"Microsoft:{vm}\C3F1"))), ("EnabledState", Value::U16(2))],
        )
    };
    hyper_v.objects.push(port(OURS));
    hyper_v.objects.push(object(
        "Msvm_GuestServiceInterfaceComponentSettingData",
        "gsi",
        &[("InstanceID", text(&format!(r"Microsoft:{OURS}\6C09BB55"))), ("EnabledState", Value::U16(3))],
    ));
    hyper_v.objects.push(object("Msvm_GuestFileService", "copier", &[("SystemName", text(OURS))]));
    let vm = ours(&hyper_v);
    let (_tx, _rx, _link, _events) = console();
    assert_eq!(
        act(&hyper_v, &vm, Control::Link(false)).unwrap(),
        Done::On(Some(Said::Message("Network disconnected".into())))
    );
    let Some(Value::List(changed)) = hyper_v.arg("ModifyResourceSettings", "ResourceSettings").pop() else { panic!() };
    let [Value::Text(port)] = changed.as_slice() else { panic!("one port: {changed:?}") };
    assert!(port.contains(OURS) && port.contains(r#"NAME="EnabledState" TYPE="uint16"><VALUE>3<"#), "{port}");
    // A file copy turns the Guest Service Interface on, then copies without replacing an existing file.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, b"12345").unwrap();
    let send = Control::SendFile { source: file.display().to_string(), folder: r"C:\Users\me".into() };
    let Done::On(Some(Said::Message(sent))) = act(&hyper_v, &vm, send).unwrap() else { panic!() };
    assert!(sent.starts_with("Sent 5 bytes"), "{sent}");
    let Some(Value::List(copied)) = hyper_v.arg("CopyFilesToGuest", "CopyFileToGuestSettings").pop() else { panic!() };
    let [Value::Text(setting)] = copied.as_slice() else { panic!() };
    assert!(setting.contains(r#"NAME="OverwriteExisting" TYPE="boolean"><VALUE>FALSE<"#), "{setting}");
    assert_eq!(hyper_v.methods().iter().filter(|m| *m == "ModifyResourceSettings").count(), 2);
    // No clipboard channel here: a paste sends nothing, copies no file
    // and is refused with its reason, as a copy of a file that is gone
    // is, instead of either being dropped after the console said it
    // was on its way.
    let paste = Control::Paste(crate::Paste::manual("text".into()));
    assert!(act(&hyper_v, &vm, paste).unwrap_err().contains("no clipboard channel"));
    let gone = Control::SendFile { source: "/no/such/file".into(), folder: r"C:\Users\me".into() };
    assert!(act(&hyper_v, &vm, gone).unwrap_err().contains("Cannot read"));
}

#[test]
fn a_capture_is_the_guests_screen_and_nothing_without_one() {
    let hyper_v = fake(2);
    let frame = capture(&hyper_v, &ours(&hyper_v)).unwrap();
    assert_eq!((frame.width, frame.height), (2, 1));
    let mut dark = fake(2);
    dark.objects.retain(|o| o.class != "Msvm_VideoHead");
    assert!(capture(&dark, &ours(&dark)).is_err());
    assert!(!dark.methods().contains(&"GetVirtualSystemThumbnailImage".to_owned()));
}

#[test]
fn the_console_follows_a_pause_made_elsewhere_and_passes_on_the_guests_report() {
    let mut hyper_v = fake(32768);
    let item = |name: &str, data: &str| {
        Value::Text(format!(
            r#"<INSTANCE CLASSNAME="Msvm_KvpExchangeDataItem"><PROPERTY NAME="Data" TYPE="string"><VALUE>{data}</VALUE></PROPERTY><PROPERTY NAME="Name" TYPE="string"><VALUE>{name}</VALUE></PROPERTY></INSTANCE>"#
        ))
    };
    hyper_v.objects.push(object(
        "Msvm_KvpExchangeComponent",
        "kvp",
        &[
            ("SystemName", text(OURS)),
            (
                "GuestIntrinsicExchangeItems",
                Value::List(vec![item("OSName", "Alpine Linux"), item("NetworkAddressIPv4", "10.0.0.5")]),
            ),
        ],
    ));
    let vm = Vm { state: State::Running, ..ours(&hyper_v) };
    let (tx, rx, link, events) = console();
    let tx = RefCell::new(Some(tx));
    serve(&hyper_v, &vm, &rx, &link, &|| {
        tx.borrow_mut().take();
    });
    let said: Vec<_> = events.try_iter().collect();
    assert!(matches!(said[..], [Notice::Running { .. }, Notice::Paused, Notice::Guest(_)]), "{said:?}");
    let Notice::Guest(guest) = &said[2] else { unreachable!() };
    assert_eq!((guest.os.as_str(), guest.addresses.as_slice()), ("Alpine Linux", &["10.0.0.5".to_owned()][..]));
    // Paused: no picture is taken.
    assert!(!hyper_v.methods().contains(&"GetVirtualSystemThumbnailImage".to_owned()));
}
