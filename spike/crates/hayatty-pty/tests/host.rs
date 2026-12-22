//! 作成前後の子プロセスをほかの試験と共有しないよう、別の実行ファイルで試す。
#![cfg(windows)]

mod common;

use std::time::Duration;

use hayatty_pty::{
    EnvPlan, Session, SessionOptions, open_process_for_query, process_exit_time, wait_process,
};

#[test]
fn probes_track_the_host_until_shutdown() {
    for backend in common::backends() {
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(&backend, "cmd.exe /d /c exit 0", &env);
        options.track_host = true;
        let session = Session::start(&options).unwrap();
        let host = session.host().expect("計測用に実体を特定できる");
        assert!(
            host.exe
                .eq_ignore_ascii_case(&backend.host_exe().file_name().unwrap().to_string_lossy())
        );
        let handle = open_process_for_query(host.pid).unwrap();
        let released = session.released();
        if released {
            // 参照を手放せる版では、終了済みの実体の時刻を確実に記録する。
            assert!(host.wait(10_000).unwrap().is_some());
        }
        let finished = session.finish(Duration::from_secs(10)).unwrap();
        assert_eq!(finished.exit_code, Some(0));
        assert!(finished.host_cpu.is_some());
        assert!(wait_process(&handle, 10_000).unwrap().is_some());
        if released {
            assert!(finished.host_exit_qpc.is_some());
            assert!(finished.host_exit_time.is_some());
            assert_eq!(finished.host_exit_time, process_exit_time(&handle));
        }
    }
}
