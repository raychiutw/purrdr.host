//! 以 client 找出 Claude Code 自己的狀態列在畫面的哪裡。對面是行程內真的主機服務,herdr 是假的。

use purrdr_relay_client::{PaneId, StatusBar, TerminalSize};
use serde_json::{Value, json};

use crate::relay_client_operations::herdr_with;
use crate::support::relay_host::{RelayHost, Way, within};

const RULE: &str = "────────────────────────────────────────";

fn screen(below_the_box: &str) -> Value {
    let text = format!("⏺ 測試都過了。\n\n{RULE}\n❯\n{RULE}\n{below_the_box}");
    json!({"id": "", "result": {"type": "pane_read", "read": {"pane_id": "w1:p1", "source": "visible", "format": "text", "text": text, "truncated": false}}})
}

async fn the_status_bar_is_found_when_asked_and_not_while_a_menu_is_open(way: Way) {
    let host = RelayHost::start(herdr_with(&[("w1:p1", "idle")]).await).await;
    let connection = host.connect_read_only(way).await;
    let pane = PaneId::from("w1:p1".to_owned());
    let read = async || within(connection.status_bar(&pane)).await.unwrap();
    let rows = |bar: Option<StatusBar>, rows| bar.and_then(|bar| bar.rows_in(TerminalSize { columns: 80, rows }));

    host.herdr
        .set_reply("pane.read", screen("  Opus 5.5 | ledger | main\n  ⏵⏵ bypass permissions on\n\n"));
    let bar = read().await;
    assert_eq!((rows(bar, 8), rows(bar, 24)), (Some(3), None));

    let mut tall = screen("  Opus 5.5 | ledger | main\n  ⏵⏵ bypass permissions on\n\n");
    let text = format!("{}{}", "earlier output\n".repeat(52), tall["result"]["read"]["text"].as_str().unwrap());
    tall["result"]["read"]["text"] = json!(text);
    host.herdr.set_reply("pane.read", tall);
    let bar = read().await;
    assert_eq!((rows(bar, 60), rows(bar, 40)), (Some(3), None), "比 40 列高");

    host.herdr.set_reply("pane.read", screen("  /clear  Clear the conversation\n  /compact\n"));
    assert_eq!(read().await, None, "選單開著");
    host.herdr
        .set_reply("pane.read", json!({"id": "", "error": {"code": "pane_not_found", "message": "gone"}}));
    assert_eq!(read().await, None, "讀不到");
}

crate::each_way! {
    the_status_bar_is_found_when_asked_and_not_while_a_menu_is_open
}
