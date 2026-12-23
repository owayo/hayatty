use super::OutputDamage;
use crate::{
    app::{
        App, Tab, Target,
        tests::{app, connect_output},
    },
    mcp::{Permission, Phase, Share, TestConnection},
    shell::Output,
};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

fn start(tab: &mut Tab, workspace: usize) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    tab.share = Some(
        Share::prepare(
            workspace,
            tab.id,
            None,
            Permission::ReadOnly,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap(),
    );
    rx
}

fn shared(tab: &Tab) -> &Share {
    tab.share.as_deref().unwrap()
}

fn expect_header(a: &mut App, damage: &mut OutputDamage, slot: usize) {
    assert!(a.handle_wake());
    assert_eq!(damage.rows(a, 1.), Some(0..0));
    assert_eq!(a.headers.0, 1 << slot);
    damage.presented(a, 1.);
    assert!(!a.handle_wake());
    assert_eq!(a.headers.0, 0);
}

#[test]
fn shared_echo_and_line_output_only_damage_the_changed_rows() {
    let mut a = app();
    let tx = connect_output(a.tab_mut());
    let wake = start(a.tab_mut(), 1);
    let share = shared(a.tab());
    let _client = TestConnection::open(&share.target).unwrap();
    wake.recv_timeout(Duration::from_secs(2)).unwrap();
    share.transition(Phase::Connected);
    assert!(a.handle_wake());
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    for row in 0..16 {
        for (bytes, rows) in [(b"x".as_slice(), row..row + 1), (b"line\r\n", row..row + 2)] {
            tx.send(Output::from_bytes(bytes)).unwrap();
            assert!(a.handle_wake());
            assert_eq!(damage.rows(&a, 1.), Some(rows));
            assert_eq!(a.headers.0, 0);
            damage.presented(&mut a, 1.);
        }
    }
}

#[test]
fn connection_changes_only_damage_the_affected_header() {
    for index in [0, 1] {
        let mut a = app();
        let wake = start(&mut a.spaces[0].tabs[index], 1);
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        let client = TestConnection::open(&shared(&a.workspace().tabs[index]).target).unwrap();
        wake.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(shared(&a.workspace().tabs[index]).phase(), Phase::Verify);
        expect_header(&mut a, &mut damage, index);

        for phase in [Phase::Connected, Phase::Paused, Phase::Connected] {
            shared(&a.workspace().tabs[index]).transition(phase);
            expect_header(&mut a, &mut damage, index);
        }
        drop(client);
        wake.recv_timeout(Duration::from_secs(2)).unwrap();
        expect_header(&mut a, &mut damage, index);
        assert!(a.workspace().tabs[index].share.is_none());
    }
}

#[test]
fn a_shared_shell_exit_updates_the_header_and_foreground_status() {
    for index in [0, 1] {
        let mut a = app();
        let tab = &mut a.spaces[0].tabs[index];
        let tx = connect_output(tab);
        let _wake = start(tab, 1);
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        tx.send(Output::End("done".into())).unwrap();
        assert!(a.handle_wake());
        assert!(a.workspace().tabs[index].share.is_none());
        assert_eq!(a.headers.0, 1 << index);
        let expected = (index != a.workspace().active).then_some(0..0);
        assert_eq!(damage.rows(&a, 1.), expected);
    }
}

#[test]
fn closing_a_share_in_another_workspace_only_repaints_an_open_panel() {
    for panel in [false, true] {
        let mut a = app();
        let _wake = start(&mut a.spaces[1].tabs[0], 2);
        if panel {
            a.open_mcp();
        }
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        shared(&a.spaces[1].tabs[0]).transition(Phase::Closed);
        assert_eq!(a.handle_wake(), panel);
        assert!(a.spaces[1].tabs[0].share.is_none());
        assert_eq!(a.headers.0, 0);
        assert_eq!(damage.rows(&a, 1.).is_none(), panel);
    }
}

#[test]
fn moving_a_tab_before_paint_discards_its_old_header_slot() {
    let mut a = app();
    let _wake = start(&mut a.spaces[0].tabs[0], 1);
    let mut damage = OutputDamage::default();
    damage.presented(&mut a, 1.);
    shared(&a.spaces[0].tabs[0]).transition(Phase::Closed);
    assert!(a.handle_wake());
    assert_eq!(a.headers.0, 1);
    a.move_by(Target::Tab(0), 1);
    assert_eq!(damage.rows(&a, 1.), None);
    damage.presented(&mut a, 1.);
    assert_eq!(a.headers.0, 0);
}
