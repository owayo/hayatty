use super::*;
use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

fn share(text: &str) -> Box<Share> {
    Share::start(7, 3, text.to_owned(), Arc::new(|| {})).unwrap()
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
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 4);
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
        json!({"tabs":[{"status":"connected","target_id":id,"workspace":7,"tab":3,"revision":1}]})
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

#[test]
fn panel_freezes_selection_copies_only_address_and_binds_to_original_tab() {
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
    a.selection = Some(((0, 8), (0, 13)));
    let open = (a.width - 20, BAR + 18);
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    assert_eq!(a.hit(open.0, open.1), Target::Mcp(1));
    a.click(open.0, open.1);
    a.spaces[0].tabs[1].term.feed(b"\rDIFFERENT OUTPUT");
    assert_eq!(a.click(x + 40, y + 67), Action::CopyMcp(Codex));
    assert!(a.mcp_copy(Codex).unwrap().contains("--mcp"));
    assert_eq!(a.click(x + 300, y + 67), Action::CopyMcp(Claude));
    assert_eq!(a.click(x + 300, y + 210), Action::CopyMcp(Address));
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
    a.selection = Some(((0, 0), (0, 9)));
    a.click(open.0, open.1);
    assert_eq!(a.hit(x + 300, y + 250), Target::None);
    draw(&a, &mut Icons::default());
    assert_eq!(a.hit(x + 300, y + 250), Target::McpButton(Replace));
    a.click(x + 60, y + 250);
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        "12345"
    );
    assert!(a.escape());
    a.selection = Some(((0, 0), (0, 9)));
    a.click(open.0, open.1);
    draw(&a, &mut Icons::default());
    a.spaces[0].tabs[1].term.feed(b"\rPRIVATE DATA");
    assert_eq!(a.click(x + 300, y + 250), Action::CopyMcp(Replace));
    assert_eq!(
        a.mcp_copy(Replace).unwrap(),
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
    a.click(open.0, open.1);
    assert_eq!(a.hit(x + 300, y + 210), Target::None);
    a.click(x + 60, y + 295);
    assert!(client.access(&id, true).is_err());
    assert!(a.spaces[0].tabs[1].share.is_none());
    assert!(a.escape());
    assert!(a.mcp_panel.is_none());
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
    for bad in [
        "",
        "  ",
        " pwd",
        "ls ",
        "a\nb",
        "a\r",
        "a\0b",
        "a\tb",
        "a\x1bb",
        "\x7f",
        "a\u{00a0}b",
        "a\u{202e}b",
        "a\u{2066}b",
        "a\u{200b}b",
        "a\u{200d}b",
        "a\u{3164}b",
        "a\u{feff}b",
        &"あ".repeat(61),
        &"x".repeat(121),
    ] {
        let mut args = valid.clone();
        args["command"] = json!(bad);
        assert_eq!(proposal_call(&mut bridge, &args)["error"]["code"], -32602);
    }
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
    use crate::app::{Action, BAR, McpButton::*, Target, tests::app};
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
    let open = (a.width - 20, BAR + 18);
    let (x, y) = ((a.width - 480) / 2, (a.height - 328) / 2);
    a.click(open.0, open.1);
    let paint =
        |app: &crate::app::App, c: &mut Preview| app.mcp_panel.as_ref().unwrap().draw(app, c);
    paint(&a, &mut Preview::default());
    let ask = |app: &mut crate::app::App| {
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
                a.click(open.0, open.1);
                paint(&a, &mut Preview::default());
            }
            _ => a.select_tab(0),
        }
        assert!(a.mcp_copy(CopyCommand).is_none());
        assert_eq!(proposal_call(&mut bridge, &args)["result"]["isError"], true);
    }
    assert!(keys.try_recv().is_err());
}
