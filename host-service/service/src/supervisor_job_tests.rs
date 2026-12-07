//! 看門狗 job 與更新程序的 Windows 行為測試(#243)。放在獨立檔案，讓 `no_command_execution` 只檢查正式程式碼。

use super::job::ChildJob;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 重新執行本測試執行檔、只跑 [`service_inside_the_job`] 的環境變數:值是測試用資料夾。
const SERVICE_DIRECTORY: &str = "PURRDR_TEST_JOB_SERVICE_DIRECTORY";

/// 扮演看門狗 job 裡的服務：收編後以更新程序的方式啟動 `helper.cmd`,然後一直等到被結束。
#[test]
#[ignore = "只由本模組的其他測試以子程序執行"]
fn service_inside_the_job() {
    let Some(directory) = std::env::var_os(SERVICE_DIRECTORY).map(std::path::PathBuf::from) else {
        return;
    };
    assert!(wait_for(&directory.join("adopted"), Duration::from_secs(30)));
    crate::install::system::spawn_update_helper(&directory.join("helper.cmd"), "").unwrap();
    std::fs::write(directory.join("spawned"), "").unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

#[test]
fn update_helper_outlives_the_watchdog_job() {
    let directory = helper_directory();
    let job = ChildJob::new();
    let mut service = start_service_in(&job, directory.path());
    assert!(wait_for(&directory.path().join("spawned"), Duration::from_secs(30)), "服務沒有啟動更新程序");

    assert!(
        !directory.path().join("alive").exists(),
        "更新程序在 job 關閉前就跑完了，這次測試沒有驗證到脫離"
    );
    drop(job);

    let service_ended = wait_for_exit(&mut service, Duration::from_secs(10));
    let _ = service.kill();
    let _ = service.wait();
    assert!(service_ended, "看門狗的 job 關閉時，服務仍要一起結束");
    assert!(
        wait_for(&directory.path().join("alive"), Duration::from_secs(20)),
        "更新程序跟著看門狗的 job 一起被結束了"
    );
}

#[test]
fn update_helper_still_starts_inside_an_older_watchdog_job_that_forbids_breakaway() {
    let directory = helper_directory();
    let job = ChildJob::without_breakaway();
    let mut service = start_service_in(&job, directory.path());
    let spawned = wait_for(&directory.path().join("spawned"), Duration::from_secs(30));
    let alive = spawned && wait_for(&directory.path().join("alive"), Duration::from_secs(20));
    let _ = service.kill();
    let _ = service.wait();
    assert!(spawned, "服務無法啟動更新程序");
    assert!(alive, "更新程序沒有執行");
}

/// 放「更新程序」`helper.cmd` 的資料夾：它幾秒後留下 `alive`,跟著 job 被結束就不會出現。
fn helper_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("helper.cmd"),
        "@ping -n 7 127.0.0.1 >nul\r\n@echo alive>\"%~dp0alive\"\r\n",
    )
    .unwrap();
    directory
}

/// 在 `job` 裡啟動扮演服務的子程序，收編完成才讓它 spawn 更新程序。
fn start_service_in(job: &ChildJob, directory: &Path) -> Child {
    let service = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "supervisor::tests::service_inside_the_job", "--ignored", "--nocapture"])
        .env(SERVICE_DIRECTORY, directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    job.adopt(&service).unwrap();
    std::fs::write(directory.join("adopted"), "").unwrap();
    service
}

fn wait_for(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    path.exists()
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}
