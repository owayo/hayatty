//! ログアウト、再起動、システム終了の前に出す確認。
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn};
use objc2_foundation::{
    MainThreadMarker, NSAppleEventDescriptor, NSAppleEventManager, NSString, ns_string,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SessionEnd {
    LogOut,
    Restart,
    ShutDown,
}

impl SessionEnd {
    /// いま終わるように求められている理由。Dock の「終了」や、ほかのアプリからの終了なら None。
    pub(super) fn requested() -> Option<Self> {
        let event = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent()?;
        Self::of(&event)
    }

    fn of(event: &NSAppleEventDescriptor) -> Option<Self> {
        // kAEQuitReason
        let reason = event.attributeDescriptorForKeyword(u32::from_be_bytes(*b"why?"))?;
        match &reason.typeCodeValue().to_be_bytes() {
            b"rlgo" => Some(Self::LogOut),   // kAEReallyLogOut
            b"rest" => Some(Self::Restart),  // kAERestart
            b"shut" => Some(Self::ShutDown), // kAEShutDown
            _ => None,
        }
    }

    /// 続けてよいかを尋ねる。返事が遅いと、macOS のほうでログアウトなどを取りやめる。
    pub(super) fn confirm(self, mtm: MainThreadMarker) -> bool {
        let action = match self {
            Self::LogOut => tr!("ログアウト", "logging out"),
            Self::Restart => tr!("再起動", "restarting"),
            Self::ShutDown => tr!("システム終了", "shutting down"),
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&tr_format!(
            "すべてのワークスペースを閉じて、{action}を続けますか？",
            "Close all workspaces and continue {action}?"
        )));
        alert.setInformativeText(&NSString::from_str(&tr_format!(
            "実行中のプロセスも終了します。キャンセルすると、{action}を取りやめます。",
            "Running processes will also end. Cancel to stop {action}."
        )));
        let proceed = alert.addButtonWithTitle(&NSString::from_str(tr!("続ける", "Continue")));
        let cancel = alert.addButtonWithTitle(&NSString::from_str(tr!("キャンセル", "Cancel")));
        // 入力している途中に出ることがある。打っていた Enter やスペースで続けてしまわないように、
        // 既定のボタンを無くし、最初のフォーカスはキャンセルに置く。
        proceed.setKeyEquivalent(ns_string!(""));
        proceed.setHasDestructiveAction(true);
        cancel.setKeyEquivalent(ns_string!("\u{1b}"));
        alert.window().setInitialFirstResponder(Some(&cancel));
        alert.runModal() == NSAlertFirstButtonReturn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quit(reason: Option<&NSAppleEventDescriptor>) -> Option<SessionEnd> {
        let code = |name: &[u8; 4]| u32::from_be_bytes(*name);
        let event = NSAppleEventDescriptor::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
            code(b"aevt"), code(b"quit"), None, -1, 0,
        );
        if let Some(reason) = reason {
            event.setAttributeDescriptor_forKeyword(reason, code(b"why?"));
        }
        SessionEnd::of(&event)
    }

    #[test]
    fn only_a_logout_restart_or_shutdown_is_the_end_of_the_session() {
        for (reason, end) in [
            (b"rlgo", Some(SessionEnd::LogOut)),
            (b"rest", Some(SessionEnd::Restart)),
            (b"shut", Some(SessionEnd::ShutDown)),
            // kAEQuitAll
            (b"quia", None),
        ] {
            let code = u32::from_be_bytes(*reason);
            for value in [
                NSAppleEventDescriptor::descriptorWithTypeCode(code),
                NSAppleEventDescriptor::descriptorWithEnumCode(code),
            ] {
                assert_eq!(quit(Some(&value)), end, "{reason:?}");
            }
        }
        // Dock の「終了」と quit app には、理由が付かない。
        assert_eq!(quit(None), None);
    }
}
