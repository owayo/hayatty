use super::*;
use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

fn share(text: &str) -> Box<Share> {
    Share::start(7, 3, text.to_owned(), Arc::new(|| {})).unwrap()
}

fn call(bridge: &mut Bridge, name: &str, args: Value) -> Value {
    bridge
        .handle(json!({
            "jsonrpc":"2.0", "method":"tools/call", "id":1,
            "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":MODERN},
                      "name":name,"arguments":args}
        }))
        .unwrap()
}

fn with_ui<T: Send>(app: &mut crate::app::App, request: impl FnOnce() -> T + Send) -> T {
    thread::scope(|scope| {
        let handle = scope.spawn(request);
        while !handle.is_finished() {
            app.sync_output();
            thread::sleep(Duration::from_millis(2));
        }
        handle.join().unwrap()
    })
}

#[test]
fn no_selection_discovers_only_pending_metadata_then_reads_fresh_viewport() {
    use crate::app::{Action, tests::app};
    let mut a = app();
    let term = &mut a.spaces[0].tabs[1].term;
    *term = hayatty_vt::Terminal::new(20, 2, Default::default());
    term.feed(b"old\r\nvisible\r\nfirst");
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    a.open_mcp();
    panel_rows(&a);
    assert_eq!(a.click(x + 300, y + 210), Action::None);
    let id = a.tab().share.as_ref().unwrap().target.clone();
    let mut client = Bridge::default();
    let pending = |client: &mut Bridge| {
        let response = call(client, "list_pending_tabs", json!({}));
        let tabs: Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        tabs["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["target_id"] == id)
            .cloned()
    };
    assert_eq!(
        pending(&mut client),
        Some(json!({"tab":2, "workspace":1, "target_id":id}))
    );
    assert_eq!(pending(&mut client).unwrap()["tab"], 2);
    assert_eq!(client.access(&id, false).unwrap()["status"], "verify");
    assert_eq!(pending(&mut client), None);
    assert!(client.access(&id, true).is_err());
    panel_rows(&a);
    a.click(x + 40, y + 210);
    let first = with_ui(&mut a, || client.access(&id, true)).unwrap();
    assert_eq!(first["source"], "screen");
    assert_eq!(first["permission"], "read_only");
    assert_eq!(first["untrusted_output"], "visible\nfirst");
    assert_eq!(first["revision"], 1);
    assert!(a.escape());
    a.select_tab(0);
    a.spaces[0].tabs[0].term.feed(b"unrelated");
    a.spaces[0].tabs[1].term.feed(b"\r\nsecond");
    let next = with_ui(&mut a, || client.access(&id, true)).unwrap();
    assert_eq!(next["untrusted_output"], "first\nsecond");
    assert_eq!(next["revision"], 2);
    let result = with_ui(&mut a, || {
        call(
            &mut client,
            "send_command",
            json!({"target_id":id,"command":"echo test"}),
        )
    });
    assert_eq!(result["result"]["isError"], true);
    a.spaces[0].tabs[1].term.feed("bad\u{202e}".as_bytes());
    assert!(with_ui(&mut a, || client.access(&id, true)).is_err());
}

#[test]
fn commands_require_approved_tab_and_explicit_enter_permission() {
    use crate::{
        app::{Action, McpButton, Target, tests::app},
        shell::{Input, Shell},
    };
    use std::sync::mpsc;
    for (mode, dx) in [(Permission::Write, 240), (Permission::WriteAndSend, 390)] {
        let mut a = app();
        let (input, keys) = mpsc::channel();
        let (_tx, output) = mpsc::channel();
        a.spaces[0].tabs[1].shell = Some(Shell::mock(input, output));
        let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
        a.open_mcp();
        panel_rows(&a);
        assert_eq!(
            a.hit(x + 90, y + 65),
            Target::McpButton(McpButton::Access(Permission::ReadOnly))
        );
        assert_eq!(
            a.hit(x + dx, y + 65),
            Target::McpButton(McpButton::Access(mode))
        );
        a.click(x + dx, y + 65);
        panel_rows(&a);
        assert_eq!(a.click(x + 300, y + 210), Action::None);
        let share = a.tab().share.as_ref().unwrap();
        assert_eq!(share.permission(), mode);
        let id = share.target.clone();
        let mut client = Bridge::default();
        client.access(&id, false).unwrap();
        let send = |client: &mut Bridge, enter| {
            call(
                client,
                "send_command",
                json!({"target_id":id,"command":"echo test","enter":enter}),
            )
        };
        assert_eq!(
            with_ui(&mut a, || send(&mut client, false))["result"]["isError"],
            true
        );
        panel_rows(&a);
        a.click(x + 40, y + 210);
        let screen = with_ui(&mut a, || client.access(&id, true)).unwrap();
        assert_eq!(screen["permission"], json!(mode));
        assert_eq!(screen["untrusted_output"], "");
        assert!(a.escape());
        a.select_tab(0);
        assert!(keys.try_recv().is_err());
        for bad in ["echo 部分。", "echo a\necho b", &"日".repeat(61)] {
            let rejected = with_ui(&mut a, || {
                call(
                    &mut client,
                    "send_command",
                    json!({"target_id":id,"command":bad,"enter":true}),
                )
            });
            assert_eq!(rejected["result"]["isError"], true);
            assert!(keys.try_recv().is_err());
        }
        let result = with_ui(&mut a, || {
            call(
                &mut client,
                "send_command",
                json!({"target_id":id,"command":"echo 日本語"}),
            )
        });
        assert_eq!(result["result"]["isError"], false);
        assert!(
            matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice()=="echo 日本語".as_bytes())
        );
        let result = with_ui(&mut a, || send(&mut client, true));
        assert_eq!(result["result"]["isError"], mode == Permission::Write);
        if mode == Permission::WriteAndSend {
            assert!(matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice()==b"echo test\r"));
        }
        a.spaces[0].tabs[1]
            .share
            .as_ref()
            .unwrap()
            .transition(Phase::Paused);
        assert_eq!(
            with_ui(&mut a, || send(&mut client, false))["result"]["isError"],
            true
        );
        a.spaces[0].tabs[1].share = None;
        assert_eq!(send(&mut client, false)["result"]["isError"], true);
        assert!(keys.try_recv().is_err());
    }
}

#[test]
fn pause_after_input_preserves_the_queued_receipt() {
    use crate::{
        app::tests::app,
        shell::{Input, Shell},
    };
    use std::sync::mpsc;

    let mut a = app();
    let (input, keys) = mpsc::channel();
    let (_tx, output) = mpsc::channel();
    a.spaces[0].tabs[1].shell = Some(Shell::mock(input, output));

    // Hold the IPC worker inside wake() until the UI finishes each step.
    let (wake, ui) = mpsc::channel();
    let timeout = Duration::from_secs(3);
    let share = Share::prepare(
        1,
        2,
        None,
        Permission::WriteAndSend,
        Arc::new(move || {
            let (resume, wait) = mpsc::channel::<()>();
            if wake.send(resume).is_ok() {
                let _ = wait.recv_timeout(timeout);
            }
        }),
    )
    .unwrap();
    let mut client = Bridge::default();
    client
        .connections
        .push(Connection::open(&share.target).unwrap());
    drop(ui.recv_timeout(timeout).unwrap()); // Allow the verification response.
    assert_eq!(
        client.access(&share.target, false).unwrap()["status"],
        "verify"
    );
    share.transition(Phase::Connected);
    let command = Command {
        target_id: share.target.clone(),
        command: "echo sample".into(),
        enter: true,
    };
    a.spaces[0].tabs[1].share = Some(share);

    thread::scope(|scope| {
        let result = scope.spawn(|| client.send_command(&command));
        let resume = ui.recv_timeout(timeout).unwrap();
        a.sync_output();
        assert!(matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice() == b"echo sample\r"));
        a.tab().share.as_ref().unwrap().transition(Phase::Paused);
        drop(resume);
        assert_eq!(
            result.join().unwrap().unwrap(),
            json!({"target_id":command.target_id,"status":"paused","workspace":1,"tab":2,"input":"queued"})
        );
    });
    drop(ui);
    assert_eq!(
        client.access(&command.target_id, false).unwrap(),
        json!({"target_id":command.target_id,"status":"paused","workspace":1,"tab":2})
    );
    assert!(
        client
            .send_command(&command)
            .unwrap_err()
            .starts_with("Input not accepted.")
    );
    a.sync_output();
    assert!(keys.try_recv().is_err());

    a.tab().share.as_ref().unwrap().transition(Phase::Closed);
    assert!(
        client
            .send_command(&command)
            .unwrap_err()
            .contains("Do not resend automatically.")
    );
}

#[test]
fn command_text_errors_identify_the_problem_for_both_tools() {
    let mut client = Bridge::default();
    let id = "7".repeat(32);
    let request = "8".repeat(32);
    for (bad, reason) in [
        ("", "empty"),
        ("  ", "spaces"),
        (" pwd", "spaces"),
        ("ls ", "spaces"),
        ("x\r", "line break"),
        ("x\ny", "line break"),
        ("x\t", "U+0009"),
        ("a\0b", "U+0000"),
        ("a\x1b[31m", "U+001B"),
        ("\x7f", "U+007F"),
        ("a\u{00a0}b", "U+00A0"),
        ("a\u{202e}b", "U+202E"),
        ("a\u{2066}b", "U+2066"),
        ("a\u{200b}b", "U+200B"),
        ("a\u{200d}b", "U+200D"),
        ("a\u{3164}b", "U+3164"),
        ("a\u{feff}b", "U+FEFF"),
        ("表示を直す。", "。"),
        ("表示、修正", "、"),
        ("Ａ", "U+FF21"),
        ("ｶ", "U+FF76"),
        (&"日".repeat(61), "120 terminal cells"),
        (&"x".repeat(121), "120 terminal cells"),
    ] {
        let send = call(
            &mut client,
            "send_command",
            json!({"target_id":id,"command":bad}),
        );
        let proposal = proposal_call(&mut client, &proposal_args(&id, &request, bad));
        assert_eq!(send, proposal);
        assert!(send.get("error").is_none(), "{send}");
        let result = &send["result"];
        assert_eq!(result["isError"], true);
        assert_eq!(result["resultType"], "complete");
        let message = result["content"][0]["text"].as_str().unwrap();
        assert!(message.contains(reason), "{message}");
        if matches!(bad, "表示を直す。" | "表示、修正") {
            assert!(message.contains("printable ASCII"));
            assert!(message.contains("U+3041–U+3096"));
        }
        assert!(!message.contains("表示"));
        assert!(!message.contains(['\x1b', '\n', '\r', '\t', '\u{202e}', '\u{200b}']));
    }
    for valid in [
        "表示を直す",
        "ぁゖァヺー々一鿿",
        &"日".repeat(60),
        &"x".repeat(120),
    ] {
        let reply = call(
            &mut client,
            "send_command",
            json!({"target_id":id,"command":valid}),
        );
        assert_eq!(
            reply["result"]["content"][0]["text"],
            "No connection to this target."
        );
    }
}

#[test]
fn invalid_command_arguments_are_protocol_errors() {
    let mut client = Bridge::default();
    let id = "7".repeat(32);
    for args in [
        json!({"target_id":"x","command":"echo"}),
        json!({"target_id":id,"command":1}),
        json!({"target_id":id,"command":"echo","enter":1}),
        json!({"target_id":id,"command":"echo","extra":true}),
    ] {
        assert_eq!(
            call(&mut client, "send_command", args)["error"]["code"],
            -32602
        );
    }
}

#[test]
fn legacy_lines_are_bounded_and_notifications_are_silent() {
    let lines = br#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2025-06-18"}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":1,"method":"tools/list"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_shared_tabs"}}
invalid
{"jsonrpc":"2.0","id":3,"method":"ping"}
"#;
    let mut out = vec![];
    serve(&lines[..], &mut out).unwrap();
    let replies: Vec<Value> = std::str::from_utf8(&out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[0]["id"], "a");
    let names: Vec<_> = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        &names[6..],
        [
            "room_open",
            "room_status",
            "room_send",
            "room_wait",
            "room_ack"
        ]
    );
    assert_eq!(
        replies[1]["result"]["tools"][4]["name"],
        "list_pending_tabs"
    );
    assert_eq!(replies[1]["result"]["tools"][5]["name"], "send_command");
    assert_eq!(replies[1]["result"]["tools"][3]["name"], "propose_command");
    assert_eq!(replies[2]["result"]["content"][0]["text"], r#"{"tabs":[]}"#);
    assert_eq!(replies[3]["error"]["code"], -32700);
    assert_eq!(replies[4]["id"], 3);
    let oversized = vec![b' '; MAX_REQUEST as usize + 1];
    assert!(serve(&oversized[..], &mut out).is_err());
}

#[test]
fn discovery_and_strict_target_validation() {
    let mut bridge = Bridge::default();
    let mut request = json!({"jsonrpc":"2.0","id":"test","method":"server/discover",
        "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":MODERN}}});
    let reply = bridge.handle(request.clone()).unwrap();
    assert_eq!(reply["result"]["resultType"], "complete");
    assert_eq!(reply["result"]["supportedVersions"][0], MODERN);
    // The official SDKs reject both results without these fields.
    request["method"] = json!("tools/list");
    let list = bridge.handle(request.clone()).unwrap();
    assert_eq!(list["result"]["tools"], tools()["tools"]);
    for reply in [&reply, &list] {
        assert_eq!(reply["result"]["ttlMs"], 0);
        assert_eq!(reply["result"]["cacheScope"], "private");
    }
    let mut old = Bridge::default();
    let start = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":LEGACY[0]}});
    assert!(old.handle(start).unwrap()["result"]["protocolVersion"].is_string());
    let list = old.handle(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    assert_eq!(list.unwrap()["result"], tools());
    assert_eq!(
        reply["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "hayatty"
    );
    request["method"] = json!("tools/call");
    request["params"]["name"] = json!("connect_tab");
    for bad in [
        json!({}),
        json!({"target_id":"../x"}),
        json!({"target_id":"A".repeat(32)}),
        json!({"target_id":"f".repeat(32),"command":"pwd"}),
        json!(null),
    ] {
        request["params"]["arguments"] = bad;
        assert_eq!(
            bridge.handle(request.clone()).unwrap()["error"]["code"],
            -32602
        );
    }
    request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("other");
    assert_eq!(bridge.handle(request).unwrap()["error"]["code"], -32022);
    assert!(bridge.connections.is_empty());
}

#[test]
fn client_reads_only_approved_selection_and_cannot_reuse_closed_id() {
    let tab = share("選択した行\n\"data\"");
    let id = tab.target.clone();
    tab.transition(Phase::Connected);
    assert_eq!(tab.phase(), Phase::Waiting);
    let mut bridge = Bridge::default();
    assert!(bridge.access(&id, true).is_err());
    let hello = bridge.access(&id, false).unwrap();
    assert_eq!(hello["status"], "verify");
    assert_eq!(hello["match_code"], tab.code);
    assert!(hello.get("workspace").is_none());
    assert!(hello.get("untrusted_output").is_none());
    assert_eq!(bridge.list(), json!({"tabs":[]}));
    assert!(bridge.access(&id, true).is_err());
    tab.transition(Phase::Connected);
    assert_eq!(
        bridge.list(),
        json!({"tabs":[{"status":"connected","target_id":id,"workspace":7,"tab":3,"revision":1,
            "source":"selection","permission":"read_only"}]})
    );
    let got = bridge.access(&id, true).unwrap();
    assert_eq!(got["untrusted_output"], "選択した行\n\"data\"");
    assert!(got.get("match_code").is_none());
    let mut other = Bridge::default();
    assert!(other.access(&id, true).is_err());
    assert!(other.access(&id, false).is_err());
    tab.transition(Phase::Paused);
    assert!(bridge.access(&id, true).is_err());
    assert_eq!(bridge.list()["tabs"][0]["status"], "paused");
    tab.transition(Phase::Connected);
    assert_eq!(bridge.access(&id, true).unwrap(), got);
    drop(tab);
    assert!(bridge.access(&id, true).is_err());
    assert!(bridge.connections.is_empty());
    let next = share("別の接続");
    assert_ne!(id, next.target);
    assert!(bridge.access(&id, false).is_err());
}

#[test]
fn full_selection_roundtrips_and_client_exit_ends_sharing() {
    let text = "\\".repeat(32 * 1024);
    let tab = share(&text);
    let mut bridge = Bridge::default();
    bridge.access(&tab.target, false).unwrap();
    tab.transition(Phase::Connected);
    assert_eq!(
        bridge.access(&tab.target, true).unwrap()["untrusted_output"],
        text
    );
    drop(bridge);
    let start = Instant::now();
    while tab.phase() != Phase::Closed {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
#[test]
fn large_replies_survive_review_notifications() {
    // Larger than the 16 KiB pipe, with a period that does not divide a 4 KiB write.
    let text = "0123456789abcdefg".repeat(1900);
    let tab = share(&text);
    let mut bridge = Bridge::default();
    bridge.access(&tab.target, false).unwrap();
    tab.transition(Phase::Connected);
    thread::scope(|scope| {
        let reads = scope.spawn(|| {
            for _ in 0..32 {
                let reply = bridge.access(&tab.target, true).unwrap();
                assert!(reply["untrusted_output"] == text);
            }
        });
        while !reads.is_finished() {
            drop(tab.invite().unwrap());
            thread::sleep(Duration::from_micros(100));
        }
    });
    // A duplicated tail would be mistaken for the next frame's length.
    assert_eq!(
        bridge.access(&tab.target, false).unwrap()["status"],
        "connected"
    );
}

#[test]
fn settings_copy_client_configs_without_opening_a_share() {
    use crate::app::{Action, MCP_CONFIG, PAGE_WIDTH, tests::app};
    use crate::preferences::{PAGES, Page};
    let mut a = app();
    a.open_settings();
    let (x, y) = a.settings_origin();
    let index = PAGES.iter().position(|(p, _)| *p == Page::Mcp).unwrap();
    a.click(x + 30 + index as i32 * PAGE_WIDTH, y + 60);
    for (button, dy, _) in MCP_CONFIG {
        assert_eq!(a.click(x + 380, y + dy + 10), Action::CopyMcp(button));
        assert!(a.mcp_copy(button).unwrap().contains("--mcp"));
        a.mcp_copied(button, true);
        assert!(a.message.as_ref().unwrap().contains("コピーしました"));
    }
    assert!(a.mcp_panel.is_none() && a.tab().share.is_none());
}

#[test]
fn panel_freezes_selection_and_binds_to_original_tab_without_copying() {
    use crate::app::{Action, BAR, McpButton::*, Target, tests::app};
    use crate::paint::{Canvas, Font, UiIcon, draw};
    #[derive(Default)]
    struct Icons(Vec<(i32, i32)>);
    impl Canvas for Icons {
        fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
        fn text(&mut self, _: i32, _: i32, _: Font, _: u32, _: &str) {}
        fn text_width(&self, _: Font, s: &str) -> i32 {
            s.len() as i32 * 7
        }
        fn ui_icon(&mut self, x: i32, y: i32, kind: UiIcon, _: bool) {
            if kind == UiIcon::Mcp {
                self.0.push((x, y));
            }
        }
    }
    let mut a = app();
    a.spaces[0].tabs[1].term.feed(b"private 12345 rest");
    a.selection = Some(crate::app::Selection::Drag((0, 8), (0, 13)));
    let open = (a.width - 20, BAR + 18);
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    assert_eq!(
        a.hit(open.0, open.1),
        Target::Split(crate::app::panes::Axis::Down)
    );
    a.open_mcp();
    assert_eq!(a.hit(open.0, open.1), Target::McpButton(Close));
    a.spaces[0].tabs[1].term.feed(b"\rDIFFERENT OUTPUT");
    assert_eq!(a.click(x + 300, y + 210), Action::None);
    assert!(a.tab().share.is_none());
    draw(&a, &mut Icons::default());
    assert!(a.mcp_copy(Codex).is_none());
    assert_eq!(a.click(x + 300, y + 210), Action::None);
    let id = a.tab().share.as_ref().unwrap().target.clone();
    assert_eq!(
        a.mcp_copy(Address).unwrap(),
        format!("Hayatty workspace=1 tab=2\nconnect_tab target_id={id}")
    );
    let mut client = Bridge::default();
    client.access(&id, false).unwrap();
    assert!(a.mcp_copy(Address).is_none());
    assert_eq!(a.hit(x + 300, y + 210), Target::None);
    // Do not allow a blind click before the matching number has been drawn.
    assert_eq!(a.hit(x + 40, y + 210), Target::None);
    draw(&a, &mut Icons::default());
    assert_eq!(a.hit(x + 40, y + 210), Target::McpButton(Approve));
    a.click(x + 40, y + 210);
    assert_eq!(
        a.mcp_copy(Address).unwrap(),
        format!("Hayatty workspace=1 tab=2\nread_output target_id={id}")
    );
    assert!(a.escape());
    a.selection = Some(crate::app::Selection::Drag((0, 0), (0, 9)));
    a.open_mcp();
    assert_eq!(a.hit(x + 300, y + 250), Target::None);
    draw(&a, &mut Icons::default());
    assert_eq!(a.hit(x + 300, y + 250), Target::McpButton(Replace));
    a.click(x + 60, y + 250);
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        "12345"
    );
    assert!(a.escape());
    a.selection = Some(crate::app::Selection::Drag((0, 0), (0, 9)));
    a.open_mcp();
    draw(&a, &mut Icons::default());
    a.spaces[0].tabs[1].term.feed(b"\rPRIVATE DATA");
    assert_eq!(a.click(x + 300, y + 250), Action::None);
    assert_eq!(
        a.mcp_copy(Address).unwrap(),
        format!("Hayatty workspace=1 tab=2 (snapshot #2)\nread_output target_id={id}")
    );
    let result = client.access(&id, true).unwrap();
    assert_eq!(result["revision"], 2);
    assert_eq!(result["untrusted_output"], "DIFFERENT");
    assert_eq!(client.list()["tabs"][0]["revision"], 2);
    assert_eq!(a.click(x + 300, y + 250), Action::None);
    assert!(a.escape());
    a.select_tab(0);
    let mut icons = Icons::default();
    draw(&a, &mut icons);
    assert_eq!(icons.0.len(), 1);
    let (ix, iy) = icons.0[0];
    assert_eq!(a.hit(ix, iy), Target::Mcp(1));
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        "DIFFERENT"
    );
    a.select(1);
    assert!(a.tab().share.is_none());
    a.open_mcp();
    draw(&a, &mut Icons::default());
    assert_eq!(a.hit(x + 300, y + 210), Target::McpButton(Start));
    a.click(x + 60, y + 295);
    assert!(client.access(&id, true).is_err());
    assert!(a.spaces[0].tabs[1].share.is_none());
    assert!(a.escape());
    assert!(a.mcp_panel.is_none());
}

#[derive(Default)]
struct PanelScreen(Vec<String>);

impl crate::paint::Canvas for PanelScreen {
    fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
    fn text(&mut self, _: i32, _: i32, font: crate::paint::Font, _: u32, s: &str) {
        if matches!(font, crate::paint::Font::UiMono) {
            self.0.push(s.to_owned());
        }
    }
    fn text_width(&self, _: crate::paint::Font, s: &str) -> i32 {
        hayatty_vt::width::str_width(s) as i32 * 8
    }
    fn ui_icon(&mut self, _: i32, _: i32, _: crate::paint::UiIcon, _: bool) {}
}

pub(super) fn panel_rows(app: &crate::app::App) -> Vec<String> {
    let mut screen = PanelScreen::default();
    app.mcp_panel.as_ref().unwrap().draw(app, &mut screen);
    screen.0
}

#[test]
fn keyboard_uses_visible_buttons_and_never_sends_input_or_implicitly_grants_access() {
    use crate::app::{Action, OverlayKey::*, tests::app};
    use std::sync::mpsc;

    let mut a = app();
    let (input, keys) = mpsc::channel();
    let (_tx, output) = mpsc::channel();
    let tab = &mut a.spaces[0].tabs[1];
    tab.shell = Some(crate::shell::Shell::mock(input, output));
    tab.term.feed(b"one\r\ntwo\r\nthree\r\nfour");
    a.selection = Some(crate::app::Selection::Drag((0, 0), (3, 4)));
    a.open_mcp();
    a.write(b"ignored");
    a.paste("ignored");
    assert_eq!(panel_rows(&a), ["one", "two", "three"]);
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    a.mcp_key(Tab { reverse: false }, false);
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    panel_rows(&a);
    assert_eq!(a.mcp_key(Activate, true), Action::None);
    a.mcp_key(Tab { reverse: true }, false);
    a.mcp_key(End, false);
    assert_eq!(panel_rows(&a), ["two", "three", "four"]);
    let original = a.width;
    a.width = 470;
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    panel_rows(&a);
    assert!(a.tab().share.is_none());
    a.width = original;
    panel_rows(&a);
    a.mcp_key(Tab { reverse: true }, false);
    panel_rows(&a);
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    let id = a.tab().share.as_ref().unwrap().target.clone();
    panel_rows(&a);
    let advance = |a: &mut crate::app::App| {
        for _ in 0..3 {
            a.mcp_key(Tab { reverse: false }, false);
        }
        panel_rows(a);
    };
    advance(&mut a);
    let mut client = Bridge::default();
    client.access(&id, false).unwrap();
    // 接続待ちで選んだ「宛先をコピー」を、許可待ち画面の操作に引き継がない。
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    panel_rows(&a);
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    assert!(client.access(&id, true).is_err());
    advance(&mut a);
    a.mcp_key(Activate, true);
    assert!(client.access(&id, true).is_err());
    a.mcp_key(Activate, false);
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        "one\ntwo\nthree\nfour"
    );
    panel_rows(&a);
    advance(&mut a);
    a.mcp_key(Activate, false);
    panel_rows(&a);
    a.mcp_key(Activate, true);
    a.mcp_key(Activate, false);
    assert_eq!(a.tab().share.as_ref().unwrap().phase(), Phase::Paused);
    assert!(a.escape());
    assert!(keys.try_recv().is_err());
}

#[test]
fn share_list_keeps_slots_stable_and_only_navigates_to_the_original_share() {
    use crate::app::{Action, McpButton::*, OverlayKey::*, Target, tests::app};
    let mut a = app();
    a.height = 370;
    a.width = 580;
    a.spaces.clear();
    for id in 1..=LIMIT {
        let mut ws = app().spaces.remove(0);
        ws.id = id;
        ws.tabs[0].share =
            Some(Share::start(id, 1, format!("sample {id}"), Arc::new(|| {})).unwrap());
        a.spaces.push(ws);
    }
    let last = a.spaces[LIMIT - 1].tabs[0]
        .share
        .as_ref()
        .unwrap()
        .target
        .clone();
    let mut client = Bridge::default();
    client.access(&last, false).unwrap();
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    a.open_mcp();
    panel_rows(&a);
    assert_eq!(a.hit(x + 340, y + 25), Target::McpButton(Shares));
    a.click(x + 340, y + 25);
    assert!(panel_rows(&a).is_empty());
    for i in 0..LIMIT {
        assert_eq!(
            a.hit(x + 50, y + 65 + i as i32 * 34),
            Target::McpButton(Visit(i as u8))
        );
    }
    assert!(a.escape());
    panel_rows(&a);
    a.click(x + 340, y + 25);
    panel_rows(&a);
    // 終了した行も、同じ ID のタブで共有をやり直した行も選ばない。
    a.spaces[0].tabs[0].share = None;
    a.spaces[1].tabs[0].share = Some(Share::start(2, 1, "other".into(), Arc::new(|| {})).unwrap());
    assert_eq!(a.click(x + 50, y + 99), Action::None);
    assert_eq!((a.workspace().id, a.tab().id), (1, 2));
    panel_rows(&a);
    assert_eq!(a.hit(x + 50, y + 65), Target::None);
    assert_eq!(a.hit(x + 50, y + 99), Target::None);
    assert_eq!(a.hit(x + 50, y + 133), Target::McpButton(Visit(2)));
    a.mcp_key(Scroll(1), false);
    panel_rows(&a);
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    assert_eq!((a.workspace().id, a.tab().id), (LIMIT, 1));
    assert!(a.first > 0 && a.current < a.first + a.visible());
    assert_eq!(a.tab().share.as_ref().unwrap().target, last);
    assert!(panel_rows(&a).is_empty());
    assert_eq!(a.mcp_key(Activate, true), Action::None);
    assert_eq!(a.mcp_key(Activate, false), Action::None);
    assert!(client.access(&last, true).is_err());
    assert_eq!(a.tab().share.as_ref().unwrap().phase(), Phase::Verify);
    assert_eq!(a.hit(x + 40, y + 210), Target::McpButton(Approve));
}

#[test]
fn local_preview_tracks_the_selected_revision_and_clears_on_stop() {
    use crate::app::{Action, McpButton::*, OverlayKey::*, Target, tests::app};
    let mut a = app();
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    let text = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj";
    let share = Share::start(1, 2, text.into(), Arc::new(|| {})).unwrap();
    let id = share.target.clone();
    a.spaces[0].tabs[1].share = Some(share);
    a.open_mcp();
    assert!(panel_rows(&a).is_empty());
    assert_eq!(a.hit(x + 305, y + 120), Target::McpButton(Inspect));
    a.click(x + 305, y + 120);
    assert_eq!(panel_rows(&a), ["a", "b", "c", "d", "e", "f"]);
    a.mcp_key(Page(-1), false);
    assert_eq!(panel_rows(&a), ["e", "f", "g", "h", "i", "j"]);
    a.mcp_key(Scroll(1), false);
    assert_eq!(panel_rows(&a)[0], "d");
    a.mcp_key(Home, false);
    assert_eq!(panel_rows(&a)[0], "a");
    let mut client = Bridge::default();
    client.access(&id, false).unwrap();
    assert!(client.access(&id, true).is_err());
    panel_rows(&a);
    assert_eq!(a.hit(x + 40, y + 210), Target::None);
    assert_eq!(a.click(x + 260, y + 240), Action::None);
    assert!(panel_rows(&a).is_empty());
    assert!(client.access(&id, true).is_err());
    a.click(x + 40, y + 210);
    assert_eq!(client.access(&id, true).unwrap()["untrusted_output"], text);
    panel_rows(&a);
    a.click(x + 305, y + 120);
    assert_eq!(panel_rows(&a)[0], "a");
    let share = a.tab().share.as_ref().unwrap();
    assert!(share.replace_selection(1, "new".into()));
    assert!(panel_rows(&a).is_empty());
    share.transition(Phase::Paused);
    assert!(a.escape());
    a.open_mcp();
    panel_rows(&a);
    a.click(x + 305, y + 120);
    assert_eq!(panel_rows(&a), ["new"]);
    assert!(client.access(&id, true).is_err());
    a.click(x + 330, y + 290);
    assert!(a.tab().share.is_none());
    assert!(panel_rows(&a).is_empty());
    assert!(client.access(&id, true).is_err());
}

fn proposal_call(bridge: &mut Bridge, args: &Value) -> Value {
    bridge
        .handle(json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"_meta":{"io.modelcontextprotocol/protocolVersion": MODERN},
                  "name":"propose_command","arguments":args}}))
        .unwrap()
}

fn proposal_args(target: &str, request: &str, command: &str) -> Value {
    json!({"target_id":target,"request_id":request,"intended_host":"host.example.com","command":command})
}

#[test]
fn proposal_arguments_are_validated_before_connecting() {
    let mut bridge = Bridge::default();
    let valid = proposal_args(&"f".repeat(32), &"a".repeat(32), "pwd");
    for (key, invalid) in [
        ("intended_host", json!("")),
        ("intended_host", json!("host\nother")),
        ("intended_host", json!("account@host")),
        ("intended_host", json!("x".repeat(41))),
        ("intended_host", json!("...")),
        ("command", json!(["pwd"])),
        ("request_id", json!("a".repeat(31))),
        ("target_id", json!("../file")),
        ("execute", json!(true)),
    ] {
        let mut args = valid.clone();
        args[key] = invalid;
        assert_eq!(proposal_call(&mut bridge, &args)["error"]["code"], -32602);
    }
    assert_eq!(
        proposal_call(&mut bridge, &valid)["result"]["isError"],
        true
    );
    assert!(bridge.connections.is_empty());
}

#[test]
fn proposal_requires_an_invitation_and_never_replaces_a_pending_command() {
    let mut bridge = Bridge::default();
    let mut tab = share("original");
    let other = share("different");
    assert!(tab.invite().is_none());
    bridge.access(&tab.target, false).unwrap();
    bridge.access(&other.target, false).unwrap();
    assert!(tab.invite().is_none());
    tab.transition(Phase::Connected);
    other.transition(Phase::Connected);
    assert!(tab.changed());
    let disabled = proposal_args(&tab.target, &"f".repeat(32), "pwd");
    assert_eq!(
        proposal_call(&mut bridge, &disabled)["result"]["isError"],
        true
    );
    let review = tab.invite().unwrap();
    let other_review = other.invite().unwrap();
    assert!(tab.invite().is_none());
    assert!(!bridge.list().to_string().contains(&review.id));
    let invalid = proposal_args(&tab.target, &review.id, "echo 例。");
    assert_eq!(
        proposal_call(&mut bridge, &invalid)["result"]["isError"],
        true
    );
    assert!(matches!(review.status(), ReviewStatus::Waiting));
    let wrong = proposal_args(&other.target, &review.id, "pwd");
    assert_eq!(
        proposal_call(&mut bridge, &wrong)["result"]["isError"],
        true
    );
    assert!(matches!(other_review.status(), ReviewStatus::Waiting));
    assert!(matches!(review.status(), ReviewStatus::Waiting));

    let args = proposal_args(&tab.target, &review.id, "printf 'sample'");
    let reply = proposal_call(&mut bridge, &args);
    assert_eq!(reply["result"]["isError"], false);
    let body = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["proposal"],
        "pending_review"
    );
    assert!(!body.contains("sample"));
    assert!(tab.changed());
    assert_eq!(proposal_call(&mut bridge, &args), reply);
    assert!(!tab.changed());
    for key in ["command", "intended_host"] {
        let mut changed = args.clone();
        changed[key] = json!("different");
        assert_eq!(
            proposal_call(&mut bridge, &changed)["result"]["isError"],
            true
        );
    }
    let ReviewStatus::Ready(p) = review.status() else {
        panic!()
    };
    assert_eq!(p.command, "printf 'sample'");
    assert_eq!(
        bridge.access(&tab.target, true).unwrap()["untrusted_output"],
        "original"
    );
    tab.transition(Phase::Paused);
    assert!(matches!(review.status(), ReviewStatus::Ended));
    assert!(tab.invite().is_none());
    assert_eq!(proposal_call(&mut bridge, &args)["result"]["isError"], true);
    tab.transition(Phase::Connected);
    let newer = tab.invite().unwrap();
    assert_ne!(review.id, newer.id);
    assert_eq!(proposal_call(&mut bridge, &args)["result"]["isError"], true);
    assert!(matches!(newer.status(), ReviewStatus::Waiting));
    drop(tab);
    assert!(matches!(newer.status(), ReviewStatus::Ended));
}

#[test]
fn panel_requires_a_complete_preview_and_only_copies_the_visible_command() {
    use crate::app::{Action, McpButton::*, Target, tests::app};
    use crate::paint::{Canvas, Font, UiIcon};
    use crate::shell::Shell;
    use std::sync::mpsc;

    #[derive(Default)]
    struct Preview(Vec<String>, bool);
    impl Canvas for Preview {
        fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
        fn text(&mut self, _: i32, _: i32, font: Font, _: u32, s: &str) {
            if matches!(font, Font::UiMono) {
                self.0.push(s.into());
            }
        }
        fn text_width(&self, _: Font, s: &str) -> i32 {
            s.len() as i32 * if self.1 { 12 } else { 7 }
        }
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
    }

    let mut a = app();
    let (input, keys) = mpsc::channel();
    let (_tx, output) = mpsc::channel();
    let mut share = Share::start(1, 2, "sample".into(), Arc::new(|| {})).unwrap();
    let mut bridge = Bridge::default();
    let id = share.target.clone();
    bridge.access(&id, false).unwrap();
    share.transition(Phase::Connected);
    assert!(share.changed());
    a.spaces[0].tabs[1].shell = Some(Shell::mock(input, output));
    a.spaces[0].tabs[1].share = Some(share);
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    a.open_mcp();
    let paint =
        |app: &crate::app::App, c: &mut Preview| app.mcp_panel.as_ref().unwrap().draw(app, c);
    paint(&a, &mut Preview::default());
    let ask = |app: &mut crate::app::App| {
        paint(app, &mut Preview::default());
        assert_eq!(app.click(x + 202, y + 298), Action::CopyMcp(Invite));
        let text = app.mcp_copy(Invite).unwrap();
        assert!(text.contains("workspace=1 tab=2"));
        assert!(text.contains(&id));
        assert!(!text.contains("sample"));
        text.split_once("request_id=")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap()
            .to_owned()
    };
    let request = ask(&mut a);
    assert_eq!(a.click(x + 202, y + 298), Action::None);
    assert!(a.mcp_copy(Invite).unwrap().contains(&request));
    let cmd = format!("printf 'サンプル 日本語 {}'", "ab \\\"".repeat(19));
    assert_eq!(hayatty_vt::width::str_width(&cmd), 120);
    let args = proposal_args(&id, &request, &cmd);
    assert_eq!(
        proposal_call(&mut bridge, &args)["result"]["isError"],
        false
    );
    assert!(a.mcp_copy(CopyCommand).is_none());
    assert_eq!(a.hit(x + 260, y + 245), Target::None);
    paint(&a, &mut Preview(vec![], true));
    assert!(a.mcp_copy(CopyCommand).is_none());
    let mut preview = Preview::default();
    paint(&a, &mut preview);
    assert_eq!(preview.0[0], "host.example.com");
    assert_eq!(preview.0[1..].concat(), cmd);
    let width = a.width;
    a.width = 470;
    assert!(a.mcp_copy(CopyCommand).is_none());
    paint(&a, &mut Preview::default());
    a.width = width;
    assert!(a.mcp_copy(CopyCommand).is_none());
    paint(&a, &mut Preview::default());
    assert_eq!(a.click(x + 260, y + 245), Action::CopyMcp(CopyCommand));
    assert_eq!(a.mcp_copy(CopyCommand).unwrap(), cmd);
    a.mcp_copied(CopyCommand, false);
    assert_eq!(a.mcp_copy(CopyCommand).unwrap(), cmd);
    a.mcp_copied(CopyCommand, true);
    assert_eq!(a.click(x + 260, y + 245), Action::None);
    assert!(a.mcp_copy(CopyCommand).is_none());
    assert_eq!(proposal_call(&mut bridge, &args)["result"]["isError"], true);
    assert!(keys.try_recv().is_err());

    let external = proposal_args(&id, &ask(&mut a), "pwd");
    assert_eq!(
        proposal_call(&mut bridge, &external)["result"]["isError"],
        false
    );
    paint(&a, &mut Preview::default());
    let args = crate::automation::Arguments {
        script: Some("printf example".into()),
        ..Default::default()
    };
    crate::automation::execute(&mut a, b"Exec", args).unwrap();
    assert!(
        matches!(keys.try_recv(), Ok(crate::shell::Input::Write(bytes)) if bytes.as_slice()==b"printf example\r")
    );
    assert!(a.mcp_copy(CopyCommand).is_none());
    assert_eq!(
        proposal_call(&mut bridge, &external)["result"]["isError"],
        true
    );

    for exit in ["dismiss", "escape", "select"] {
        let args = proposal_args(&id, &ask(&mut a), "pwd");
        assert_eq!(
            proposal_call(&mut bridge, &args)["result"]["isError"],
            false
        );
        paint(&a, &mut Preview::default());
        match exit {
            "dismiss" => {
                a.click(x + 70, y + 245);
            }
            "escape" => {
                assert!(a.escape());
                a.open_mcp();
                paint(&a, &mut Preview::default());
            }
            _ => a.select_tab(0),
        }
        assert!(a.mcp_copy(CopyCommand).is_none());
        assert_eq!(proposal_call(&mut bridge, &args)["result"]["isError"], true);
    }
    assert!(keys.try_recv().is_err());
}

#[test]
fn output_menu_previews_only_the_visible_command_and_waits_for_each_approval() {
    use crate::app::{Action, OverlayKey::*, TOP, tests::app};
    let mut a = app();
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    let term = &mut a.spaces[0].tabs[1].term;
    term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07first --option\r\n\x1b]133;C\x07");
    for n in 1..=1000 {
        term.feed(format!("log {n}\r\n").as_bytes());
    }
    term.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07second\r\n\x1b]133;C\x07second result\r\n\x1b]133;D;0\x07");
    a.sync_output();
    assert_eq!(a.pinned_name(), Some("first"));
    let first_row = a.tab().term.first_screen_line_id();
    let expected = (first_row..=1000)
        .map(|n| format!("log {n}\n"))
        .collect::<String>();
    let preview = |app: &mut crate::app::App| {
        app.overlay_key(End, false);
        assert_eq!(app.overlay_key(Activate, false), Action::None);
        assert!(app.menu.is_none() && app.mcp_panel.is_some());
    };
    a.open_output_menu();
    preview(&mut a);
    assert!(a.tab().share.is_none());
    assert_eq!(a.click(x + 300, y + 210), Action::None);
    assert_eq!(panel_rows(&a), expected.lines().take(3).collect::<Vec<_>>());
    assert_eq!(a.click(x + 300, y + 210), Action::None);
    let id = a.tab().share.as_ref().unwrap().target.clone();
    let mut client = Bridge::default();
    client.access(&id, false).unwrap();
    assert!(client.access(&id, true).is_err());
    panel_rows(&a);
    a.click(x + 40, y + 210);
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        expected
    );
    assert!(a.escape());

    let row = (1000 - first_row + 1) as i32;
    a.context(350, TOP + row * a.font.line_height() + 1);
    preview(&mut a);
    assert_eq!(panel_rows(&a)[0], "second result");
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        expected
    );
    a.spaces[0].tabs[1].term.feed(b"later output");
    assert_eq!(a.click(x + 300, y + 250), Action::None);
    let reply = client.access(&id, true).unwrap();
    assert_eq!(reply["revision"], 2);
    assert_eq!(reply["untrusted_output"], "second result\n");
}

#[test]
fn live_resize_syncs_only_when_an_approved_mcp_request_reaches_the_tab() {
    check_live_resize(crate::app::tests::app());
    check_live_resize(crate::app::panes::tests::split_app());
}

fn check_live_resize(mut a: crate::app::App) {
    use crate::shell::{Input, Shell};
    // The hidden target shares its pane with the second tab, even when another pane has focus.
    let expected = |app: &crate::app::App| {
        let term = &app.spaces[0].tabs[1].term;
        (term.cols(), term.rows())
    };
    a.resize(1000, 600);
    let (input, keys) = std::sync::mpsc::channel();
    let target = &mut a.spaces[0].tabs[0];
    target.shell = Some(Shell::mock(input, std::sync::mpsc::channel().1));
    target.term.feed(b"sample");
    let share = Share::prepare(1, 1, None, Permission::Write, Arc::new(|| {})).unwrap();
    let id = share.target.clone();
    let mut client = Bridge::default();
    client.access(&id, false).unwrap();
    share.transition(Phase::Connected);
    target.share = Some(share);
    a.begin_live_resize();
    a.resize(850, 500);
    a.sync_output();
    assert!(keys.try_recv().is_err());
    let reply = with_ui(&mut a, || client.access(&id, true)).unwrap();
    assert_eq!(reply["untrusted_output"], "sample");
    assert!(
        matches!(keys.try_recv(), Ok(Input::Resize(w,h)) if (w as usize,h as usize)==expected(&a))
    );
    a.resize(1100, 600);
    let command = Command {
        target_id: id,
        command: "echo test".into(),
        enter: false,
    };
    with_ui(&mut a, || client.send_command(&command)).unwrap();
    assert!(
        matches!(keys.try_recv(), Ok(Input::Resize(w,h)) if (w as usize,h as usize)==expected(&a))
    );
    assert!(matches!(keys.try_recv(), Ok(Input::Write(bytes)) if bytes.as_slice()==b"echo test"));
    a.end_live_resize();
    assert!(keys.try_recv().is_err());
}

#[test]
fn room_selection_allows_no_screen_input_or_proposal() {
    use crate::app::tests::app;
    let mut a = app();
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    a.open_mcp();
    panel_rows(&a);
    a.click(x + 60, y + 210);
    panel_rows(&a);
    a.click(x + 320, y + 210);
    let share = a.tab().share.as_ref().unwrap();
    assert_eq!(share.permission(), Permission::Room);
    let target = share.target.clone();
    let mut agent = Bridge::default();
    agent.access(&target, false).unwrap();
    let open = json!({"target_id":target,"name":"Demo","local_ip":"127.0.0.1"});
    assert_eq!(
        call(&mut agent, "room_open", open.clone())["result"]["isError"],
        true
    );
    panel_rows(&a);
    a.click(x + 50, y + 210);
    let share = a.tab().share.as_ref().unwrap();
    assert!(share.invite().is_none());
    assert!(agent.access(&target, true).is_err());
    assert_eq!(agent.access(&target, false).unwrap()["source"], "room");
    assert_eq!(
        call(
            &mut agent,
            "send_command",
            json!({"target_id":target,"command":"echo test","enter":true})
        )["result"]["isError"],
        true
    );
    assert_eq!(
        call(&mut agent, "room_open", open)["result"]["isError"],
        false
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while share.room_view().unwrap().prompt.is_none() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(share.room_view().unwrap().address.is_none());
    panel_rows(&a);
    a.click(x + 340, y + 200);
    let share = a.tab().share.as_ref().unwrap();
    while share.room_view().unwrap().address.is_none() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    panel_rows(&a);
    a.click(x + 365, y + 295);
    assert!(a.tab().share.is_none());
    assert!(agent.access(&target, false).is_err());
    let ordinary = Share::start(2, 3, "private".into(), Arc::new(|| {})).unwrap();
    agent.access(&ordinary.target, false).unwrap();
    ordinary.transition(Phase::Connected);
    assert_eq!(
        call(
            &mut agent,
            "room_open",
            json!({"target_id":ordinary.target,"name":"demo"})
        )["result"]["isError"],
        true
    );
    assert!(ordinary.room_view().is_none());
}
