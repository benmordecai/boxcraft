use super::{
    Access, CATALOG, Frame, INFO, INVENTORY, LibraryTools, Manager, Roots, Scope, Server, Session, Tools, image,
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn library(dir: &TempDir, allow_write: bool, allow_capture: bool) -> LibraryTools {
    let inventory = Some(dir.path().join("inventory.json"));
    LibraryTools::new(inventory, None, allow_write, allow_capture, Scope::Off, Roots::default())
}

/// A write session whose read root is `in` and whose write root is `out`, beside a folder outside both.
fn rooted(dir: &TempDir) -> LibraryTools {
    for folder in ["in", "out", "outside"] {
        std::fs::create_dir(dir.path().join(folder)).unwrap();
    }
    let mut tools = library(dir, true, false);
    tools.library = Some(dir.path().join("library").join("inventory.json"));
    tools.roots = Roots::required(&[dir.path().join("in")], &[dir.path().join("out")]).unwrap();
    tools
}

fn request(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
}

fn call(server: &mut Server<LibraryTools>, name: &str, arguments: Value) -> Value {
    server.handle(request("tools/call", json!({"name":name, "arguments":arguments}))).unwrap()
}

fn data(reply: &Value) -> Value {
    assert!(reply.get("error").is_none() && reply["result"]["isError"] != true, "{reply}");
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn bounded_stdio_rejects_batches_and_recovers_to_serve_the_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let write = request("tools/call", json!({"name":"create_machine","arguments":{"name":"No"}}));
    let mut bad_id = write.clone();
    bad_id["id"] = Value::Null;
    let input = [
        request("initialize", json!({"protocolVersion":"2025-06-18"})).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        "x".repeat(INFO.max_line + 1),
        format!(" [{write}]"),
        bad_id.to_string(),
        request("tools/call", json!({"name":"list_machines"})).to_string(),
    ]
    .join("\n");
    let mut out = Vec::new();
    library(&dir, true, false).run(input.as_bytes(), &mut out).unwrap();
    let replies: Vec<Value> =
        std::str::from_utf8(&out).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "boxcraft");
    assert!(replies[0]["result"]["capabilities"]["resources"].is_object());
    assert!(replies[1..4].iter().all(|v| v["error"]["code"] == -32600));
    assert_eq!(data(&replies[4]), json!({"machines":[]}));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn grants_are_independent_and_checked_again_at_execution() {
    let dir = tempfile::tempdir().unwrap();
    for write in [true, false] {
        for capture in [true, false] {
            let mut server = Server::new(INFO, library(&dir, write, capture));
            let list = server.handle(request("tools/list", json!({}))).unwrap();
            let tools = list["result"]["tools"].as_array().unwrap();
            assert_eq!(tools.iter().any(|t| t["name"] == "screenshot"), capture);
            assert_eq!(tools.iter().any(|t| t["name"] == "create_machine"), write);
            assert!(tools.iter().all(|t| t["inputSchema"]["additionalProperties"] == false));
            if !capture {
                assert_eq!(call(&mut server, "screenshot", json!({"id":"x"}))["error"]["code"], -32602);
                assert!(server.tools().execute("screenshot", &json!({})).unwrap_err().to_string().contains("disabled"));
            }
            if !write {
                assert!(tools.iter().all(|t| t["annotations"]["readOnlyHint"] == true));
                let args = json!({"name":"Unexpected"});
                assert_eq!(call(&mut server, "create_machine", args.clone())["error"]["code"], -32602);
                assert!(server.tools().execute("create_machine", &args).unwrap_err().to_string().contains("read-only"));
            }
        }
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn one_library_is_shared_with_the_engine_and_read_resources_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let mut reader = Server::new(INFO, library(&dir, false, false));
    let mut writer = Server::new(INFO, library(&dir, true, false));
    assert_eq!(data(&call(&mut reader, "list_machines", json!({}))), json!({"machines":[]}));
    // A planned disk that fits any runner, so the result carries no free-space warning.
    let config = json!({"name":"Debian", "cpus":2, "disk_gib":1, "firmware":"bios", "architecture":"x86_64"});
    let vm = data(&call(&mut writer, "create_machine", config.clone()));
    assert!(vm["warning"].is_null(), "{vm}");
    let id = vm["id"].clone();
    assert_eq!(vm["config"]["cpus"], 2);
    assert_eq!(vm["config"]["network"], "nat");
    assert!(vm["disk"].is_null());
    assert_eq!(Manager::open(reader.tools().library.clone()).unwrap().machines().len(), 1);
    assert_eq!(call(&mut writer, "create_machine", config)["result"]["isError"], true);
    // A planned disk above the free space is saved, since a definition allocates nothing, and says so.
    let manager = Manager::open(reader.tools().library.clone()).unwrap();
    if let Some(over) = manager.free_bytes().map(|free| (free >> 30) + 1).filter(|gib| *gib <= 1_048_576) {
        let big = data(&call(&mut writer, "create_machine", json!({"name":"Big", "disk_gib":over})));
        assert!(big["warning"].as_str().is_some_and(|text| text.contains("free")), "{big}");
    }
    assert_eq!(data(&call(&mut reader, "get_machine", json!({"id":id}))), vm);
    let listed = data(&call(&mut reader, "list_snapshots", json!({"id":id})));
    assert_eq!((&listed["snapshots"], &listed["tree"], &listed["id"]), (&json!([]), &json!([]), &json!(id)));
    assert_eq!(listed["current"], json!({"parent":null, "parent_known":true}));
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    assert_eq!(data(&call(&mut reader, "machine_status", json!({"id":id})))["state"], "off");
    for (uri, name) in [(INVENTORY, "list_machines"), (CATALOG, "installer_catalog")] {
        let resource = reader.handle(request("resources/read", json!({"uri":uri}))).unwrap();
        let text = resource["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), data(&call(&mut reader, name, json!({}))));
    }
    assert!(reader.tools().read_resource("file:///tmp/example").is_none());
    assert_eq!(call(&mut reader, "get_machine", json!({"id":"../../x"}))["result"]["isError"], true);
}

#[test]
fn write_mode_refuses_paths_credentials_devices_and_unconfirmed_destructive_actions() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::new(INFO, library(&dir, true, true));
    let id = "3e0302aa-3f33-43ef-be53-e981347bc942";
    for (name, args) in [
        ("create_machine", json!({"name":"unsafe","password":"unused"})),
        ("create_machine", json!({"name":"unsafe","network":"wifi"})),
        ("edit_machine", json!({"id":id,"tpm":true})),
        ("remove_machine", json!({"id":id})),
        ("allocate_disk", json!({"id":id,"path":"/tmp/test"})),
        ("start_machine", json!({"id":id,"usb":["1:2"]})),
        ("screenshot", json!({"id":id,"file":"output.png"})),
        ("power", json!({"id":id,"action":"reset","confirm":"true"})),
    ] {
        assert_eq!(call(&mut server, name, args)["error"]["code"], -32602);
    }
    for (name, action) in [("power", "off"), ("power", "reset"), ("snapshot", "delete"), ("snapshot", "restore")] {
        let mut args = json!({"id":id,"action":action});
        if name == "snapshot" {
            args["name"] = json!("original");
        }
        let result = call(&mut server, name, args);
        assert_eq!(result["result"]["isError"], true);
        assert!(result["result"]["content"][0]["text"].as_str().unwrap().contains("confirm"));
    }
    // Without roots, as for the REST API, a tool that names a host file is refused before the engine.
    for (name, args) in [
        ("start_machine", json!({"id":id,"installer":"/tmp/some.iso"})),
        ("start_live", json!({"id":id,"iso":"/tmp/some.iso"})),
        ("create_machine", json!({"name":"unsafe","iso":"/tmp/some.iso"})),
        ("plan_installer", json!({"iso":"/tmp/some.iso"})),
        ("download_installer", json!({"id":"debian"})),
        ("download_installer", json!({"id":"debian","directory":"/tmp"})),
    ] {
        let result = call(&mut server, name, args);
        assert_eq!(result["result"]["isError"], true, "{name}");
        assert!(result["result"]["content"][0]["text"].as_str().unwrap().contains("root"), "{name}: {result}");
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn the_server_does_not_start_without_a_read_root_and_a_write_root() {
    let dir = tempfile::tempdir().unwrap();
    let folder = vec![dir.path().to_path_buf()];
    let missing = vec![dir.path().join("absent")];
    // Refused before a line of input is read.
    for (read, write) in [
        (vec![], vec![]),
        (folder.clone(), vec![]),
        (vec![], folder.clone()),
        (folder.clone(), missing.clone()),
        (missing, folder),
    ] {
        let refused = super::serve(Session { read_roots: read, write_roots: write, ..Default::default() }).unwrap_err();
        assert!(refused.contains("--automation-read-root") && refused.contains("--automation-write-root"), "{refused}");
    }
}

#[test]
fn host_files_are_taken_only_inside_the_roots_with_links_followed() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::new(INFO, rooted(&dir));
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    for iso in ["in/debian.iso", "outside/debian.iso"] {
        std::fs::write(dir.path().join(iso), b"synthetic").unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("outside/debian.iso"), dir.path().join("in/link.iso")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside"), dir.path().join("in/folder")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside"), dir.path().join("out/folder")).unwrap();
    }
    let id = data(&call(&mut server, "create_machine", json!({"name":"Blank"})))["id"].clone();
    let mut escapes = vec![path("outside/debian.iso"), path("in/../outside/debian.iso"), path("out/debian.iso")];
    if cfg!(unix) {
        escapes.extend([path("in/link.iso"), path("in/folder/debian.iso")]);
    }
    for escape in &escapes {
        for (name, args) in [
            ("plan_installer", json!({"iso":escape})),
            ("create_machine", json!({"name":"Escaped","iso":escape})),
            ("start_machine", json!({"id":id,"installer":escape})),
            ("start_live", json!({"id":id,"iso":escape})),
        ] {
            let refused = call(&mut server, name, args);
            assert_eq!(refused["result"]["isError"], true, "{name} {escape}");
            assert!(refused.to_string().contains("outside the read roots"), "{name} {escape}: {refused}");
        }
    }
    let mut folders = vec![path("outside"), path("in"), path("out/../outside")];
    if cfg!(unix) {
        folders.push(path("out/folder"));
    }
    for folder in &folders {
        let refused = call(&mut server, "download_installer", json!({"id":"debian","directory":folder}));
        assert!(refused.to_string().contains("outside the write roots"), "{folder}: {refused}");
    }
    assert_eq!(Manager::open(server.tools().library.clone()).unwrap().machines().len(), 1);
    assert_eq!(dir.path().join("outside").read_dir().unwrap().count(), 1);
    // Inside the read root the engine reads the file: the plan is the one `create --iso` starts from.
    let plan = data(&call(&mut server, "plan_installer", json!({"iso":path("in/debian.iso")})));
    let blank = data(&call(&mut server, "get_machine", json!({"id":id})));
    assert_ne!(plan["config"]["guest"], blank["config"]["guest"]);
    let made =
        data(&call(&mut server, "create_machine", json!({"name":"Planned","cpus":1,"iso":path("in/debian.iso")})));
    assert_eq!(made["config"]["guest"], plan["config"]["guest"]);
    assert_eq!(made["config"]["memory_mib"], plan["config"]["memory_mib"]);
    assert_eq!(made["config"]["cpus"], 1);
    assert!(!std::fs::read_to_string(server.tools().library.clone().unwrap()).unwrap().contains("debian.iso"));
    // What is not an installer is refused by the engine, in its own words.
    std::fs::write(dir.path().join("in/notes.txt"), b"text").unwrap();
    let refused = call(&mut server, "plan_installer", json!({"iso":path("in/notes.txt")}));
    assert!(refused.to_string().contains(".iso"), "{refused}");
    // A catalog ID the engine does not know downloads nothing, into a folder the root allows.
    for args in [json!({"id":"not-in-the-catalog"}), json!({"id":"not-in-the-catalog","directory":path("out/new")})] {
        let unknown = call(&mut server, "download_installer", args);
        assert_eq!(unknown["result"]["isError"], true);
        assert!(!unknown.to_string().contains("root"), "{unknown}");
    }
    assert!(dir.path().join("out").read_dir().unwrap().all(|entry| !entry.unwrap().path().is_file()));
    // The checked path is the one with its links followed.
    let resolved = server.tools().roots.check(&dir.path().join("in/debian.iso"), Access::Read).unwrap();
    assert_eq!(resolved, dir.path().join("in/debian.iso").canonicalize().unwrap());
}

#[test]
fn media_tools_need_the_write_grant_except_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let mut tools = rooted(&dir);
    tools.allow_write = false;
    std::fs::write(dir.path().join("in/debian.iso"), b"synthetic").unwrap();
    let iso = dir.path().join("in/debian.iso");
    let mut server = Server::new(INFO, tools);
    let list = server.handle(request("tools/list", json!({}))).unwrap();
    let names: Vec<_> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].clone()).collect();
    assert!(names.contains(&json!("plan_installer")));
    assert!(data(&call(&mut server, "plan_installer", json!({"iso":iso})))["config"].is_object());
    let id = boxcraft_engine::MachineId::new_v4();
    for (name, args) in [
        ("start_live", json!({"id":id,"iso":iso})),
        ("download_installer", json!({"id":"debian"})),
        ("start_machine", json!({"id":id,"installer":iso})),
    ] {
        assert!(!names.contains(&json!(name)), "{name}");
        assert!(server.tools().execute(name, &args).unwrap_err().to_string().contains("read-only"), "{name}");
    }
    assert!(server.tools().instructions().contains("read roots"));
}

#[test]
fn screenshot_is_a_png_content_block_and_has_no_output_path() {
    assert!(image(Frame::default()).is_err());
    let frame = Frame { width: 2, height: 1, pixels: vec![255, 0, 0, 255, 0, 0, 255, 255] };
    let reply = image(frame).unwrap();
    let block = &reply["content"][0];
    assert_eq!(block["type"], "image");
    assert_eq!(block["mimeType"], "image/png");
    assert!(block["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    // The text beside the image lets a client turn an image position into a display position.
    let sizes =
        |reply: &Value| -> Value { serde_json::from_str(reply["content"][1]["text"].as_str().unwrap()).unwrap() };
    assert_eq!(sizes(&reply), json!({"display":{"width":2,"height":1},"image":{"width":2,"height":1},"scale":1}));
    let large = Frame { width: 3840, height: 2160, pixels: vec![0; 3840 * 2160 * 4] };
    let sampled = sizes(&image(large).unwrap());
    let (scale, wide, high) =
        (sampled["scale"].as_u64().unwrap(), &sampled["image"]["width"], &sampled["image"]["height"]);
    assert!(scale > 1);
    assert_eq!(sampled["display"], json!({"width":3840,"height":2160}));
    // The last image pixel, scaled up, is still inside the display.
    for (image, display) in [(wide, 3840), (high, 2160)] {
        let image = image.as_u64().unwrap();
        assert!((image - 1) * scale < display && image * scale >= display);
    }
}

#[test]
fn single_machine_scope_filters_inventory_resources_and_every_access_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut tools = library(&dir, true, true);
    let create = |name| {
        let result = tools.execute("create_machine", &json!({"name":name})).unwrap();
        let vm: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        vm["id"].as_str().unwrap().to_string()
    };
    let selected = create("Visible");
    let other = create("Private");
    tools.machine = Some(selected.parse().unwrap());
    let mut server = Server::new(INFO, tools);
    let list = data(&call(&mut server, "list_machines", json!({})));
    assert_eq!(list["machines"].as_array().unwrap().len(), 1);
    assert_eq!(list["machines"][0]["id"], selected);
    let resource = server.handle(request("resources/read", json!({"uri":INVENTORY}))).unwrap();
    assert!(!resource.to_string().contains("Private"));
    assert!(resource.to_string().contains("Visible"));
    let advertised = server.handle(request("tools/list", json!({}))).unwrap();
    assert!(!advertised.to_string().contains("create_machine"));
    assert_eq!(data(&call(&mut server, "get_machine", json!({"id":selected})))["config"]["name"], "Visible");
    assert!(server.tools().execute("create_machine", &json!({"name":"Another"})).is_err());
    assert!(!advertised.to_string().contains("clone_machine"));
    let copy = server.tools().execute("clone_machine", &json!({"id":selected,"name":"Copy"})).unwrap_err();
    assert!(copy.to_string().contains("single-machine"));
    for name in [
        "get_machine",
        "machine_status",
        "machine_activity",
        "list_snapshots",
        "screenshot",
        "machine_log",
        "explain_settings",
        "guest_tools",
        "edit_machine",
        "remove_machine",
        "resize_disk",
        "set_forwards",
        "set_shares",
        "allocate_disk",
        "start_machine",
        "start_live",
        "power",
        "snapshot",
        "install_machine",
        "sync_time",
        "set_optical",
        "set_floppy",
        "add_data_disk",
        "remove_data_disk",
        "export_disk",
        "support_bundle",
    ] {
        let error = server.tools().execute(name, &json!({"id":other,"action":"pause"})).unwrap_err();
        assert!(error.to_string().contains("scope"), "{name} returned {error}");
    }
}

#[test]
fn input_requires_a_single_machine_and_a_separate_grant() {
    let dir = tempfile::tempdir().unwrap();
    let id = boxcraft_engine::MachineId::new_v4();
    let denied = json!({"id":id,"key":"enter"});
    for write in [true, false] {
        for capture in [true, false] {
            for input in [true, false] {
                let mut adapter = library(&dir, write, capture);
                adapter.input = if input { Scope::Machine } else { Scope::Off };
                assert!(adapter.execute("send_key", &denied).unwrap_err().to_string().contains("disabled"));
                adapter.machine = Some(id);
                let mut server = Server::new(INFO, adapter);
                let list = server.handle(request("tools/list", json!({}))).unwrap();
                let tools = list["result"]["tools"].as_array().unwrap();
                let send = tools.iter().find(|t| t["name"] == "send_key");
                assert_eq!(send.is_some(), input);
                if let Some(definition) = send {
                    assert_eq!(definition["annotations"]["destructiveHint"], true);
                    // Anything outside the key grammar is refused before the guest is looked up.
                    for key in ["type secret", "ctrl+", "0x1c", "A"] {
                        let arbitrary = call(&mut server, "send_key", json!({"id":id,"key":key}));
                        assert_eq!(arbitrary["result"]["isError"], true, "{key}");
                        assert!(arbitrary.to_string().contains("shift+"), "{key}: {arbitrary}");
                    }
                    assert_eq!(call(&mut server, "send_key", json!({"id":id,"key":7}))["error"]["code"], -32602);
                    let other = boxcraft_engine::MachineId::new_v4();
                    let wrong = call(&mut server, "send_key", json!({"id":other,"key":"enter"}));
                    assert!(wrong.to_string().contains("scope"));
                    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                    for restart in ["ctrl-alt-del", "ctrl+alt+delete", "alt+ctrl+delete"] {
                        let unconfirmed = call(&mut server, "send_key", json!({"id":id,"key":restart}));
                        assert!(unconfirmed.to_string().contains("confirm"), "{restart}");
                    }
                } else {
                    assert!(server.tools().execute("send_key", &denied).unwrap_err().to_string().contains("disabled"));
                }
                // Typing and every pointer gesture are offered and refused together with the keys.
                let point = json!({"id":id,"x":1,"y":1});
                let gestures = [
                    ("type_text", json!({"id":id,"text":"ls"})),
                    ("serial_send", json!({"id":id,"text":"ls","enter":true})),
                    ("click", point.clone()),
                    ("click", json!({"id":id,"x":1,"y":1,"button":"right","count":2})),
                    ("drag", json!({"id":id,"from_x":1,"from_y":1,"to_x":9,"to_y":9})),
                    ("scroll", json!({"id":id,"x":1,"y":1,"dy":-3})),
                ];
                for (name, args) in gestures {
                    assert_eq!(tools.iter().any(|t| t["name"] == name), input, "{name}");
                    let refused = server.tools().execute(name, &args).unwrap_err().to_string();
                    assert_eq!(refused.contains("disabled"), !input, "{name}: {refused}");
                }
                if input {
                    // A gesture that names no real button, count, distance or position never reaches a guest.
                    for (name, args, reason) in [
                        ("click", json!({"id":id,"x":1,"y":1,"count":4}), "between 1 and 3"),
                        ("click", json!({"id":id,"x":1,"y":1,"count":0}), "between 1 and 3"),
                        ("click", json!({"id":id,"x":70000,"y":1}), "outside"),
                        ("drag", json!({"id":id,"from_x":4,"from_y":4,"to_x":4,"to_y":4}), "different"),
                        ("scroll", json!({"id":id,"x":1,"y":1,"dy":0}), "notches"),
                        ("scroll", json!({"id":id,"x":1,"y":1,"dy":31}), "notches"),
                    ] {
                        let refused = server.tools().execute(name, &args).unwrap_err().to_string();
                        assert!(refused.contains(reason), "{name} {args}: {refused}");
                    }
                    let button = call(&mut server, "click", json!({"id":id,"x":1,"y":1,"button":"fourth"}));
                    assert_eq!(button["error"]["code"], -32602);
                }
            }
        }
    }
}

#[test]
fn library_input_reaches_a_machine_the_session_created_and_keeps_the_single_machine_scope() {
    let dir = tempfile::tempdir().unwrap();
    let mut adapter = library(&dir, true, false);
    adapter.input = Scope::Library;
    let mut server = Server::new(INFO, adapter);
    let list = server.handle(request("tools/list", json!({}))).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    for name in ["create_machine", "send_key", "type_text", "click", "drag", "scroll"] {
        assert!(tools.iter().any(|t| t["name"] == name), "{name}");
    }
    assert!(server.tools().instructions().contains("every VM"));
    let created = data(&call(&mut server, "create_machine", json!({"name":"Made here"})))["id"].clone();
    let other = data(&call(&mut server, "create_machine", json!({"name":"Other"})))["id"].clone();
    // The grant lets the call through to the engine, which refuses a machine that is not running.
    for id in [&created, &other] {
        let refused = call(&mut server, "send_key", json!({"id":id,"key":"enter"}));
        assert_eq!(refused["result"]["isError"], true);
        let reason = refused.to_string();
        assert!(!reason.contains("disabled") && !reason.contains("scope"), "{reason}");
    }
    // The key grammar is checked as in a single-machine session.
    assert!(call(&mut server, "send_key", json!({"id":created,"key":"0x1c"})).to_string().contains("shift+"));
    // A session restricted to one machine stays restricted to it under the wider grant.
    let mut scoped = library(&dir, false, false);
    scoped.input = Scope::Library;
    scoped.machine = Some(created.as_str().unwrap().parse().unwrap());
    let refused = scoped.execute("send_key", &json!({"id":other,"key":"enter"})).unwrap_err().to_string();
    assert!(refused.contains("scope"), "{refused}");
    assert!(!scoped.instructions().contains("every VM"));
    // The single-machine grant never widens to a library.
    let mut narrow = library(&dir, true, false);
    narrow.input = Scope::Machine;
    assert!(
        narrow.execute("send_key", &json!({"id":other,"key":"enter"})).unwrap_err().to_string().contains("disabled")
    );
}

#[test]
fn a_write_session_edits_and_removes_what_it_made_and_the_engine_refuses_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::new(INFO, rooted(&dir));
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let count = |server: &mut Server<LibraryTools>| {
        data(&call(server, "list_machines", json!({})))["machines"].as_array().unwrap().len()
    };
    let made = data(&call(&mut server, "create_machine", json!({"name":"Lab","network":"disconnected"})));
    let id = made["id"].clone();
    assert_eq!(made["config"]["network"], "disconnected");
    // Only the supplied settings change.
    let edited = data(&call(
        &mut server,
        "edit_machine",
        json!({"id":id,"cpus":2,"network":"nat","notes":"for tests","favorite":true}),
    ));
    assert_eq!(edited["config"]["cpus"], 2);
    assert_eq!(edited["config"]["network"], "nat");
    assert_eq!(edited["config"]["notes"], "for tests");
    for kept in ["name", "guest", "memory_mib", "disk_gib"] {
        assert_eq!(edited["config"][kept], made["config"][kept], "{kept}");
    }
    assert_eq!(data(&call(&mut server, "get_machine", json!({"id":id}))), edited);
    // A setting outside the tool's list is refused even when the schema check is bypassed, and so is a value the model rejects.
    let refused = server.tools().execute("edit_machine", &json!({"id":id,"tpm":true})).unwrap_err().to_string();
    assert!(refused.contains("tpm"), "{refused}");
    assert_eq!(call(&mut server, "edit_machine", json!({"id":id,"cpus":0}))["result"]["isError"], true);
    assert_eq!(call(&mut server, "edit_machine", json!({"id":id,"cpus":"many"}))["error"]["code"], -32602);
    assert!(server.tools().execute("edit_machine", &json!({"id":id,"network":"wifi"})).is_err());
    assert_eq!(data(&call(&mut server, "get_machine", json!({"id":id}))), edited);
    // The read tools report the same machine.
    let explained = data(&call(&mut server, "explain_settings", json!({"id":id})));
    let settings = explained["settings"].as_array().unwrap();
    assert!(settings.iter().any(|s| s["value"].as_str().is_some_and(|value| value.contains('3'))));
    assert!(settings.iter().all(|s| s["label"].is_string() && s["about"].is_string()));
    assert_eq!(data(&call(&mut server, "guest_tools", json!({"id":id})))["guest"], edited["config"]["guest"]);
    // What needs a disk gets the engine's refusal, never an empty success.
    for (name, args) in [
        ("machine_log", json!({"id":id})),
        ("resize_disk", json!({"id":id,"gib":64})),
        ("clone_machine", json!({"id":id,"name":"Copy"})),
    ] {
        assert_eq!(call(&mut server, name, args)["result"]["isError"], true, "{name}");
    }
    assert_eq!(count(&mut server), 1);
    // Port rules and folders are saved only where a host applies them, and cleared anywhere.
    let rules = call(&mut server, "set_forwards", json!({"id":id,"rules":["tcp:2222:22"]}));
    let machine: boxcraft_engine::MachineId = id.as_str().unwrap().parse().unwrap();
    let applied = Manager::open(server.tools().library.clone()).unwrap().forwarding(machine).is_ok();
    assert_eq!(rules["result"]["isError"] == true, !applied, "{rules}");
    assert_eq!(call(&mut server, "set_forwards", json!({"id":id,"rules":["tcp:22"]}))["result"]["isError"], true);
    assert_eq!(data(&call(&mut server, "set_forwards", json!({"id":id,"rules":[]})))["forwards"], json!([]));
    // A folder entry takes its three members only: a misspelt permission is not read as read-only.
    let misspelt = json!({"tag":"docs","path":path("in"),"read_only":false});
    let refused = call(&mut server, "set_shares", json!({"id":id,"folders":[misspelt]}));
    assert!(refused.to_string().contains("read_only"), "{refused}");
    for (folder, kind) in [
        (json!({"tag":"docs","path":path("outside")}), "read"),
        (json!({"tag":"docs","path":path("in"),"writable":true}), "write"),
        (json!({"tag":"docs","path":path("out")}), "read"),
    ] {
        let refused = call(&mut server, "set_shares", json!({"id":id,"folders":[folder]}));
        assert!(refused.to_string().contains(&format!("outside the {kind} roots")), "{refused}");
    }
    for folder in [json!({"tag":"docs","path":path("in")}), json!({"tag":"docs","path":path("out"),"writable":true})] {
        let shared = call(&mut server, "set_shares", json!({"id":id,"folders":[folder]}));
        assert_eq!(shared["result"]["isError"] == true, boxcraft_engine::shares_host().is_err(), "{shared}");
        if boxcraft_engine::shares_host().is_ok() {
            let share = &data(&shared)["shares"][0];
            assert_eq!(share["read_only"], folder["writable"] != true);
            assert!(share["guest_mount"].as_str().unwrap().contains("docs"));
        }
    }
    assert_eq!(data(&call(&mut server, "set_shares", json!({"id":id,"folders":[]})))["shares"], json!([]));
    // Removal needs confirm, and then the machine is gone.
    let unconfirmed = call(&mut server, "remove_machine", json!({"id":id,"confirm":false}));
    assert!(unconfirmed.to_string().contains("confirm"));
    assert_eq!(count(&mut server), 1);
    assert_eq!(data(&call(&mut server, "remove_machine", json!({"id":id,"confirm":true})))["removed"], id);
    assert_eq!(count(&mut server), 0);
    assert_eq!(call(&mut server, "edit_machine", json!({"id":id,"cpus":2}))["result"]["isError"], true);
    // Deleting the files needs confirm too, and says what it freed.
    let other = data(&call(&mut server, "create_machine", json!({"name":"Other"})))["id"].clone();
    let unconfirmed = call(&mut server, "remove_machine", json!({"id":other,"delete_files":true,"confirm":false}));
    assert!(unconfirmed.to_string().contains("for good"), "{unconfirmed}");
    assert_eq!(count(&mut server), 1);
    let removed = data(&call(&mut server, "remove_machine", json!({"id":other,"delete_files":true,"confirm":true})));
    assert_eq!((&removed["disk"], &removed["bytes_freed"]), (&json!("no_folder"), &json!(0)));
    assert_eq!(count(&mut server), 0);
}

#[test]
fn a_read_only_session_reads_the_log_and_settings_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let id =
        data(&call(&mut Server::new(INFO, library(&dir, true, false)), "create_machine", json!({"name":"Lab"})))["id"]
            .clone();
    let before = std::fs::read(dir.path().join("inventory.json")).unwrap();
    let mut server = Server::new(INFO, library(&dir, false, false));
    let list = server.handle(request("tools/list", json!({}))).unwrap().to_string();
    for name in ["machine_log", "explain_settings", "guest_tools"] {
        assert!(list.contains(name), "{name}");
    }
    assert!(data(&call(&mut server, "explain_settings", json!({"id":id})))["settings"].is_array());
    for (name, args) in [
        ("edit_machine", json!({"id":id,"cpus":2})),
        ("clone_machine", json!({"id":id,"name":"Copy"})),
        ("resize_disk", json!({"id":id,"gib":64})),
        ("set_forwards", json!({"id":id,"rules":[]})),
        ("set_shares", json!({"id":id,"folders":[]})),
        ("remove_machine", json!({"id":id,"confirm":true})),
        ("delete_kept_disk", json!({"id":id,"confirm":true})),
        ("sync_time", json!({"id":id})),
        ("set_optical", json!({"id":id,"clear":true})),
        ("set_floppy", json!({"id":id,"clear":true})),
        ("add_data_disk", json!({"id":id,"gib":1})),
        ("support_bundle", json!({"file":"bundle.zip"})),
    ] {
        assert!(!list.contains(name), "{name}");
        assert!(server.tools().execute(name, &args).unwrap_err().to_string().contains("read-only"), "{name}");
    }
    assert_eq!(std::fs::read(dir.path().join("inventory.json")).unwrap(), before);
}

#[test]
fn the_guest_agent_has_its_own_grant_and_stays_inside_the_roots_and_the_scope() {
    let dir = tempfile::tempdir().unwrap();
    let mut made = rooted(&dir);
    let create = |tools: &LibraryTools, name: &str| -> boxcraft_engine::MachineId {
        let result = tools.execute("create_machine", &json!({"name":name})).unwrap();
        let vm: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        vm["id"].as_str().unwrap().parse().unwrap()
    };
    let (id, other) = (create(&made, "Agent"), create(&made, "Other"));
    std::fs::write(dir.path().join("in/notes.txt"), b"synthetic").unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let calls = |id: boxcraft_engine::MachineId| {
        [
            ("guest_info", json!({"id":id})),
            ("guest_exec", json!({"id":id,"command":["uname","-a"],"as_agent_user":true})),
            ("send_file", json!({"id":id,"file":path("in/notes.txt"),"guest_path":"/tmp/notes.txt"})),
            ("fetch_file", json!({"id":id,"guest_path":"/etc/hostname","file":path("out/hostname")})),
        ]
    };
    // Every other grant together does not reach the agent.
    (made.allow_capture, made.input) = (true, Scope::Library);
    for (scope, machine, granted) in [
        (Scope::Off, None, false),
        (Scope::Machine, None, false),
        (Scope::Machine, Some(id), true),
        (Scope::Library, None, true),
        (Scope::Library, Some(id), true),
    ] {
        (made.guest_agent, made.machine) = (scope, machine);
        let listed = made.list();
        for (name, args) in calls(id) {
            assert_eq!(listed.iter().any(|tool| tool["name"] == name), granted, "{name} {scope:?}");
            // With the grant the engine answers for a guest that is not running. Without it nothing is asked.
            let refused = made.execute(name, &args).unwrap_err().to_string();
            assert_eq!(refused.contains("disabled"), !granted, "{name} {scope:?}: {refused}");
        }
        assert_eq!(made.instructions().contains("guest_exec"), granted);
        if machine.is_some() {
            for (name, args) in calls(other) {
                assert!(made.execute(name, &args).unwrap_err().to_string().contains("scope"), "{name}");
            }
        }
    }
    assert!(!dir.path().join("out/hostname").exists());
    (made.guest_agent, made.machine) = (Scope::Library, None);
    let mut server = Server::new(INFO, made);
    // A command needs the acknowledgement and at least a program.
    for args in [
        json!({"id":id,"command":["id"],"as_agent_user":false}),
        json!({"id":id,"command":[],"as_agent_user":true}),
        json!({"id":id,"command":["id", 7],"as_agent_user":true}),
    ] {
        let refused = call(&mut server, "guest_exec", args.clone());
        assert_eq!(refused["result"]["isError"], true, "{args}");
        assert!(refused.to_string().contains("command") || refused.to_string().contains("as_agent_user"), "{refused}");
    }
    assert_eq!(call(&mut server, "guest_exec", json!({"id":id,"command":["id"]}))["error"]["code"], -32602);
    // Host files for the agent come from the read root and go to the write root, and nowhere else.
    for (name, args, kind) in [
        ("send_file", json!({"id":id,"file":path("outside/secret"),"guest_path":"/tmp/x"}), "read"),
        ("send_file", json!({"id":id,"file":path("out/notes.txt"),"guest_path":"/tmp/x"}), "read"),
        ("fetch_file", json!({"id":id,"guest_path":"/etc/hostname","file":path("in/hostname")}), "write"),
        ("fetch_file", json!({"id":id,"guest_path":"/etc/hostname","file":path("out/../outside/hostname")}), "write"),
    ] {
        let refused = call(&mut server, name, args);
        assert!(refused.to_string().contains(&format!("outside the {kind} roots")), "{name}: {refused}");
    }
    assert_eq!(dir.path().join("outside").read_dir().unwrap().count(), 0);
}

#[test]
fn waiting_and_the_serial_log_come_with_the_capture_grant_only() {
    let dir = tempfile::tempdir().unwrap();
    let id =
        data(&call(&mut Server::new(INFO, library(&dir, true, false)), "create_machine", json!({"name":"Lab"})))["id"]
            .clone();
    for capture in [false, true] {
        let mut server = Server::new(INFO, library(&dir, false, capture));
        let list = server.handle(request("tools/list", json!({}))).unwrap().to_string();
        for (name, args) in [
            ("wait_for_display", json!({"id":id,"until":"change","timeout_seconds":1})),
            ("serial_log", json!({"id":id})),
        ] {
            assert_eq!(list.contains(name), capture, "{name}");
            // With the grant the engine refuses a guest that is not running. Without it nothing is asked.
            let refused = server.tools().execute(name, &args).unwrap_err().to_string();
            assert_eq!(refused.contains("disabled"), !capture, "{name}: {refused}");
        }
        if capture {
            let unknown = call(&mut server, "wait_for_display", json!({"id":id,"until":"forever"}));
            assert_eq!(unknown["error"]["code"], -32602);
            // A wait is bounded, so a call always answers.
            for args in
                [json!({"id":id,"timeout_seconds":100_000}), json!({"id":id,"timeout_seconds":1,"quiet_ms":5000})]
            {
                let refused = call(&mut server, "wait_for_display", args);
                assert!(refused.to_string().contains("at most"), "{refused}");
            }
        }
    }
}

#[test]
fn every_tool_a_full_session_lists_is_one_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut tools = rooted(&dir);
    (tools.allow_capture, tools.input, tools.guest_agent) = (true, Scope::Library, Scope::Library);
    let listed = tools.list();
    assert!(listed.len() > 40, "{}", listed.len());
    for tool in &listed {
        let name = tool["name"].as_str().unwrap();
        // Empty arguments fail on a missing argument or in the engine, never as a tool nobody dispatches.
        let answer = tools.execute(name, &json!({})).map_or_else(|error| error.to_string(), |reply| reply.to_string());
        assert!(!answer.contains("Unknown tool"), "{name}");
    }
    assert!(tools.execute("format_host_disk", &json!({})).unwrap_err().to_string().contains("Unknown tool"));
}

#[test]
fn guided_setup_needs_each_consent_stays_in_the_read_root_and_never_repeats_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::new(INFO, rooted(&dir));
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let id = data(&call(&mut server, "create_machine", json!({"name":"Guided"})))["id"].clone();
    let password = "correct horse battery staple 41";
    let answers = |iso: String| {
        json!({"id":id, "iso":iso, "user":"tester", "hostname":"lab", "password":password,
            "online":false, "accept_license":false, "unverified_media":false, "no_virtio_drivers":false})
    };
    std::fs::write(dir.path().join("in/other.iso"), b"synthetic").unwrap();
    std::fs::write(dir.path().join("outside/other.iso"), b"synthetic").unwrap();
    // Every consent must be answered, true or false: leaving one out is an argument error.
    for consent in ["online", "accept_license", "unverified_media", "no_virtio_drivers"] {
        let mut args = answers(path("in/other.iso"));
        args.as_object_mut().unwrap().remove(consent);
        assert_eq!(call(&mut server, "install_machine", args)["error"]["code"], -32602, "{consent}");
    }
    let mut replies = Vec::new();
    // Media outside the read root is refused before it is read.
    let outside = call(&mut server, "install_machine", answers(path("outside/other.iso")));
    assert!(outside.to_string().contains("outside the read roots"), "{outside}");
    replies.push(outside);
    // Answers for Windows media are refused for other media, in the tool's own argument names.
    for windows in [
        json!({"accept_license":true}),
        json!({"no_virtio_drivers":true}),
        json!({"product_key":"ABCDE-FGHIJ-KLMNO-PQRST-UVWXY"}),
    ] {
        let mut args = answers(path("in/other.iso"));
        for (key, value) in windows.as_object().unwrap() {
            args[key] = value.clone();
        }
        let refused = call(&mut server, "install_machine", args);
        assert!(refused.to_string().contains("apply to Windows media only"), "{refused}");
        assert!(!refused.to_string().contains("--"), "{refused}");
        replies.push(refused);
    }
    // A recipe that downloads during setup waits for online on a host that runs it. A host that cannot run a
    // recipe refuses it first, before any consent, with the engine's reason.
    for recipe in boxcraft_engine::guided::RECIPES.iter().filter(|recipe| recipe.online.is_some()) {
        let image = boxcraft_engine::catalog::IMAGES.iter().find(|image| image.id == recipe.image).unwrap();
        std::fs::File::create(dir.path().join("in/candidate.iso")).unwrap().set_len(image.iso_size).unwrap();
        let online = call(&mut server, "install_machine", answers(path("in/candidate.iso")));
        match recipe.host_refusal() {
            Some(why) => assert!(online.to_string().contains(&why), "{online}"),
            None => assert!(online.to_string().contains("Set online to true"), "{online}"),
        }
        replies.push(online);
    }
    // A password is one line, and a refused one is not repeated either.
    let mut multiline = answers(path("in/other.iso"));
    multiline["password"] = json!(format!("{password}\nroot"));
    let refused = call(&mut server, "install_machine", multiline);
    assert!(refused.to_string().contains("one line"), "{refused}");
    replies.push(refused);
    // Media with no recipe gets the engine's refusal.
    let unknown = call(&mut server, "install_machine", answers(path("in/other.iso")));
    assert_eq!(unknown["result"]["isError"], true);
    replies.push(unknown);
    for reply in &replies {
        assert!(!reply.to_string().contains(password) && !reply.to_string().contains("ABCDE-FGHIJ"), "{reply}");
    }
    assert!(data(&call(&mut server, "get_machine", json!({"id":id})))["disk"].is_null());
}

#[test]
fn media_disks_and_bundles_stay_inside_the_roots_and_deletion_needs_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::new(INFO, rooted(&dir));
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let id = data(&call(&mut server, "create_machine", json!({"name":"Media"})))["id"].clone();
    for file in ["in/disc.iso", "in/floppy.img", "out/floppy.img", "outside/disc.iso"] {
        std::fs::write(dir.path().join(file), b"synthetic").unwrap();
    }
    for (name, args, reason) in [
        ("set_optical", json!({"id":id,"iso":path("outside/disc.iso")}), "outside the read roots"),
        ("set_optical", json!({"id":id}), "clear"),
        ("set_optical", json!({"id":id,"iso":path("in/disc.iso"),"clear":true}), "not both"),
        ("set_floppy", json!({"id":id,"image":path("in/floppy.img"),"writable":true}), "outside the write roots"),
        ("set_floppy", json!({"id":id,"image":path("outside/disc.iso")}), "outside the read roots"),
        ("set_floppy", json!({"id":id,"clear":true,"writable":true}), "image"),
        ("remove_data_disk", json!({"id":id,"disk":id,"confirm":false}), "confirm"),
        ("export_disk", json!({"id":id,"file":path("in/copy.vmdk")}), "outside the write roots"),
        ("support_bundle", json!({"file":path("outside/bundle.zip")}), "outside the write roots"),
        ("support_bundle", json!({"file":path("in/bundle.zip")}), "outside the write roots"),
    ] {
        let refused = call(&mut server, name, args.clone());
        assert_eq!(refused["result"]["isError"], true, "{name} {args}");
        assert!(refused.to_string().contains(reason), "{name} {args}: {refused}");
    }
    // Inside the roots the engine decides, as for the CLI: a disc or floppy where the host keeps one.
    let machine: boxcraft_engine::MachineId = id.as_str().unwrap().parse().unwrap();
    let engine = Manager::open(server.tools().library.clone()).unwrap();
    let kept = call(&mut server, "set_optical", json!({"id":id,"iso":path("in/disc.iso")}));
    assert_eq!(kept["result"]["isError"] == true, engine.kept_disc(machine).is_err(), "{kept}");
    // A data disk needs a system disk where the host has data disks, and nothing is deleted without one to delete.
    let added = call(&mut server, "add_data_disk", json!({"id":id,"gib":1}));
    assert_eq!(added["result"]["isError"], true, "{added}");
    assert!(engine.data_disks(machine).is_err() || added.to_string().contains("system disk"), "{added}");
    let missing = call(&mut server, "remove_data_disk", json!({"id":id,"disk":id,"confirm":true}));
    assert!(missing.to_string().contains("no data disk"), "{missing}");
    // A bundle is written once, inside the write root, and never replaces a file.
    let bundle = data(&call(&mut server, "support_bundle", json!({"file":path("out/bundle.zip")})));
    assert!(!bundle["files"].as_array().unwrap().is_empty());
    assert!(dir.path().join("out/bundle.zip").is_file());
    assert_eq!(call(&mut server, "support_bundle", json!({"file":path("out/bundle.zip")}))["result"]["isError"], true);
    assert_eq!(dir.path().join("outside").read_dir().unwrap().count(), 1);
    assert!(!dir.path().join("in/bundle.zip").exists() && !dir.path().join("in/copy.vmdk").exists());
}
