use super::*;

// 真 Codex 0.174.0 + herdr 0.9.5 實測(2026-12-06,ADR-0028):標題只剩 ID 前 29 字元加 `...`。
const FIRST: &str = "01a24b69-760e-7863-93f4-0a548ad51f52";
const FIRST_TITLE: &str = "01a24b69-760e-7863-93f4-0a548...";
const SECOND: &str = "01a24b69-d658-78d0-9db1-72dfa61190e5";
const SECOND_TITLE: &str = "01a24b69-d658-78d0-9db1-72dfa...";
const AFTER_NEW: &str = "01a24b6a-822c-79b2-9111-cfe22b05c104";
const AFTER_NEW_TITLE: &str = "01a24b6a-822c-79b2-9111-cfe22...";

fn loaded(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn two_panes_in_one_folder_each_bind_to_their_own_thread() {
    let daemon = loaded(&[FIRST, SECOND]);
    assert_eq!(resolve(Some(FIRST_TITLE), &daemon).as_deref(), Some(FIRST));
    assert_eq!(resolve(Some(SECOND_TITLE), &daemon).as_deref(), Some(SECOND));
}

#[test]
fn a_full_length_id_in_the_title_binds_too() {
    assert_eq!(resolve(Some(FIRST), &loaded(&[FIRST, SECOND])).as_deref(), Some(FIRST));
}

#[test]
fn the_id_may_sit_among_other_title_items() {
    // `tui.terminal_title` 可以放別的項目,Codex 以分隔字元串起來。
    let title = format!("{FIRST_TITLE} | purrdr.host");
    assert_eq!(resolve(Some(&title), &loaded(&[FIRST])).as_deref(), Some(FIRST));
    let title = format!("purrdr.host | {SECOND_TITLE}");
    assert_eq!(resolve(Some(&title), &loaded(&[FIRST, SECOND])).as_deref(), Some(SECOND));
}

#[test]
fn after_new_the_title_follows_and_the_old_thread_left_in_the_daemon_is_ignored() {
    // `/new` 之後舊 thread 仍留在 daemon 的已載入清單裡,以 Pane 目前的標題為準。
    let daemon = loaded(&[FIRST, AFTER_NEW]);
    assert_eq!(resolve(Some(AFTER_NEW_TITLE), &daemon).as_deref(), Some(AFTER_NEW));
}

#[test]
fn threads_without_a_pane_do_not_disturb_the_others() {
    // ephemeral thread 或別人的 thread 在清單裡,不影響對得上的那個。
    let daemon = loaded(&["01a24b6b-2fa5-7aaa-8bbb-111122223333", FIRST, SECOND]);
    assert_eq!(resolve(Some(FIRST_TITLE), &daemon).as_deref(), Some(FIRST));
}

#[test]
fn a_title_without_a_thread_id_is_unbound() {
    let daemon = loaded(&[FIRST]);
    for title in [None, Some(""), Some("codex"), Some("purrdr.host"), Some("zsh")] {
        assert_eq!(resolve(title, &daemon), None, "{title:?}");
    }
}

#[test]
fn a_prefix_that_matches_no_loaded_thread_is_unbound() {
    // 標題是還沒載入(或已卸載)的 thread:不猜別的。
    assert_eq!(resolve(Some(SECOND_TITLE), &loaded(&[FIRST])), None);
    assert_eq!(resolve(Some(FIRST_TITLE), &[]), None);
}

#[test]
fn a_prefix_that_matches_several_loaded_threads_is_unbound() {
    // 同一個 29 字元前綴對到兩個 thread:寧可不對應也不認錯。
    let twin = "01a24b69-760e-7863-93f4-0a548ffffff0";
    assert_eq!(resolve(Some(FIRST_TITLE), &loaded(&[FIRST, twin])), None);
}

#[test]
fn a_prefix_shorter_than_the_minimum_is_unbound() {
    // 太短的前綴不拿來比對(例如標題被改寫或只剩一段)。
    assert_eq!(resolve(Some("01a24b69-760e-7863-93f4-0a5..."), &loaded(&[FIRST])), None);
    assert_eq!(resolve(Some("01a24b69"), &loaded(&[FIRST])), None);
}

#[test]
fn two_different_ids_in_one_title_are_unbound() {
    let title = format!("{FIRST_TITLE} {SECOND_TITLE}");
    assert_eq!(resolve(Some(&title), &loaded(&[FIRST, SECOND])), None);
}

#[test]
fn matching_ignores_letter_case_of_the_title() {
    let title = FIRST_TITLE.to_uppercase();
    assert_eq!(resolve(Some(&title), &loaded(&[FIRST])).as_deref(), Some(FIRST));
}
