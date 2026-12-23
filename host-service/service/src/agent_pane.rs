/// 判讀畫面、決定按鍵的程式用到的 Pane:讀畫面、送字、送鍵、等一下。送鍵失敗時實作自己記住原因(真的 herdr 錯誤),這裡只看成敗。
pub(crate) trait Pane {
    async fn screen(&mut self) -> Option<String>;
    /// 同一個畫面帶 ANSI(分辨輸入框裡的暗色提示)。
    async fn styled_screen(&mut self) -> Option<String> {
        self.screen().await
    }
    async fn send_text(&mut self, text: &str) -> bool;
    async fn send_keys(&mut self, keys: &[&str]) -> bool;
    /// 切換開始之後對話紀錄新增的 Ultracode 指令輸出(最後一筆);沒有紀錄可讀回 `None`。
    async fn recorded_ultracode(&mut self) -> Option<String> {
        None
    }
    async fn pause(&mut self);
}
