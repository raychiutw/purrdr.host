# Purrdr 主機服務(purrdr.host)

主機服務這一側的詞彙。每個 repo 各自定義自己用到的詞;其他詞彙目前還在 purrdr.ios 的 `GLOSSARY.md`,之後另行搬移。

## 發行與更新

**更新頻道**(Update channel):
一台主機的主機服務從哪一種發行版本取得更新，只有 stable 與 beta 兩種，由那台主機自己的設定決定。
_Avoid_: 環境、軌道、track

**stable**:
預設的更新頻道，只收正式版。
_Avoid_: 正式環境、production

**beta**:
自行選擇加入的更新頻道，收尚未正式發行的版本，也收比它新的正式版。
_Avoid_: stage、測試環境、nightly

**強制降版**:
使用者明確要求把主機服務換成比現在舊的正式版;自動更新永遠不做這件事。
_Avoid_: 回退(起不來時自動換回舊版才叫「退回舊版」)
