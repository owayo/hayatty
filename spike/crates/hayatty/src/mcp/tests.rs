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
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 3);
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
        json!({"tabs":[{"status":"connected","target_id":id,"workspace":7,"tab":3}]})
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
    a.select_tab(0);
    let mut icons = Icons::default();
    draw(&a, &mut icons);
    assert_eq!(icons.0.len(), 1);
    let (ix, iy) = icons.0[0];
    assert_eq!(a.hit(ix, iy), Target::Mcp(1));
    assert_eq!(
        client.access(&id, true).unwrap()["untrusted_output"],
        "12345"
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
