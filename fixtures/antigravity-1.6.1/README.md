# Antigravity CLI 1.6.1 提問錄製(raychiutw/purrdr.host#387)

真 agy 1.6.1(macOS,herdr 0.9.5 的 Pane)錄製。畫面檔每張以 `herdr pane read --source visible` 取得;個人資料(信箱、主機名稱、路徑)已換成假值。

| 檔案 | 內容 |
| --- | --- |
| `agy-a-single-select.txt` | 單選:提問框、按下鍵、送出後 |
| `agy-c-three-mixed-write-in.txt` | 三題(多選、自行輸入、單選)逐步畫面 |
| `agy-d-esc-skip.txt` | Esc 略過 |
| `agy-transcript.jsonl` | 對話紀錄(`transcript.jsonl`)全部 step:單選、三題、略過 |

## 與 1.5.21 的差異(皆已相容)

- 對話紀錄的 `ask_question` 呼叫形狀不變(`args.questions` 是 JSON 字串),路徑 A 讀得到題目;`transcript_full.jsonl` 的 `questions` 是陣列,也接受。
- 結果 step 內容多一行 `Duration: 20s`(只在作答超過幾秒時出現):結果解析本來只看 `A<n>:` 行;對話顯示已改成連 `Duration:` 行一起去掉。
- 畫面:提問框上方多出 `? 題目` 的摘要行與單獨一行 `Question`,框內 `Question n/m: 題目` 與選項列不變。送出後畫面是 `? 題目` / `> 答案`。
- 選項列多的提示文字:`↑/↓ Navigate · → Next · space Toggle · enter Submit · esc Skip`。
